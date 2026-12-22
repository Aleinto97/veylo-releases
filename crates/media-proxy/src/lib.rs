//! A cancellation-scoped HTTP loopback relay. Native players must receive ONLY
//! the returned URL, never original headers. See README for manifest limitations.
use anyhow::{anyhow, bail, ensure, Context, Result};
use reqwest::{
    header::{HeaderMap, HeaderName, HeaderValue},
    Client, Method, Response,
};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use url::Url;

mod manifest;
mod subtitle;
const HEADER_LIMIT: usize = 8192;
const MANIFEST_LIMIT: usize = 4 * 1024 * 1024;
/// Connection setup, headers and error responses must be prompt.
const IO_TIMEOUT: Duration = Duration::from_secs(10);
/// Upstream first byte: debrid/CDN origins routinely spend 10-20s resolving a cold file, and
/// the player already waits on this request, so give it longer than a local I/O step.
const FIRST_BYTE_TIMEOUT: Duration = Duration::from_secs(30);
/// Streaming body reads/writes must tolerate CDN cache misses on large files.
/// 10s was too short for 4K remuxes and killed live playback mid-stream.
const STREAM_TIMEOUT: Duration = Duration::from_secs(60);
const SLOTS: usize = 8;
/// How long a connection may wait for a free slot before it is answered 503.
const SLOT_WAIT: Duration = Duration::from_secs(2);
/// A probe's `bytes=0-0` answer is read to its end (up to this much, this quickly) so its
/// keep-alive connection goes back to the pool and playback skips a fresh TCP+TLS handshake.
const PROBE_DRAIN_LIMIT: usize = 64 * 1024;
const PROBE_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// Smallest size a probed source may have to count as playable media. Debrid status clips and
/// error videos are well under 2 MiB; the old 50 MiB floor also rejected short legitimate files.
const PROBE_MIN_BYTES: u64 = 2 * 1024 * 1024;
/// Pause after a transient accept() failure (EMFILE, ECONNABORTED) instead of
/// abandoning the lease's listener for good.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(50);
/// Window of streamed media bytes between passive CDN throughput samples.
const BANDWIDTH_WINDOW_BYTES: u64 = 2 * 1024 * 1024;
/// Minimum sample size and active read time for a valid throughput reading.
const BANDWIDTH_MIN_BYTES: u64 = 256 * 1024;
const BANDWIDTH_MIN_ELAPSED: Duration = Duration::from_millis(5);
/// How long a passive/probed CDN throughput reading stays fresh before decaying out.
const BANDWIDTH_TTL: Duration = Duration::from_secs(15 * 60);

/// Rolling EWMA of sustained upstream CDN download throughput (Mbps).
/// Updated passively during streaming (measuring only active upstream reads, not
/// player-throttled writes) and seeded during autoplay probing.
#[derive(Default)]
struct BandwidthTracker {
    state: Mutex<Option<(f64, Instant)>>,
}

impl BandwidthTracker {
    fn record(&self, bytes: u64, elapsed: Duration) {
        if bytes < BANDWIDTH_MIN_BYTES || elapsed < BANDWIDTH_MIN_ELAPSED {
            return;
        }
        let secs = elapsed.as_secs_f64();
        if secs <= 0.0 {
            return;
        }
        let sample = (bytes as f64 * 8.0 / secs / 1e6).clamp(0.5, 2000.0);
        let now = Instant::now();
        let Ok(mut guard) = self.state.lock() else {
            return;
        };
        let next = match *guard {
            Some((prev, at)) if now.duration_since(at) < BANDWIDTH_TTL => {
                // React faster when bandwidth drops so buffering is avoided promptly.
                let alpha = if sample < prev * 0.7 { 0.55 } else { 0.35 };
                prev * (1.0 - alpha) + sample * alpha
            }
            _ => sample,
        };
        *guard = Some((next, now));
    }

    fn estimated_mbps(&self) -> Option<f64> {
        let guard = self.state.lock().ok()?;
        let (mbps, at) = (*guard)?;
        (at.elapsed() < BANDWIDTH_TTL).then_some(mbps)
    }
}

/// Own one active media lease. Replacement, stop and Drop cancel all lease IO.
pub struct MediaProxy {
    active: Mutex<Option<Active>>,
    client: Client,
    /// Per-read/write idle deadline for streaming bodies. Injectable so tests can
    /// verify expiry without waiting out the production CDN-miss allowance.
    stream_timeout: Duration,
    bandwidth: Arc<BandwidthTracker>,
}
struct Active {
    id: String,
    cancel: CancellationToken,
    source_bytes: Arc<AtomicU64>,
    debrid_status: Arc<Mutex<Option<&'static str>>>,
}
struct Lease {
    token: String,
    authority: String,
    original: Url,
    headers: HeaderMap,
    allow_http: bool,
    cancel: CancellationToken,
    client: Client,
    stream_timeout: Duration,
    /// Total size of the source file as the server reports it; 0 = unknown.
    source_bytes: Arc<AtomicU64>,
    /// Set when the source redirected to a debrid status clip instead of the file.
    debrid_status: Arc<Mutex<Option<&'static str>>>,
    bandwidth: Arc<BandwidthTracker>,
}
impl Default for MediaProxy {
    fn default() -> Self {
        Self::new()
    }
}
/// Validate every configured header (types, reserved names, total size) without
/// creating a lease. The Android bridge uses this to reject a malformed
/// replacement before it tears down the currently playing relay.
pub fn validate_headers(value: &Value) -> Result<()> {
    scoped_headers(value).map(|_| ())
}
/// Apply exactly the source-URL rules `MediaProxy::prepare` enforces (canonical
/// authority, no credentials/fragment/backslash, scoped HTTP consent) so the
/// bridge can reject a replacement before stopping the current relay.
pub fn validate_source(url: &str, allow_http: bool) -> Result<String> {
    validate_reference(url)?;
    let url = Url::parse(url).context("invalid media URL")?;
    validate_url(&url, allow_http)?;
    Ok(url.to_string())
}

