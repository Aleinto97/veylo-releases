//! Checks that a link really delivers a film before it is played, and keeps the download speed
//! those checks measured. See README for the rules a link is held to.
use anyhow::{anyhow, ensure, Context, Result};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue},
    Client, Response,
};
use serde_json::{json, Value};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::time::timeout;
use url::Url;

const HEADER_LIMIT: usize = 8192;
/// Connection setup must be prompt.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Upstream first byte: debrid/CDN origins routinely spend 10-20s resolving a cold file, and
/// the player already waits on this request, so give it longer than a local I/O step.
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(30);
/// A probe's `bytes=0-0` answer is read to its end (up to this much, this quickly) so its
/// keep-alive connection goes back to the pool and playback skips a fresh TCP+TLS handshake.
const PROBE_DRAIN_LIMIT: usize = 64 * 1024;
const PROBE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Smallest size a probed source may have to count as playable media. Debrid status clips and
/// error videos are well under 2 MiB; the old 50 MiB floor also rejected short legitimate files.
const PROBE_MIN_BYTES: u64 = 2 * 1024 * 1024;
/// Minimum sample size and active read time for a valid throughput reading.
/// (Over a slow line fewer bytes will do, if they took a while.)
const BANDWIDTH_MIN_BYTES: u64 = 64 * 1024;
const BANDWIDTH_MIN_TIME: Duration = Duration::from_millis(100);
const BANDWIDTH_MIN_ELAPSED: Duration = Duration::from_millis(5);
/// How long a CDN throughput reading stays fresh before decaying out.
const BANDWIDTH_TTL: Duration = Duration::from_secs(15 * 60);

/// Rolling EWMA of sustained upstream CDN download throughput (Mbps).
/// Fed by the header reads that check a source before it plays.
/// A film that plays knows better and has the last word ([`Self::settle`]).
#[derive(Default)]
struct BandwidthTracker {
    state: Mutex<Option<(f64, Instant)>>,
    /// The line of the last evenings, until it is measured.
    before: Mutex<Option<f64>>,
}

impl BandwidthTracker {
    fn record(&self, bytes: u64, elapsed: Duration) {
        let brief = bytes < BANDWIDTH_MIN_BYTES && elapsed < BANDWIDTH_MIN_TIME;
        if bytes == 0 || brief || elapsed < BANDWIDTH_MIN_ELAPSED {
            return;
        }
        let secs = elapsed.as_secs_f64();
        if secs <= 0.0 {
            return;
        }
        let sample = (bytes as f64 * 8.0 / secs / 1e6).clamp(0.5, 2000.0);
        let now = Instant::now();
        let before = self.before.lock().ok().and_then(|b| *b);
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        let next = match *guard {
            Some((prev, at)) if now.duration_since(at) < BANDWIDTH_TTL => {
                // React faster when bandwidth drops so buffering is avoided promptly.
                let alpha = if sample < prev * 0.7 { 0.55 } else { 0.35 };
                prev * (1.0 - alpha) + sample * alpha
            }
            // A check is short and often a little low: about what the line usually is, it is that.
            _ => match before.filter(|b| (0.5..1.5).contains(&(sample / b))) {
                Some(before) => (before + sample) / 2.0,
                None => sample,
            },
        };
        *guard = Some((next, now));
    }

    fn settle(&self, mbps: f64) {
        if let Ok(mut state) = self.state.lock() {
            *state = Some((mbps.clamp(0.5, 2000.0), Instant::now()));
        }
    }

    fn recall(&self, mbps: f64) {
        if let Ok(mut before) = self.before.lock() {
            *before = Some(mbps.clamp(0.5, 2000.0));
        }
    }

    fn usual_mbps(&self) -> Option<f64> {
        let before = || self.before.lock().ok().and_then(|b| *b);
        self.estimated_mbps().or_else(before)
    }

    fn estimated_mbps(&self) -> Option<f64> {
        let guard = self.state.lock().ok()?;
        let (mbps, at) = (*guard)?;
        (at.elapsed() < BANDWIDTH_TTL).then_some(mbps)
    }
}

