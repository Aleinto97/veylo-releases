//! Checks that a link really delivers a film before it is played, and keeps the download speed
//! those checks measured. See README for the rules a link is held to.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
use veylo_base::error::{ensure, error, Context, Error, Result};
use veylo_base::json;
use veylo_base::json::Value;
use veylo_base::task::timeout;
use veylo_base::url::Url;
use veylo_http::header::{HeaderMap, HeaderName, HeaderValue};
use veylo_http::{Client, Redirects, Response};

const HEADER_LIMIT: usize = 8192;
/// Connection setup must be prompt.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Upstream first byte: debrid/CDN origins routinely spend 10-20s resolving a cold file, and
/// the player already waits on this request, so give it longer than a local I/O step.
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(30);
/// What a probe asks for: how a film's file begins says what is in it, and comes in two rounds.
pub const PROBE_FIRST_BYTES: usize = 32 * 1024;
/// A probe's answer is read to its end (up to this much, this quickly) so its keep-alive
/// connection goes back to the pool and playback skips a fresh TCP+TLS handshake.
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
        // (The best that is known once that is no more: what was read at the start is older.)
        self.recall(mbps);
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

/// What a link answered.
#[derive(Debug)]
pub struct Checked {
    /// {"ok", "status", "bytes", "debrid_status", "playlist", "resolved_url", "retry_after_ms"}
    pub verdict: Value,
    /// How its file begins (up to [`PROBE_FIRST_BYTES`]), where it delivers a film.
    pub head: Vec<u8>,
}

/// The link checker: its client, whose connections are reused by whoever plays the film, and the
/// speed measured so far.
pub struct MediaProxy {
    client: Client,
    /// For what is on this device: that is never asked through a proxy.
    here: Client,
    bandwidth: BandwidthTracker,
}
/// One link being checked.
struct Check<'a> {
    original: Url,
    headers: HeaderMap,
    client: &'a Client,
}
impl Default for MediaProxy {
    fn default() -> Self {
        Self::new()
    }
}