impl MediaProxy {
    pub fn new() -> Self {
        Self::with_stream_timeout(STREAM_TIMEOUT)
    }
    /// Production uses the generous CDN-miss allowance; tests may shorten it to
    /// observe idle expiry in real time without a slow suite.
    pub fn with_stream_timeout(stream_timeout: Duration) -> Self {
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
            .connect_timeout(IO_TIMEOUT)
            .build()
            .expect("rustls client initialization");
        Self {
            active: Mutex::new(None),
            client,
            stream_timeout,
            bandwidth: Arc::new(BandwidthTracker::default()),
        }
    }
    /// Estimated sustained upstream CDN throughput in Mbps from recent playback
    /// or autoplay probes; None when no fresh reading exists.
    pub fn estimated_mbps(&self) -> Option<f64> {
        self.bandwidth.estimated_mbps()
    }
    /// Feed a throughput measurement (e.g. from an autoplay header burst) into
    /// the rolling CDN estimator.
    pub fn record_bandwidth_sample(&self, bytes: u64, elapsed: Duration) {
        self.bandwidth.record(bytes, elapsed);
    }
    /// Validate before replacing the previous lease. No upstream request occurs here.
    pub async fn prepare(&self, url: &str, headers: &Value, allow_http: bool) -> Result<Value> {
        validate_reference(url)?;
        let url = Url::parse(url).context("invalid media URL")?;
        validate_url(&url, allow_http)?;
        let headers = scoped_headers(headers)?;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let authority = listener.local_addr()?.to_string();
        let token = random_id();
        let id = random_id();
        let cancel = CancellationToken::new();
        let source_bytes = Arc::new(AtomicU64::new(0));
        let debrid_status = Arc::new(Mutex::new(None));
        let lease = Arc::new(Lease {
            token,
            authority,
            original: url.clone(),
            headers,
            allow_http,
            cancel: cancel.clone(),
            client: self.client.clone(),
            stream_timeout: self.stream_timeout,
            source_bytes: Arc::clone(&source_bytes),
            debrid_status: Arc::clone(&debrid_status),
            bandwidth: Arc::clone(&self.bandwidth),
        });
        let local = lease.local_url(&url)?;
        let mut active = self
            .active
            .lock()
            .map_err(|_| anyhow!("proxy state unavailable"))?;
        if let Some(old) = active.replace(Active {
            id: id.clone(),
            cancel,
            source_bytes,
            debrid_status,
        }) {
            old.cancel.cancel();
        }
        tokio::spawn(serve(listener, lease));
        Ok(json!({"url":local,"lease_id":id,"transport":"direct","via":"rust-proxy"}))
    }
    /// Size of the current source file from the server's own headers
    /// (Content-Range total or a full Content-Length), once it has been read.
    pub fn source_size(&self) -> Option<u64> {
        let active = self.active.lock().ok()?;
        let bytes = active.as_ref()?.source_bytes.load(Ordering::Relaxed);
        (bytes > 0).then_some(bytes)
    }
    /// Checks that a source really delivers a film before playback: one byte
    /// is requested through the same redirect, header and consent rules as
    /// the relay. Debrid status clips, error statuses and tiny files fail.
    /// Returns {"ok", "status", "bytes", "debrid_status"}.
    pub async fn probe(&self, url: &str, headers: &Value, allow_http: bool) -> Result<Value> {
        validate_reference(url)?;
        let original = Url::parse(url).context("invalid media URL")?;
        validate_url(&original, allow_http)?;
        let probe = Lease {
            token: random_id(),
            authority: "probe.invalid".into(),
            original: original.clone(),
            headers: scoped_headers(headers)?,
            allow_http,
            cancel: CancellationToken::new(),
            client: self.client.clone(),
            stream_timeout: self.stream_timeout,
            source_bytes: Arc::new(AtomicU64::new(0)),
            debrid_status: Arc::new(Mutex::new(None)),
            bandwidth: Arc::clone(&self.bandwidth),
        };
        let mut range = HeaderMap::new();
        range.insert("range", HeaderValue::from_static("bytes=0-0"));
        let (response, final_url) = probe.fetch(original.clone(), Method::GET, &range).await?;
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
    /// "downloading" or "failed" when the current source turned out to be a
    /// debrid status clip (torrent not cached yet, cancelled, over a limit…).
    pub fn debrid_status(&self) -> Option<&'static str> {
        let active = self.active.lock().ok()?;
        let status = active.as_ref()?.debrid_status.lock().ok()?;
        *status
    }
    /// None stops the current lease; a stale ID deliberately does nothing.
    pub async fn stop(&self, lease_id: Option<&str>) -> Result<()> {
        let mut active = self
            .active
            .lock()
            .map_err(|_| anyhow!("proxy state unavailable"))?;
        if active
            .as_ref()
            .is_some_and(|a| lease_id.is_none_or(|id| id == a.id))
        {
            if let Some(old) = active.take() {
                old.cancel.cancel();
            }
        }
        Ok(())
    }
}
impl Drop for MediaProxy {
    fn drop(&mut self) {
        if let Ok(active) = self.active.get_mut() {
            if let Some(a) = active.take() {
                a.cancel.cancel();
            }
        }
    }
}
fn random_id() -> String {
    let mut bytes = [0; 32];
    // A lease token must be unguessable: without OS randomness, no relay.
    getrandom::fill(&mut bytes).expect("OS random numbers");
    hex(&bytes)
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn unhex(s: &str) -> Result<String> {
    ensure!(
        s.is_ascii() && s.len() <= 2048 && s.len().is_multiple_of(2),
        "bad route origin"
    );
    let bytes = (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16))
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(String::from_utf8(bytes)?)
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
/// Length-then-XOR comparison that does not exit at the first differing byte.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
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
        ensure!(
            !matches!(
                name.as_str(),
                "host"
                    | "connection"
                    | "proxy-connection"
                    | "proxy-authorization"
                    | "transfer-encoding"
                    | "content-length"
                    | "te"
                    | "trailer"
                    | "upgrade"
                    | "accept-encoding"
            ),
            "reserved relay header"
        );
        total += key.len() + value.len() + 4;
        ensure!(total <= HEADER_LIMIT, "upstream headers too large");
        ensure!(!out.contains_key(&name), "duplicate configured header");
        out.insert(name, HeaderValue::from_str(value)?);
    }
    Ok(out)
}
impl Lease {
    fn validate_url(&self, url: &Url) -> Result<()> {
        validate_target_url(url, self.allow_http, is_loopback(&self.original))
    }
    fn local_url(&self, url: &Url) -> Result<String> {
        self.validate_url(url)?;
        let origin = url.origin().ascii_serialization();
        let mut result = format!(
            "http://{}/{}/{}/{}",
            self.authority,
            self.token,
            hex(origin.as_bytes()),
            url.path().strip_prefix('/').unwrap_or(url.path())
        );
        if let Some(q) = url.query() {
            result.push('?');
            result.push_str(q);
        }
        Ok(result)
    }
    fn target(&self, path: &str) -> Result<Url> {
        ensure!(path.starts_with('/'), "request target must be origin-form");
        let (given, rest) = path[1..]
            .split_once('/')
            .ok_or_else(|| anyhow!("unknown token"))?;
        ensure!(
            constant_time_eq(given.as_bytes(), self.token.as_bytes()),
            "unknown token"
        );
        let (origin, path) = rest.split_once('/').ok_or_else(|| anyhow!("bad route"))?;
        ensure!(
            origin.bytes().all(|b| b.is_ascii_hexdigit()),
            "bad route origin"
        );
        let origin = unhex(origin)?;
        let parsed = Url::parse(&origin)?;
        ensure!(
            parsed.origin().ascii_serialization() == origin,
            "noncanonical origin"
        );
        ensure!(
            !path.bytes().any(|b| b <= 32 || b == 127 || b == b'\\') && !path.contains('#'),
            "invalid route path"
        );
        let target = Url::parse(&format!("{origin}/{path}"))?;
        ensure!(same_origin(&parsed, &target), "route changed origin");
        self.validate_url(&target)?;
        Ok(target)
    }
    fn map_reference(&self, base: &Url, reference: &str) -> Result<String> {
        validate_reference(reference)?;
        ensure!(!reference.is_empty(), "empty media reference");
        ensure!(
            !reference.contains("{$"),
            "HLS variable substitution is unsupported"
        );
        self.local_url(&base.join(reference)?)
    }
    async fn fetch(
        &self,
        mut url: Url,
        method: Method,
        incoming: &HeaderMap,
    ) -> Result<(Response, Url)> {
        for hop in 0..=8 {
            self.validate_url(&url)?;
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
            // Only range/cache validators from the engine, never its auth/cookies.
            for name in ["range", "if-range", "if-none-match", "if-modified-since"] {
                if let Some(value) = incoming.get(name) {
                    headers.insert(name, value.clone());
                }
            }
            let req = self
                .client
                .request(method.clone(), url.clone())
                .headers(headers);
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
async fn serve(listener: TcpListener, lease: Arc<Lease>) {
    let slots = Arc::new(Semaphore::new(SLOTS));
    loop {
        tokio::select! {
            biased;
            _ = lease.cancel.cancelled() => break,
            accepted = listener.accept() => {
                let (stream,peer) = match accepted {
                    Ok(accepted) => accepted,
                    Err(_) => {
                        tokio::select! { biased; _ = lease.cancel.cancelled() => break, _ = tokio::time::sleep(ACCEPT_BACKOFF) => continue }
                    }
                };
                if !peer.ip().is_loopback() { continue; }
                let lease = lease.clone();
                let slots = slots.clone();
                tokio::spawn(async move {
                    let mut stream = stream;
                    // All slots busy: wait briefly, then answer 503 rather than drop the socket.
                    let permit = tokio::select! {
                        biased;
                        _ = lease.cancel.cancelled() => return,
                        permit = timeout(SLOT_WAIT, slots.acquire_owned()) => permit,
                    };
                    let Ok(Ok(_permit)) = permit else {
                        busy(&mut stream).await;
                        return;
                    };
                    tokio::select! { biased; _ = lease.cancel.cancelled() => {}, _ = handle(stream,&lease) => {} }
                });
            }
        }
    }
}
/// Answer 503 to a connection no slot could take. Its request is read first (briefly), so
/// closing does not reset the connection before the client sees the answer.
async fn busy(stream: &mut TcpStream) {
    let mut sink = [0; HEADER_LIMIT];
    let _ = timeout(Duration::from_millis(250), stream.read(&mut sink)).await;
    let _ = send_error(stream, 503).await;
}
struct Request {
    method: Method,
    target: String,
    headers: HeaderMap,
}
async fn read_request(stream: &mut TcpStream, authority: &str) -> Result<Request> {
    let mut bytes = Vec::with_capacity(1024);
    timeout(IO_TIMEOUT, async {
        loop {
            let mut b = [0; 512];
            let n = stream.read(&mut b).await?;
            ensure!(n != 0, "client closed headers");
            bytes.extend_from_slice(&b[..n]);
            ensure!(bytes.len() <= HEADER_LIMIT, "request headers too large");
            if bytes.windows(4).any(|s| s == b"\r\n\r\n") {
                break;
            }
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("request header timeout")??;
    let text = std::str::from_utf8(&bytes)?;
    let end = text
        .find("\r\n\r\n")
        .ok_or_else(|| anyhow!("bad request"))?;
    ensure!(
        end + 4 == bytes.len(),
        "request body/pipelining is unsupported"
    );
    let mut lines = text[..end].split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let method = match first.next() {
        Some("GET") => Method::GET,
        Some("HEAD") => Method::HEAD,
        _ => bail!("method not allowed"),
    };
    let target = first
        .next()
        .ok_or_else(|| anyhow!("missing target"))?
        .to_string();
    ensure!(
        !target.bytes().any(|b| b < 33 || b == 127),
        "invalid target"
    );
    ensure!(
        matches!(first.next(), Some("HTTP/1.0" | "HTTP/1.1")) && first.next().is_none(),
        "invalid request line"
    );
    let mut headers = HeaderMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(|| anyhow!("bad header"))?;
        ensure!(
            !name
                .bytes()
                .chain(value.bytes())
                .any(|b| b < 32 || b == 127),
            "invalid header control"
        );
        let name = HeaderName::from_bytes(name.as_bytes())?;
        ensure!(!headers.contains_key(&name), "duplicate request header");
        headers.insert(name, HeaderValue::from_str(value.trim())?);
    }
    ensure!(
        headers.get("host").and_then(|v| v.to_str().ok()) == Some(authority),
        "invalid Host"
    );
    ensure!(
        !headers.contains_key("transfer-encoding")
            && headers.get("content-length").is_none_or(|v| v == "0"),
        "request body unsupported"
    );
    Ok(Request {
        method,
        target,
        headers,
    })
}
async fn handle(mut stream: TcpStream, lease: &Lease) -> Result<()> {
    let request = match read_request(&mut stream, &lease.authority).await {
        Ok(req) => req,
        Err(e) => {
            let status = if e.to_string().contains("method not allowed") {
                405
            } else {
                400
            };
            let _ = send_error(&mut stream, status).await;
            return Ok(());
        }
    };
    let target = match lease.target(&request.target) {
        Ok(target) => target,
        Err(_) => {
            send_error(&mut stream, 404).await?;
            return Ok(());
        }
    };
    let (mut reader, mut writer) = stream.into_split();
    let mut disconnect = [0; 1];
    tokio::select! {
        _ = reader.read(&mut disconnect) => Ok(()),
        result = relay(&mut writer,lease,request,target) => result,
    }
}
async fn send_error<W: AsyncWriteExt + Unpin>(writer: &mut W, status: u16) -> Result<()> {
    let reason = match status {
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        503 => "Service Unavailable",
        _ => "Bad Gateway",
    };
    let message =
        format!("HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    timeout(IO_TIMEOUT, writer.write_all(message.as_bytes())).await??;
    Ok(())
}
/// One upstream chunk with an idle deadline; no whole-movie deadline.
/// Returns `bytes::Bytes` directly to avoid copying every chunk of large 4K streams into a fresh Vec.
async fn chunk(
    response: &mut Response,
    stream_timeout: Duration,
) -> Result<Option<impl std::ops::Deref<Target = [u8]>>> {
    timeout(stream_timeout, response.chunk())
        .await
        .context("upstream body idle timeout")?
        .map_err(upstream_error)
}
/// Buffer only formats that require complete validation before exposing bytes.
/// Progressive binary media never enters this path.
async fn buffer_body(
    response: &mut Response,
    body: &mut Vec<u8>,
    limit: usize,
    stream_timeout: Duration,
) -> Result<()> {
    ensure!(body.len() <= limit, "buffered document too large");
    while let Some(bytes) = chunk(response, stream_timeout).await? {
        ensure!(
            bytes.len() <= limit - body.len(),
            "buffered document too large"
        );
        body.extend_from_slice(&bytes);
    }
    Ok(())
}
async fn write_bytes<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    bytes: &[u8],
    stream_timeout: Duration,
) -> Result<()> {
    // Each successful write resets the idle deadline; no whole-movie deadline.
    let mut rest = bytes;
    while !rest.is_empty() {
        let n = timeout(stream_timeout, writer.write(rest))
            .await
            .context("client body idle timeout")??;
        ensure!(n > 0, "client disconnected");
        rest = &rest[n..];
    }
    Ok(())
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestedRange {
    From(u64),
    Bounds(u64, u64),
    Suffix(u64),
}

fn parse_client_range(headers: &HeaderMap) -> Option<RequestedRange> {
    let raw = headers.get("range")?.to_str().ok()?.trim();
    let spec = raw.strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    match (start_s.is_empty(), end_s.is_empty()) {
        (true, false) => {
            if !end_s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let suffix = end_s.parse::<u64>().ok()?;
            (suffix > 0).then_some(RequestedRange::Suffix(suffix))
        }
        (false, true) => {
            if !start_s.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            Some(RequestedRange::From(start_s.parse::<u64>().ok()?))
        }
        (false, false) => {
            if !start_s.bytes().all(|b| b.is_ascii_digit())
                || !end_s.bytes().all(|b| b.is_ascii_digit())
            {
                return None;
            }
            let (start, end) = (start_s.parse::<u64>().ok()?, end_s.parse::<u64>().ok()?);
            (start <= end).then_some(RequestedRange::Bounds(start, end))
        }
        (true, true) => None,
    }
}

fn single_range_length(headers: &HeaderMap, requested: Option<RequestedRange>) -> Option<u64> {
    let range = headers
        .get("content-range")?
        .to_str()
        .ok()?
        .strip_prefix("bytes ")?;
    let (span, total) = range.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    if ![start, end]
        .iter()
        .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        || (total != "*" && (total.is_empty() || !total.bytes().all(|b| b.is_ascii_digit())))
    {
        return None;
    }
    let (start, end) = (start.parse::<u64>().ok()?, end.parse::<u64>().ok()?);
    let length = end.checked_sub(start)?.checked_add(1)?;
    let total_val = if total == "*" {
        None
    } else {
        let n = total.parse::<u64>().ok()?;
        if n <= end {
            return None;
        }
        Some(n)
    };
    if let Some(req) = requested {
        match req {
            RequestedRange::From(req_start) => {
                if start != req_start {
                    return None;
                }
            }
            RequestedRange::Bounds(req_start, req_end) => {
                if start != req_start || end > req_end {
                    return None;
                }
                if let Some(t) = total_val {
                    if end != req_end.min(t - 1) {
                        return None;
                    }
                }
            }
            RequestedRange::Suffix(suffix) => {
                let t = total_val?;
                let expected_start = t.saturating_sub(suffix);
                if start != expected_start || end != t - 1 {
                    return None;
                }
            }
        }
    }
    if !headers
        .get("content-length")
        .is_none_or(|v| v.to_str().ok().and_then(|v| v.parse::<u64>().ok()) == Some(length))
    {
        return None;
    }
    Some(length)
}
fn is_text_prefix(bytes: &[u8]) -> bool {
    // Classification is separate from lossy ASCII markup sniffing below. Raw
    // encrypted keys/media can contain invalid UTF-8 without being plaintext.
    // A split final UTF-8 codepoint is not evidence of a binary format.
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) if error.error_len().is_none() => {
            std::str::from_utf8(&bytes[..error.valid_up_to()]).unwrap_or("")
        }
        Err(_) => return false,
    };
    text.chars()
        .all(|c| !c.is_control() || matches!(c, '\r' | '\n' | '\t'))
}
/// A subtitle rendition's declared MIME type or file extension. This is only a
/// hint: the body must also be positively recognized as a subtitle, otherwise a
/// mislabeled response could smuggle a playlist past the manifest rewrite layer.
fn is_subtitle_resource(content_type: &str, path: &str) -> bool {
    matches!(
        content_type,
        "text/vtt" | "application/ttml+xml" | "application/x-subrip" | "text/srt" | "text/ttml"
    ) || path.ends_with(".vtt")
        || path.ends_with(".ttml")
        || path.ends_with(".dfxp")
        || path.ends_with(".srt")
}
/// A raw AES-128 key is exactly 16 bytes. Printable keys would otherwise match the
/// "unknown plain text is a hidden playlist" rule and be rejected with 502.
fn is_aes_key_body(
    content_type: &str,
    prefix: &[u8],
    declared: Option<u64>,
    headers: &HeaderMap,
) -> bool {
    // A 16-byte slice of a larger representation is NOT a complete AES key.
    // Otherwise ID3 metadata could bypass inspection in 16-byte range fragments.
    let whole = !headers.contains_key("content-range")
        || (single_range_length(headers, None) == Some(16)
            && headers
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(|value| value.rsplit_once('/'))
                .is_some_and(|(_, total)| total.parse::<u64>().ok() == Some(16)));
    whole
        && declared == Some(16)
        && prefix.len() == 16
        && !prefix.contains(&b'\n')
        && !prefix.contains(&b'\r')
        && (content_type.is_empty()
            || content_type == "application/octet-stream"
            || content_type == "binary/octet-stream"
            || content_type.starts_with("application/x-")
            || content_type.starts_with("text/plain"))
}
fn wide_markup(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0xff, 0xfe])
        || bytes.starts_with(&[0xfe, 0xff])
        || bytes.starts_with(&[0, 0, 0xfe, 0xff])
    {
        return true;
    }
    for little in [true, false] {
        let units = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| {
                if little {
                    u16::from_le_bytes([b[0], b[1]])
                } else {
                    u16::from_be_bytes([b[0], b[1]])
                }
            })
            .collect::<Vec<_>>();
        if decoded_markup(bytes, &String::from_utf16_lossy(&units)) {
            return true;
        }
        let text = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .filter_map(|b| {
                char::from_u32(if little {
                    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
                } else {
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
                })
            })
            .collect::<String>();
        if decoded_markup(bytes, &text) {
            return true;
        }
    }
    false
}
/// Whether `text`, one UTF-16/UTF-32 decoding of `bytes`, is plain ASCII text
/// hidden by zero bytes, or begins like a manifest, subtitle or URL list.
fn decoded_markup(bytes: &[u8], text: &str) -> bool {
    if bytes.len() >= 16
        && bytes.contains(&0)
        && !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii() && (!c.is_control() || c.is_ascii_whitespace()))
    {
        return true;
    }
    let text = text.trim_start();
    text.starts_with(['<', '#', '[']) || text.starts_with("http:") || text.starts_with("https:")
}
/// FFmpeg strips ID3 before probing/reading a demuxer. Inspect the payload after
/// bounded ID3 metadata too, otherwise a binary prefix can hide an HLS document
/// even without a subtitle MIME/extension (including through an upstream redirect).
/// Ordinary ID3-tagged audio remains streaming; only metadata plus a sniff window
/// is accumulated, never the rest of a movie/audio file.
async fn inspect_id3_payload(
    response: &mut Response,
    prefix: &mut Vec<u8>,
    representation_continues: bool,
    stream_timeout: Duration,
) -> Result<()> {
    // A tiny range can split even the magic/header. Never let reconnect assemble
    // an ID3 document from independently unclassified fragments.
    ensure!(
        prefix.is_empty()
            || prefix.len() >= 10
            || (!b"ID3".starts_with(prefix) && !prefix.starts_with(b"ID3")),
        "incomplete ID3 header"
    );
    let mut offset = 0;
    let mut tags = 0;
    while prefix.len().saturating_sub(offset) >= 10 {
        let h = &prefix[offset..offset + 10];
        // Match the bundled FFmpeg's ff_id3v2_match/tag_len, including footer.
        if !h.starts_with(b"ID3")
            || h[3] == 0xff
            || h[4] == 0xff
            || h[6..10].iter().any(|b| b & 0x80 != 0)
        {
            break;
        }
        tags += 1;
        ensure!(tags <= 64, "ID3 metadata count limit");
        let length = h[6..10]
            .iter()
            .fold(0_usize, |n, b| (n << 7) | usize::from(*b));
        offset += 10 + length + if h[5] & 0x10 != 0 { 10 } else { 0 };
        ensure!(offset <= MANIFEST_LIMIT, "ID3 metadata too large");
        while prefix.len() < offset + 512 {
            match chunk(response, stream_timeout).await? {
                Some(bytes) => {
                    ensure!(
                        prefix.len() + bytes.len() <= MANIFEST_LIMIT + 65_536,
                        "ID3 sniff buffer too large"
                    );
                    prefix.extend_from_slice(&bytes);
                }
                None => break,
            }
        }
        ensure!(prefix.len() >= offset, "truncated ID3 metadata");
    }
    if offset != 0 {
        ensure!(
            !representation_continues || prefix.len() >= offset + 512,
            "incomplete ID3 payload window"
        );
        let sample = &prefix[offset..prefix.len().min(offset + 512)];
        let text = String::from_utf8_lossy(sample);
        let text = text.trim_start_matches('\u{feff}').trim_start();
        ensure!(
            sample.is_empty()
                || (!is_text_prefix(sample)
                    && !wide_markup(sample)
                    && !text.starts_with(['<', '#', '['])
                    && !text.starts_with("WEBVTT")
                    && !text.starts_with("http:")
                    && !text.starts_with("https:")),
            "ID3-wrapped textual media unsupported"
        );
    }
    Ok(())
}