/// The link checker: one client whose connections are reused, and the speed measured so far.
pub struct MediaProxy {
    client: Client,
    bandwidth: BandwidthTracker,
}
/// One link being checked.
struct Check<'a> {
    original: Url,
    headers: HeaderMap,
    allow_http: bool,
    client: &'a Client,
}
impl Default for MediaProxy {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaProxy {
    pub fn new() -> Self {
        let client = veylo_http::client()
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            // Explicit even if another workspace dependency enables these features.
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .http1_only()
            .pool_max_idle_per_host(8)
            .pool_idle_timeout(Duration::from_secs(30))
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .expect("rustls client initialization");
        Self {
            client,
            bandwidth: BandwidthTracker::default(),
        }
    }
    /// Estimated sustained upstream CDN throughput in Mbps from recent checks; None when no
    /// fresh reading exists.
    pub fn estimated_mbps(&self) -> Option<f64> {
        self.bandwidth.estimated_mbps()
    }
    /// [`Self::estimated_mbps`], else what the line was the last evenings, if that is known.
    pub fn usual_mbps(&self) -> Option<f64> {
        self.bandwidth.usual_mbps()
    }
    /// What a film that plays sees of the line: takes the place of what the checks measured.
    pub fn settle_bandwidth(&self, mbps: f64) {
        self.bandwidth.settle(mbps);
    }
    /// The line as it was the last evenings, for as long as nothing is measured.
    pub fn recall_bandwidth(&self, mbps: f64) {
        self.bandwidth.recall(mbps);
    }
    /// Feed a throughput measurement (e.g. from an autoplay header burst) into
    /// the rolling CDN estimator.
    pub fn record_bandwidth_sample(&self, bytes: u64, elapsed: Duration) {
        self.bandwidth.record(bytes, elapsed);
    }
    /// Checks that a source really delivers a film before playback: one byte
    /// is requested, every redirect held to the rules of the first link.
    /// Debrid status clips, error statuses and tiny files fail.
    /// Returns {"ok", "status", "bytes", "debrid_status"}.
    pub async fn probe(&self, url: &str, headers: &Value, allow_http: bool) -> Result<Value> {
        validate_reference(url)?;
        let original = Url::parse(url).context("invalid media URL")?;
        validate_url(&original, allow_http)?;
        let check = Check {
            original: original.clone(),
            headers: scoped_headers(headers)?,
            allow_http,
            client: &self.client,
        };
        let (response, final_url) = check.first_byte().await?;
        if let Some(status) = debrid_status_clip(&final_url) {
            let code = response.status().as_u16();
            drain(response).await;
            return Ok(
                json!({"ok": false, "status": code, "bytes": null, "debrid_status": status}),
            );
        }
        let headers = response.headers();
        let status = response.status().as_u16();
        let bytes = match status {
            206 => content_range_total(headers),
            200 => headers
                .get("content-length")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse::<u64>().ok()),
            _ => None,
        };
        // A streaming playlist (HLS, DASH) is a few KB by nature: the playlist type is the proof.
        let content_type = headers
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        let path = final_url.path().to_ascii_lowercase();
        let playlist = content_type.contains("mpegurl")
            || content_type.contains("dash+xml")
            || path.ends_with(".m3u8")
            || path.ends_with(".mpd");
        let non_media = !playlist
            && (content_type.starts_with("text/")
                || content_type.contains("html")
                || content_type.contains("json")
                || content_type.contains("xml"));
        // Status clips and error pages are a few MB at most; a film is not.
        let ok = matches!(status, 200 | 206)
            && !non_media
            && (playlist || bytes.is_none_or(|n| n >= PROBE_MIN_BYTES));
        let retry_after_ms = headers
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(|secs| secs.min(30).saturating_mul(1000));
        // A plain http link is only worth telling where it moved to.
        let resolved_url = (ok && (final_url.scheme() == "https" || final_url != original))
            .then(|| final_url.as_str());
        drain(response).await;
        Ok(
            json!({"ok": ok, "status": status, "bytes": bytes, "debrid_status": null, "playlist": playlist, "resolved_url": resolved_url, "retry_after_ms": retry_after_ms}),
        )
    }
}
/// Where a redirect from `url` leads. An https link never goes on over plain http.
fn next_hop(url: &Url, location: &str) -> Result<Url> {
    validate_reference(location)?;
    let next = url.join(location)?;
    ensure!(
        url.scheme() == "http" || next.scheme() != "http",
        "redirect drops encryption"
    );
    Ok(next)
}
/// A configured header that carries no credential, so it may follow a redirect to another host.
/// Some hosts refuse a request without its `Referer` or `User-Agent`. The player's own rule.
pub fn is_public_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "user-agent"
            | "referer"
            | "origin"
            | "accept"
            | "accept-language"
            | "accept-encoding"
            | "cache-control"
            | "pragma"
            | "dnt"
            | "x-requested-with"
    ) || name.starts_with("sec-")
}
fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host() == b.host()
        && a.port_or_known_default() == b.port_or_known_default()
}
fn validate_reference(reference: &str) -> Result<()> {
    ensure!(
        !reference.bytes().any(|b| b <= 32 || b == 127 || b == b'\\'),
        "URL whitespace/control/backslash is forbidden"
    );
    ensure!(!reference.contains('#'), "URL fragments are unsupported");
    // Reject noncanonical authority syntax BEFORE the URL parser erases empty
    // userinfo, extra slashes or special-scheme normalization differences.
    let authority = if let Some(rest) = reference.strip_prefix("//") {
        Some(rest)
    } else if let Some((scheme, rest)) = reference.split_once(':') {
        if !scheme.contains(['/', '?']) {
            ensure!(
                scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https"),
                "unsupported URL scheme"
            );
            Some(
                rest.strip_prefix("//")
                    .ok_or_else(|| anyhow!("URL authority required"))?,
            )
        } else {
            None
        }
    } else {
        None
    };
    if let Some(authority) = authority {
        let authority = authority.split(['/', '?']).next().unwrap_or("");
        ensure!(
            !authority.is_empty() && !authority.contains('@'),
            "invalid URL authority/userinfo"
        );
    }
    Ok(())
}
/// Loopback, including forms that reach this machine without saying `127.0.0.1`:
/// `*.localhost`, the unspecified address (`0.0.0.0`, `::`) and IPv4-mapped IPv6.
fn is_loopback(url: &Url) -> bool {
    fn local(ip: std::net::IpAddr) -> bool {
        let ip = ip.to_canonical();
        ip.is_loopback() || ip.is_unspecified()
    }
    match url.host() {
        Some(url::Host::Ipv4(ip)) => local(ip.into()),
        Some(url::Host::Ipv6(ip)) => local(ip.into()),
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        None => false,
    }
}
fn validate_url(url: &Url, allow_http: bool) -> Result<()> {
    validate_target_url(url, allow_http, true)
}
fn validate_target_url(url: &Url, allow_http: bool, allow_loopback: bool) -> Result<()> {
    ensure!(
        url.username().is_empty() && url.password().is_none(),
        "URL credentials are forbidden"
    );
    let loopback = is_loopback(url);
    ensure!(url.host().is_some(), "URL must have a host");
    ensure!(
        allow_loopback || !loopback,
        "remote media source cannot reference loopback"
    );
    ensure!(
        url.scheme() == "https"
            || (url.scheme() == "http" && (allow_http || (allow_loopback && loopback))),
        "HTTP requires explicit consent; unsupported URL scheme"
    );
    Ok(())
}
/// A header that a request for a part of a file sets itself. Some add-ons copy a browser's whole
/// request: its own ones are left out, and the link is as good.
pub fn is_request_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "host"
            | "connection"
            | "keep-alive"
            | "proxy-connection"
            | "proxy-authorization"
            | "transfer-encoding"
            | "content-length"
            | "te"
            | "trailer"
            | "upgrade"
            | "accept-encoding"
            | "range"
    )
}
fn scoped_headers(value: &Value) -> Result<HeaderMap> {
    if value.is_null() {
        return Ok(HeaderMap::new());
    }
    let object = value
        .as_object()
        .ok_or_else(|| anyhow!("headers must be an object"))?;
    let mut out = HeaderMap::new();
    let mut total = 0;
    for (key, value) in object {
        let value = value
            .as_str()
            .ok_or_else(|| anyhow!("header values must be strings"))?;
        ensure!(
            !key.bytes().chain(value.bytes()).any(|b| b < 32 || b == 127),
            "header control character"
        );
        let name = HeaderName::from_bytes(key.as_bytes())?;
        if is_request_header(name.as_str()) {
            continue;
        }
        total += key.len() + value.len() + 4;
        ensure!(total <= HEADER_LIMIT, "upstream headers too large");
        ensure!(!out.contains_key(&name), "duplicate configured header");
        out.insert(name, HeaderValue::from_str(value)?);
    }
    Ok(out)
}
impl Check<'_> {
    /// Asks for the link's first byte, following its redirects. The answer and where it came from.
    async fn first_byte(&self) -> Result<(Response, Url)> {
        let mut url = self.original.clone();
        for hop in 0..=8 {
            validate_target_url(&url, self.allow_http, is_loopback(&self.original))?;
            let mut headers = self.headers.clone();
            if !same_origin(&self.original, &url) {
                let private: Vec<HeaderName> = headers
                    .keys()
                    .filter(|k| !is_public_header(k.as_str()))
                    .cloned()
                    .collect();
                for name in private {
                    headers.remove(name);
                }
            }
            headers.insert("accept-encoding", HeaderValue::from_static("identity"));
            headers.insert("range", HeaderValue::from_static("bytes=0-0"));
            let req = self.client.get(url.clone()).headers(headers);
            let response = timeout(FIRST_BYTE_TIMEOUT, req.send())
                .await
                .context("upstream response timeout")?
                .map_err(upstream_error)?;
            ensure!(
                safe_response_headers(response.headers()),
                "unsafe/oversized upstream headers"
            );
            if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                ensure!(hop < 8, "redirect limit exceeded");
                let location = response
                    .headers()
                    .get("location")
                    .ok_or_else(|| anyhow!("redirect without Location"))?
                    .to_str()?;
                url = next_hop(&url, location)?;
                continue;
            }
            return Ok((response, url));
        }
        unreachable!()
    }
}
/// A reqwest error without its URL: debrid and add-on stream URLs carry account tokens, and
/// errors reach logs and the UI.
fn upstream_error(e: reqwest::Error) -> anyhow::Error {
    anyhow::Error::new(e.without_url())
}
/// Read a small response to its end so its connection is reused; a large or slow body is
/// dropped instead (closing that connection).
async fn drain(mut response: Response) {
    if response
        .content_length()
        .is_some_and(|n| n > PROBE_DRAIN_LIMIT as u64)
    {
        return;
    }
    let _ = timeout(PROBE_DRAIN_TIMEOUT, async {
        let mut read = 0usize;
        while let Ok(Some(bytes)) = response.chunk().await {
            read += bytes.len();
            if read > PROBE_DRAIN_LIMIT {
                break;
            }
        }
    })
    .await;
}
fn safe_response_headers(headers: &HeaderMap) -> bool {
    headers
        .iter()
        .map(|(k, v)| k.as_str().len() + v.as_bytes().len() + 4)
        .sum::<usize>()
        <= HEADER_LIMIT
        && !headers
            .values()
            .any(|v| v.as_bytes().iter().any(|b| *b < 32 || *b == 127))
        && [
            "content-type",
            "content-encoding",
            "content-length",
            "content-range",
            "location",
        ]
        .iter()
        .all(|name| headers.get_all(*name).iter().count() <= 1)
}
/// Debrid add-ons (Torrentio, MediaFusion, Comet…) redirect to a status video
/// such as /videos/downloading_v2.mp4 or /videos/failed_access_v2.mp4 when a
/// torrent is not cached, was cancelled or hit a limit: "downloading" or
/// "failed", for a link that led to such an address.
pub fn debrid_status_clip(url: &Url) -> Option<&'static str> {
    let path = url.path().to_ascii_lowercase();
    let (folder, file) = path.rsplit_once('/')?;
    let stem = file.strip_suffix(".mp4")?;
    // MediaFusion draws its own, /cache/<hash>/slate.mp4, which say why only
    // in the picture: most often that it waits for the file.
    if stem == "slate" && folder.contains("/cache/") {
        return Some("downloading");
    }
    if !(folder.ends_with("/videos") || folder.contains("/static") || folder.contains("exceptions"))
    {
        return None;
    }
    if stem.contains("download") || stem.contains("queue") || stem.contains("caching") {
        return Some("downloading");
    }
    const FAILED: [&str; 10] = [
        "fail",
        "error",
        "limit",
        "expired",
        "cancel",
        "infring",
        "unavailable",
        "not_found",
        "too_big",
        "no_matching",
    ];
    FAILED
        .iter()
        .any(|word| stem.contains(word))
        .then_some("failed")
}
/// The complete length from "Content-Range: bytes a-b/total"; None for "*".
fn content_range_total(headers: &HeaderMap) -> Option<u64> {
    headers
        .get("content-range")?
        .to_str()
        .ok()?
        .rsplit_once('/')?
        .1
        .parse()
        .ok()
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_redirect_never_drops_encryption() {
        let secure = Url::parse("https://home.example/a").unwrap();
        let plain = Url::parse("http://home.example/a").unwrap();
        assert!(next_hop(&secure, "http://home.example/b").is_err());
        assert!(next_hop(&secure, "/b").is_ok());
        assert!(next_hop(&plain, "http://other.example/b").is_ok());
        assert!(next_hop(&plain, "https://other.example/b").is_ok());
    }
    #[test]
    fn redirect_downgrade_and_origin_policy() {
        let original = Url::parse("https://media.example:443/a").unwrap();
        let downgraded = original.join("http://media.example/b").unwrap();
        assert!(validate_url(&downgraded, false).is_err());
        assert!(validate_url(&downgraded, true).is_ok());
        assert!(!same_origin(&original, &downgraded));
        assert!(same_origin(
            &original,
            &Url::parse("https://media.example/b").unwrap()
        ));
        assert!(!same_origin(
            &original,
            &Url::parse("https://media.example:444/b").unwrap()
        ));
        for url in ["http://127.0.0.1/a", "http://[::1]/a", "http://localhost/a"] {
            assert!(validate_url(&Url::parse(url).unwrap(), false).is_ok());
        }
        for reference in [
            "https://@media.example/a",
            "//user@media.example/a",
            "https://media.example/\nfoo",
        ] {
            assert!(validate_reference(reference).is_err());
        }
    }
    #[test]
    fn bandwidth_tracker_computes_ewma_and_reacts_to_drops() {
        let tracker = BandwidthTracker::default();
        assert!(tracker.estimated_mbps().is_none());
        // Too tiny a sample is ignored (TCP slow-start noise).
        tracker.record(16 * 1024, Duration::from_millis(10));
        assert!(tracker.estimated_mbps().is_none());
        // 2 MiB in 160 ms ≈ 104.85 Mbps.
        tracker.record(2 * 1024 * 1024, Duration::from_millis(160));
        let first = tracker.estimated_mbps().expect("sample recorded");
        assert!((first - 104.86).abs() < 1.0, "got {first}");
        // Sudden drop to ~16.8 Mbps pulls EWMA down quickly (alpha = 0.55).
        tracker.record(2 * 1024 * 1024, Duration::from_millis(1000));
        let after_drop = tracker.estimated_mbps().expect("updated");
        assert!(after_drop < 60.0 && after_drop > 45.0, "got {after_drop}");
        // A film that plays knows better.
        tracker.settle(23.0);
        assert_eq!(tracker.usual_mbps(), Some(23.0));
    }
    #[test]
    fn a_line_is_what_it_was_until_it_is_measured() {
        let tracker = BandwidthTracker::default();
        assert_eq!(tracker.usual_mbps(), None);
        tracker.recall(50.0);
        assert_eq!(tracker.usual_mbps(), Some(50.0));
        assert_eq!(tracker.estimated_mbps(), None, "not measured");
        // 40 Mbps in a short check: about what it was.
        tracker.record(500_000, Duration::from_millis(100));
        assert_eq!(tracker.usual_mbps(), Some(45.0));
        // 2 Mbps: the line is not what it was.
        let slow = BandwidthTracker::default();
        slow.recall(50.0);
        slow.record(75_000, Duration::from_millis(300));
        assert_eq!(slow.usual_mbps(), Some(2.0));
    }
    #[test]
    fn debrid_status_clips_are_recognised() {
        let status = |url: &str| debrid_status_clip(&Url::parse(url).unwrap());
        assert_eq!(
            status("https://torrentio.strem.fun/videos/downloading_v2.mp4"),
            Some("downloading")
        );
        assert_eq!(
            status("https://torrentio.strem.fun/videos/failed_access_v2.mp4"),
            Some("failed")
        );
        assert_eq!(
            status("https://torrentio.strem.fun/videos/limits_exceeded_v2.mp4"),
            Some("failed")
        );
        assert_eq!(
            status("https://mediafusion.example/static/exceptions/torrent_cancelled.mp4"),
            Some("failed")
        );
        assert_eq!(
            status("https://mediafusion.example/x/cache/0123456789abcdef/slate.mp4"),
            Some("downloading")
        );
        assert_eq!(status("https://cdn.example/dl/slate.mp4"), None);
        assert_eq!(status("https://cdn.example/dl/Film.2160p.REMUX.mkv"), None);
        assert_eq!(
            status("https://cdn.example/videos/My.Download.Story.2024.mkv"),
            None
        );
    }
    #[test]
    fn ambiguous_url_authorities_whitespace_and_backslashes_are_rejected() {
        for reference in [
            "https:////@example.invalid/a",
            "https:/example.invalid/a",
            "https:example.invalid/a",
            "https://user@example.invalid/a",
            "//user@example.invalid/a",
            "HTTPS://@example.invalid/a",
            "https://example.invalid/\\x",
            "a\\b",
            " a",
            "a b",
            "a\tb",
            "a\u{7f}",
        ] {
            assert!(validate_reference(reference).is_err(), "{reference}");
        }
        for reference in [
            "/a/b",
            "../a",
            "a?url=https://example.invalid/x",
            "https://example.invalid/a",
            "//example.invalid/b",
        ] {
            assert!(validate_reference(reference).is_ok(), "{reference}");
        }
    }
    #[test]
    fn remote_source_cannot_reference_loopback() {
        let loopback = Url::parse("http://127.0.0.1:8080/internal").unwrap();
        let loopback_https = Url::parse("https://localhost:8443/internal").unwrap();
        let remote = Url::parse("https://cdn.example.invalid/video.mp4").unwrap();
        assert!(validate_target_url(&loopback, false, false).is_err());
        assert!(validate_target_url(&loopback, true, false).is_err());
        assert!(validate_target_url(&loopback_https, false, false).is_err());
        assert!(validate_target_url(&loopback, false, true).is_ok());
        assert!(validate_target_url(&remote, false, false).is_ok());
    }
    #[test]
    fn loopback_covers_mapped_unspecified_and_localhost_subdomains() {
        for u in [
            "http://localhost/",
            "http://App.LOCALHOST:8/",
            "http://a.b.localhost./",
            "http://127.0.0.2/",
            "http://[::1]/",
            "http://[::ffff:127.0.0.1]/",
            "http://0.0.0.0/",
            "http://[::]/",
        ] {
            assert!(is_loopback(&Url::parse(u).unwrap()), "{u}");
        }
        for u in [
            "https://example.com/",
            "https://localhost.example.com/",
            "http://[::ffff:8.8.8.8]/",
            "http://10.0.0.1/",
        ] {
            assert!(!is_loopback(&Url::parse(u).unwrap()), "{u}");
        }
    }
}