impl MediaProxy {
    pub fn new() -> Self {
        let client = || {
            Client::builder()
                .redirects(Redirects::None)
                .in_common()
                .connect_timeout(CONNECT_TIMEOUT)
        };
        Self {
            client: client().build(),
            here: client().no_proxy().build(),
            bandwidth: BandwidthTracker::default(),
        }
    }
    fn client_for(&self, url: &Url) -> &Client {
        if veylo_http::is_here(url) {
            &self.here
        } else {
            &self.client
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
    /// Checks that a source really delivers a film before playback: its first
    /// bytes are requested, over the redirects the player follows too.
    /// Debrid status clips, error statuses and tiny files fail.
    pub async fn probe(&self, url: &str, headers: &Value) -> Result<Checked> {
        let original = Url::parse(url.trim()).map_err(|_| error!("invalid media URL"))?;
        ensure!(
            matches!(original.scheme(), "https" | "http") && original.host().is_some(),
            "unsupported media URL"
        );
        let check = Check {
            original: original.clone(),
            headers: scoped_headers(headers)?,
            client: self.client_for(&original),
        };
        let (response, final_url) = check.first_bytes().await?;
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
        if let Some(notice) = debrid_status_clip(&final_url, bytes) {
            drain(response).await;
            return Ok(Checked {
                verdict: json!({"ok": false, "status": status, "bytes": null, "debrid_status": notice}),
                head: Vec::new(),
            });
        }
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
        let resolved_url = (ok && final_url != original).then(|| final_url.as_str());
        let is_film = ok && !playlist && status == 206 && starts_at_the_beginning(headers);
        let verdict = json!({"ok": ok, "status": status, "bytes": bytes, "debrid_status": null, "playlist": playlist, "resolved_url": resolved_url, "retry_after_ms": retry_after_ms});
        let mut head = drain(response).await;
        if !is_film {
            head.clear();
        }
        Ok(Checked { verdict, head })
    }
}
/// Where a redirect from `url` leads, however it is spelled (some write a file's name into it as it
/// is, spaces and all). A public link does not lead into the home network.
fn next_hop(url: &Url, location: &str) -> Result<Url> {
    let mut next = url.join(location.trim())?;
    next.drop_fragment();
    ensure!(
        veylo_http::may_lead(url, &next),
        "redirect leaves the internet"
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
        .ok_or_else(|| error!("headers must be an object"))?;
    let mut out = HeaderMap::new();
    let mut total = 0;
    for (key, value) in object {
        let value = value
            .as_str()
            .ok_or_else(|| error!("header values must be strings"))?;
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
    /// Asks for the link's first bytes, following its redirects. The answer and where it came from.
    async fn first_bytes(&self) -> Result<(Response, Url)> {
        let mut url = self.original.clone();
        for hop in 0..=8 {
            let mut headers = self.headers.clone();
            if !self.original.is_same_origin(&url) {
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
            let range = format!("bytes=0-{}", PROBE_FIRST_BYTES - 1);
            headers.insert("range", HeaderValue::from_str(&range)?);
            let req = self.client.get(url.clone()).headers(headers);
            let response = timeout(FIRST_BYTE_TIMEOUT, req.send())
                .await
                .context("upstream response timeout")?
                .map_err(Error::new)?;
            ensure!(
                safe_response_headers(response.headers()),
                "unsafe/oversized upstream headers"
            );
            if matches!(response.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
                ensure!(hop < 8, "redirect limit exceeded");
                let location = response
                    .headers()
                    .get("location")
                    .ok_or_else(|| error!("redirect without Location"))?
                    .to_str()?;
                url = next_hop(&url, location)?;
                continue;
            }
            return Ok((response, url));
        }
        unreachable!()
    }
}
/// Read a small response to its end so its connection is reused; a large or slow body is
/// dropped instead (closing that connection). What came of it.
async fn drain(mut response: Response) -> Vec<u8> {
    let mut read = Vec::new();
    if response
        .content_length()
        .is_some_and(|n| n > PROBE_DRAIN_LIMIT as u64)
    {
        return read;
    }
    let _ = timeout(PROBE_DRAIN_TIMEOUT, async {
        while let Ok(Some(bytes)) = response.chunk().await {
            read.extend_from_slice(&bytes);
            if read.len() > PROBE_DRAIN_LIMIT {
                break;
            }
        }
    })
    .await;
    read
}
/// A part of the file that is its beginning.
fn starts_at_the_beginning(headers: &HeaderMap) -> bool {
    let range = headers.get("content-range").and_then(|v| v.to_str().ok());
    range.is_some_and(|range| range.trim_start_matches("bytes").trim().starts_with("0-"))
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
        .all(|name| headers.get_all(*name).count() <= 1)
}
/// Debrid add-ons (Torrentio, MediaFusion, Comet…) redirect to a status video
/// such as /videos/downloading_v2.mp4 or /videos/failed_access_v2.mp4 when a
/// torrent is not cached, was cancelled or hit a limit, or the account has
/// expired: "downloading" or "failed", for a link that led to such an
/// address. `bytes`: how large the file there is, where that is known.
pub fn debrid_status_clip(url: &Url, bytes: Option<u64>) -> Option<&'static str> {
    /// Those are of a few hundred KB, and a film may be called like one.
    const LARGEST: u64 = 40_000_000;
    if bytes.is_some_and(|b| b > LARGEST) {
        return None;
    }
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
    // What a word of its name begins with. The refusals first: "download_failed", "queue_full",
    // "daily_download_limit" are no downloads.
    const REFUSED: [&str; 34] = [
        "fail",
        "error",
        "limit",
        "exceed",
        "expired",
        "cancel",
        "infring",
        "unavailable",
        "legal",
        "denied",
        "block",
        "invalid",
        "premium",
        "payment",
        "auth",
        "unauth",
        "forbidden",
        "token",
        "credential",
        "allowed",
        "unsupported",
        "full",
        "enough",
        "space",
        "found",
        "big",
        "many",
        "matching",
        "account",
        "access",
        "subscription",
        "required",
        "banned",
        "removed",
    ];
    const WAITS: [&str; 9] = [
        "download", "queue", "cach", "process", "prepar", "wait", "pending", "fetch", "progress",
    ];
    let says = |starts: &[&str]| {
        let mut words = stem.split(|c: char| !c.is_ascii_alphanumeric());
        words.any(|w| starts.iter().any(|s| w.starts_with(s)))
    };
    // (Some are called by the answer's number: "401.mp4".)
    let number = stem.len() == 3 && stem.parse::<u16>().is_ok_and(|n| (400..600).contains(&n));
    if number || says(&REFUSED) {
        return Some("failed");
    }
    says(&WAITS).then_some("downloading")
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
    fn a_redirect_is_followed_as_the_player_follows_it() {
        let link = Url::parse("https://home.example/a").unwrap();
        let to = |location: &str| next_hop(&link, location).ok().map(String::from);
        for (location, at) in [
            ("/b", "https://home.example/b"),
            ("https://other.example/b", "https://other.example/b"),
            ("http://other.example/b", "http://other.example/b"),
            (" /The Film.mkv", "https://home.example/The%20Film.mkv"),
            ("/film.mkv#t=1", "https://home.example/film.mkv"),
            ("//user:key@cdn.example/b", "https://user:key@cdn.example/b"),
        ] {
            assert_eq!(to(location).as_deref(), Some(at), "{location}");
        }
        for location in [
            "http://192.168.1.1/b",
            "http://127.0.0.1/b",
            "file:///etc/passwd",
        ] {
            assert_eq!(to(location), None, "{location}");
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
        // And it is what the line was, once a quarter of an hour has passed.
        tracker.state.lock().unwrap().take();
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
        let status = |url: &str| debrid_status_clip(&Url::parse(url).unwrap(), Some(400_000));
        let named = |name: &str| status(&format!("https://h.example/videos/{name}.mp4"));
        // (Names from the add-ons' public sources.)
        for name in [
            "downloading_v3",
            "queued",
            "media_not_cached_yet",
            "torrent_not_downloaded",
        ] {
            assert_eq!(named(name), Some("downloading"), "{name}");
        }
        for name in [
            "download_failed_v3",
            "blocked_access_v2",
            "payment_required",
            "daily_download_limit",
            "unsupported_direct_download",
            "queue_full",
            "invalid_token",
            "need_premium",
            "ip_not_allowed",
            "alldebrid_api_blocked",
            "not_enough_space",
            "401",
            "500",
        ] {
            assert_eq!(named(name), Some("failed"), "{name}");
        }
        assert_eq!(named("the.terror.s01e01"), None);
        let large = Url::parse("https://h.example/videos/Access.Denied.2024.mp4").unwrap();
        assert_eq!(
            debrid_status_clip(&large, Some(900_000_000)),
            None,
            "a film"
        );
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
}