/// Debrid add-ons (Torrentio, MediaFusion, Comet…) redirect to a status video
/// such as /videos/downloading_v2.mp4 or /videos/failed_access_v2.mp4 when a
/// torrent is not cached, was cancelled or hit a limit.
fn debrid_status_clip(url: &Url) -> Option<&'static str> {
    let path = url.path().to_ascii_lowercase();
    let (folder, file) = path.rsplit_once('/')?;
    let stem = file.strip_suffix(".mp4")?;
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
fn range_ends_at_eof(headers: &HeaderMap) -> bool {
    headers
        .get("content-range")
        .and_then(|v| v.to_str().ok())
        .and_then(|value| value.rsplit_once('-'))
        .and_then(|(_, tail)| tail.split_once('/'))
        .and_then(|(end, total)| Some((end.parse::<u64>().ok()?, total.parse::<u64>().ok()?)))
        .is_some_and(|(end, total)| end.checked_add(1) == Some(total))
}

async fn relay<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    lease: &Lease,
    request: Request,
    target: Url,
) -> Result<()> {
    let is_source = target == lease.original;
    let (mut response, final_url) = match lease
        .fetch(target, request.method.clone(), &request.headers)
        .await
    {
        Ok(r) => r,
        Err(_) => {
            send_error(writer, 502).await?;
            return Ok(());
        }
    };
    let headers = response.headers().clone();
    // A debrid service that cannot deliver the file redirects to a short status
    // clip. Never play it as the film: refuse it and report why.
    if is_source {
        if let Some(status) = debrid_status_clip(&final_url) {
            if let Ok(mut slot) = lease.debrid_status.lock() {
                *slot = Some(status);
            }
            send_error(writer, 502).await?;
            return Ok(());
        }
    }
    // Never relay compressed unknown bodies: they could conceal a playlist that
    // the native engine subsequently decompresses and follows outside this relay.
    if !safe_response_headers(&headers)
        || headers
            .get("content-encoding")
            .is_some_and(|v| v != "identity")
    {
        send_error(writer, 502).await?;
        return Ok(());
    }
    let status = response.status();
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
    let mut kind =
        if content_type.contains("mpegurl") || path.ends_with(".m3u8") || path.ends_with(".m3u") {
            Some("hls")
        } else if content_type == "application/dash+xml" || path.ends_with(".mpd") {
            Some("dash")
        } else {
            None
        };
    let head = request.method == Method::HEAD;
    let range_length = if status.as_u16() == 206 {
        if request.headers.contains_key("range") {
            parse_client_range(&request.headers)
                .and_then(|req| single_range_length(&headers, Some(req)))
        } else {
            single_range_length(&headers, None)
        }
    } else {
        None
    };
    let declared_length = headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if status.is_informational()
        || (status.as_u16() == 206 && range_length.is_none())
        || (headers.contains_key("content-range") && !matches!(status.as_u16(), 206 | 416))
    {
        send_error(writer, 502).await?;
        return Ok(());
    }
    // Remember the source file's real size for the player's file information.
    if is_source && kind.is_none() {
        let total = match status.as_u16() {
            206 => content_range_total(&headers),
            200 => declared_length,
            _ => None,
        };
        if let Some(total) = total.filter(|n| *n > 0) {
            lease.source_bytes.store(total, Ordering::Relaxed);
        }
    }
    // Preserve error status/Content-Range (notably 416), but never give native
    // demuxers an HTML/playlist error page. There is no reason to download it.
    let discard_body = !head && !status.is_success() && kind.is_none();
    let mut prefix = Vec::new();
    let mut validated_subtitle = None;
    if !head && !discard_body {
        // Inspect only a bounded prefix, not UTF-8 validity of an entire binary
        // chunk. A binary byte after an M3U/XML header must not mask that header.
        loop {
            match chunk(&mut response, lease.stream_timeout).await {
                Ok(Some(bytes)) => prefix.extend_from_slice(&bytes),
                Ok(None) => break,
                Err(_) => {
                    send_error(writer, 502).await?;
                    return Ok(());
                }
            }
            let sample = &prefix[..prefix.len().min(512)];
            if prefix.len() >= 512 || (prefix.len() >= 32 && !is_text_prefix(sample)) {
                break;
            }
        }
        if !is_aes_key_body(&content_type, &prefix, declared_length, &headers)
            && inspect_id3_payload(
                &mut response,
                &mut prefix,
                status.as_u16() == 206 && !range_ends_at_eof(&headers),
                lease.stream_timeout,
            )
            .await
            .is_err()
        {
            send_error(writer, 502).await?;
            return Ok(());
        }
        let sample = &prefix[..prefix.len().min(512)];
        let sniff = String::from_utf8_lossy(sample);
        let sniff = sniff.trim_start_matches('\u{feff}').trim_start();
        if wide_markup(sample) {
            send_error(writer, 502).await?;
            return Ok(());
        }
        // Small byte ranges may legitimately contain only printable codec or
        // container bytes. Accept them only with validated single-range framing,
        // a binary-media MIME, and no playlist-like lines/URI prefix.
        let ascii_range = status.as_u16() == 206
            && (content_type.starts_with("video/")
                || content_type.starts_with("audio/")
                || content_type == "application/octet-stream")
            && !sample.contains(&b'\n')
            && !sample.contains(&b'\r')
            && !["http:", "https:", "//", "./", "../", "/"]
                .iter()
                .any(|p| sniff.starts_with(p));
        let aes_key = is_aes_key_body(&content_type, &prefix, declared_length, &headers);
        // Binary 206 byte-range seeks into video/audio files have a ~5% chance of starting with
        // random bytes like '0'-'9', '<', '#', or '['. When the sample is genuinely binary
        // (not UTF-8 text) and does not begin with a real manifest/markup signature, never
        // mistake a mid-file codec frame for a subtitle or text document.
        let binary_media_range = status.as_u16() == 206
            && (content_type.starts_with("video/")
                || content_type.starts_with("audio/")
                || content_type == "application/octet-stream")
            && !is_text_prefix(sample)
            && !sniff.starts_with("#EXTM3U")
            && !sniff.starts_with("WEBVTT")
            && !sniff.starts_with("<MPD")
            && !sniff.starts_with("<tt")
            && !sniff.starts_with("<?xml")
            && !sniff.starts_with("<!DOCTYPE")
            && !sniff.starts_with("<html")
            && !sniff.starts_with("<HTML");
        // A complete AES key is raw key material even when a key byte happens to
        // be '<'; honouring the exemption everywhere keeps it out of the subtitle
        // and manifest classifiers (a 1-in-256 key used to fail with 502).
        let xml_candidate = !aes_key && !binary_media_range && sniff.starts_with('<');
        let unknown_text = is_text_prefix(sample) && !sample.is_empty() && !ascii_range
            || content_type.starts_with("text/")
            || content_type.contains("xml")
            || content_type.contains("json")
            || content_type.contains("html")
            || content_type.starts_with("multipart/")
            || (!binary_media_range && sniff.starts_with(['#', '[']))
            || (!binary_media_range && sample.starts_with(&[0xff, 0xfe]))
            || (!binary_media_range && sample.starts_with(&[0xfe, 0xff]))
            || (!binary_media_range && sample.starts_with(&[0, 0, 0xfe, 0xff]))
            || sample.starts_with(&[0x1f, 0x8b]);
        // Hints select a validation path, NEVER a pass-through exemption. Only
        // full, bounded documents can be subtitles. No scanning past ID3/garbage
        // for a <tt> root, and no 512-byte approval of an unchecked remainder.
        let subtitle_candidate = is_subtitle_resource(&content_type, &path)
            || sniff.starts_with("WEBVTT")
            || (!aes_key
                && !ascii_range
                && !binary_media_range
                && sniff.starts_with(|c: char| c.is_ascii_digit()))
            || xml_candidate;
        if sniff.starts_with("#EXTM3U") {
            kind = Some("hls");
        } else if kind.is_none() && subtitle_candidate {
            let buffered = async {
                ensure!(
                    status.is_success() && status.as_u16() != 206,
                    "partial/error subtitles unsupported"
                );
                ensure!(
                    declared_length.is_none_or(|n| n <= subtitle::LIMIT as u64),
                    "subtitle too large"
                );
                buffer_body(
                    &mut response,
                    &mut prefix,
                    subtitle::LIMIT,
                    lease.stream_timeout,
                )
                .await
            }
            .await;
            if buffered.is_err() {
                send_error(writer, 502).await?;
                return Ok(());
            }
            match subtitle::parse(&prefix, &lease.cancel) {
                Ok(subtitle) => validated_subtitle = Some(subtitle),
                // XML that is not text-only TTML must still pass the DASH
                // parser/rewriter; HTML and malformed/unsafe TTML fail there.
                Err(_) if xml_candidate => kind = Some("dash"),
                Err(_) => {
                    send_error(writer, 502).await?;
                    return Ok(());
                }
            }
        }
        if kind.is_none() && validated_subtitle.is_none() && !aes_key && unknown_text {
            send_error(writer, 502).await?;
            return Ok(());
        }
    }
    if !head && range_length.is_some_and(|n| prefix.len() as u64 > n) {
        send_error(writer, 502).await?;
        return Ok(());
    }
    let mut output_content_type = validated_subtitle.as_ref().map(|s| s.content_type);
    let mut rewritten = validated_subtitle.map(|s| s.body);
    if let Some(kind) = kind {
        if !head {
            let result = async {
                ensure!(
                    status.is_success() && status.as_u16() != 206,
                    "partial/error manifests unsupported"
                );
                ensure!(
                    headers
                        .get("content-encoding")
                        .is_none_or(|v| v == "identity"),
                    "encoded manifests unsupported"
                );
                ensure!(prefix.len() <= MANIFEST_LIMIT, "manifest too large");
                while let Some(bytes) = chunk(&mut response, lease.stream_timeout).await? {
                    ensure!(
                        prefix.len() + bytes.len() <= MANIFEST_LIMIT,
                        "manifest too large"
                    );
                    prefix.extend_from_slice(&bytes);
                }
                let text = std::str::from_utf8(&prefix).context("manifest is not UTF-8")?;
                if kind == "hls" {
                    manifest::hls(lease, &final_url, text)
                } else {
                    manifest::dash(lease, &final_url, text)
                }
            }
            .await;
            match result {
                Ok(body) => {
                    rewritten = Some(body.into_bytes());
                    output_content_type = Some(if kind == "hls" {
                        "application/vnd.apple.mpegurl"
                    } else {
                        "application/dash+xml"
                    });
                }
                Err(_) => {
                    send_error(writer, 502).await?;
                    return Ok(());
                }
            }
        }
    }
    let mut output = format!(
        "HTTP/1.1 {} {}\r\nConnection: close\r\n",
        status.as_u16(),
        status.canonical_reason().unwrap_or("Response")
    );
    if let Some(content_type) = output_content_type {
        output.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    for name in [
        "content-type",
        "content-range",
        "accept-ranges",
        "content-encoding",
        "etag",
        "last-modified",
    ] {
        if rewritten.is_some()
            && matches!(
                name,
                "content-type" | "content-range" | "accept-ranges" | "content-encoding" | "etag"
            )
        {
            continue;
        }
        if let Some(value) = headers.get(name) {
            if let Ok(value) = value.to_str() {
                output.push_str(&format!("{name}: {value}\r\n"));
            }
        }
    }
    if discard_body {
        output.push_str("Content-Length: 0\r\n");
    } else if let Some(body) = &rewritten {
        output.push_str(&format!("Content-Length: {}\r\n", body.len()));
    } else if let Some(length) = range_length {
        output.push_str(&format!("Content-Length: {length}\r\n"));
    } else if !(head && (kind.is_some() || is_subtitle_resource(&content_type, &path))) {
        if let Some(value) = headers.get("content-length").and_then(|v| v.to_str().ok()) {
            output.push_str(&format!("Content-Length: {value}\r\n"));
        }
    }
    output.push_str("\r\n");
    write_bytes(writer, output.as_bytes(), lease.stream_timeout).await?;
    if !head && !discard_body {
        if let Some(body) = rewritten {
            write_bytes(writer, &body, lease.stream_timeout).await?;
        } else {
            let mut sent = prefix.len() as u64;
            write_bytes(writer, &prefix, lease.stream_timeout).await?;
            let mut window_bytes = 0u64;
            let mut active_read = Duration::ZERO;
            let mut skip_after_pause = false;
            // Measure bandwidth on all streamed binary media (direct files and HLS/DASH segments).
            let measure_bw = is_source
                || content_type.starts_with("video/")
                || content_type.starts_with("audio/")
                || content_type == "application/octet-stream";
            loop {
                let read_started = Instant::now();
                let Some(bytes) = chunk(&mut response, lease.stream_timeout).await? else {
                    break;
                };
                if measure_bw && !skip_after_pause {
                    active_read += read_started.elapsed();
                    window_bytes += bytes.len() as u64;
                    if window_bytes >= BANDWIDTH_WINDOW_BYTES {
                        lease.bandwidth.record(window_bytes, active_read);
                        window_bytes = 0;
                        active_read = Duration::ZERO;
                    }
                }
                skip_after_pause = false;
                sent = sent
                    .checked_add(bytes.len() as u64)
                    .ok_or_else(|| anyhow!("body length overflow"))?;
                ensure!(
                    range_length.is_none_or(|n| sent <= n),
                    "oversized range body"
                );
                let write_started = Instant::now();
                write_bytes(writer, &bytes, lease.stream_timeout).await?;
                // After a player pause or slow consumer backpressure (>250 ms), the OS TCP receive
                // buffer fills up and drains immediately on resume, which would otherwise inject a
                // fake multi-gigabit spike into the bandwidth EWMA.
                if write_started.elapsed() > Duration::from_millis(250) {
                    window_bytes = 0;
                    active_read = Duration::ZERO;
                    skip_after_pause = true;
                }
            }
            if measure_bw && window_bytes >= BANDWIDTH_MIN_BYTES {
                lease.bandwidth.record(window_bytes, active_read);
            }
            ensure!(
                range_length.is_none_or(|n| sent == n),
                "truncated range body"
            );
        }
    }
    Ok(())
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
    fn lease() -> Lease {
        Lease {
            token: "token".to_string(),
            authority: "127.0.0.1:9999".to_string(),
            original: Url::parse("https://example.invalid/a").unwrap(),
            headers: HeaderMap::new(),
            allow_http: false,
            cancel: CancellationToken::new(),
            client: MediaProxy::new().client.clone(),
            stream_timeout: STREAM_TIMEOUT,
            source_bytes: Arc::new(AtomicU64::new(0)),
            debrid_status: Arc::new(Mutex::new(None)),
            bandwidth: Arc::new(BandwidthTracker::default()),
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
        assert_eq!(status("https://cdn.example/dl/Film.2160p.REMUX.mkv"), None);
        assert_eq!(
            status("https://cdn.example/videos/My.Download.Story.2024.mkv"),
            None
        );
    }
    #[test]
    fn decoded_origins_must_be_exactly_canonical_and_consent_checked() {
        let lease = lease();
        for origin in [
            "https://EXAMPLE.invalid",
            "https://example.invalid:443",
            "https://%65xample.invalid",
            "https://example.invalid/",
            "http://example.invalid",
            "https://@example.invalid",
            "https://example.invalid/path",
            "https://example.invalid?x",
            "http://127.0.0.1%2fexample.invalid",
            "https://example.invalid%00.evil",
        ] {
            assert!(
                lease
                    .target(&format!("/token/{}/a", hex(origin.as_bytes())))
                    .is_err(),
                "{origin}"
            );
        }
        let origin = hex(b"https://example.invalid");
        assert_eq!(
            lease
                .target(&format!("/token/{origin}/a%2Fb/c%252Fd?q=%2f"))
                .unwrap()
                .as_str(),
            "https://example.invalid/a%2Fb/c%252Fd?q=%2f"
        );
        for path in [
            format!("/token/{origin}/\\evil"),
            format!("/token/{origin}/a#b"),
            format!("/%74oken/{origin}/a"),
            "/token/ff00/a".to_string(),
            "/token/%36%31/a".to_string(),
            "/token/é/a".to_string(),
        ] {
            assert!(lease.target(&path).is_err(), "{path}");
        }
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
    fn loopback_preparation_does_not_grant_remote_http_children() {
        let mut lease = lease();
        lease.original = Url::parse("http://127.0.0.1:7777/movie").unwrap();
        assert!(lease
            .map_reference(&lease.original, "http://example.invalid/child")
            .is_err());
        assert!(lease
            .map_reference(&lease.original, "http://localhost:7777/child")
            .is_ok());
        assert!(lease
            .map_reference(&lease.original, "https://example.invalid/child")
            .is_ok());
    }
    #[test]
    fn manifest_template_validators_reject_ambiguous_forms() {
        let lease = lease();
        let base = &lease.original;
        for reference in [
            "$Number%$.m4s",
            "$Number%00d$.m4s",
            "$Number%021d$.m4s",
            "$RepresentationID%05d$",
            "$$",
            "$",
            "http://$Number$.example.invalid/a",
        ] {
            assert!(
                manifest::validate_template(reference, base).is_err(),
                "{reference}"
            );
        }
        for reference in [
            "$Number$.m4s",
            "$Number%05d$.m4s",
            "$Time$-$Bandwidth$.m4s",
            "$RepresentationID$/a",
        ] {
            assert!(
                manifest::validate_template(reference, base).is_ok(),
                "{reference}"
            );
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
    fn range_validation_rejects_mismatched_upstream_content_range() {
        let mut req_headers = HeaderMap::new();
        req_headers.insert("range", HeaderValue::from_static("bytes=100-199"));
        let req = parse_client_range(&req_headers).unwrap();

        let mut ok_resp = HeaderMap::new();
        ok_resp.insert(
            "content-range",
            HeaderValue::from_static("bytes 100-199/1000"),
        );
        ok_resp.insert("content-length", HeaderValue::from_static("100"));
        assert_eq!(single_range_length(&ok_resp, Some(req)), Some(100));

        let mut wrong_start = HeaderMap::new();
        wrong_start.insert("content-range", HeaderValue::from_static("bytes 0-99/1000"));
        wrong_start.insert("content-length", HeaderValue::from_static("100"));
        assert_eq!(single_range_length(&wrong_start, Some(req)), None);

        let mut wrong_end = HeaderMap::new();
        wrong_end.insert(
            "content-range",
            HeaderValue::from_static("bytes 100-250/1000"),
        );
        wrong_end.insert("content-length", HeaderValue::from_static("151"));
        assert_eq!(single_range_length(&wrong_end, Some(req)), None);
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

    #[test]
    fn constant_time_eq_compares_whole_values() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abcd"));
        assert!(constant_time_eq(b"", b""));
    }
}
