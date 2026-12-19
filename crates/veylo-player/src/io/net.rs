//! Network policy shared by the HTTP source ([`super::http`]), HLS and DASH.
//!
//! - [`CancelToken`]: set by the engine's stop; every network wait (retry
//!   backoffs, waits for a background stream, live playlist reloads) looks
//!   at it at least every [`POLL`], and [`interruptible`] runs a blocking
//!   fetch on a helper thread so a stalled socket read cannot hold the
//!   caller (the thread is left to finish its read on its own).
//! - Header scope: configured headers that may carry credentials (anything
//!   but a few public ones such as `User-Agent` and `Referer`) only go to
//!   the origin (scheme, host and port) of the URL they were configured
//!   for. Redirects are followed here, by hand, so the same rule holds on
//!   every hop and for URLs remembered after a redirect.
//! - Retries: [`RetryBudget`] gives a failing request exponential backoff
//!   (or the server's `Retry-After`) within a time budget instead of a
//!   fixed, short number of tries.
//!
//! Privacy: nothing here logs a URL or a header value.

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::blocking::{Client, Response};
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, LOCATION, RETRY_AFTER};
use reqwest::{Method, StatusCode};
use url::Url;

use crate::{PlayerError, Result};

/// Longest a cancellable wait goes without looking at its token.
pub(crate) const POLL: Duration = Duration::from_millis(50);
/// Redirects followed for one request.
pub(crate) const MAX_REDIRECTS: usize = 10;
/// Longest a failing request keeps being retried.
pub(crate) const RETRY_BUDGET: Duration = Duration::from_secs(25);
/// Longest pause between two attempts (without a `Retry-After`).
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(2);
/// Longest `Retry-After` honoured.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(10);

/// Stops the network work of one playback: waits return, retries give up,
/// and blocking fetches stop being waited for. Clones share the flag.
#[derive(Clone, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels everything that uses this token (and its clones). Final.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    /// The shared flag (the engine's stop flag is the same one).
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }

    /// Sleeps for `wait`, in steps of [`POLL`]; false when cancelled.
    pub fn sleep(&self, wait: Duration) -> bool {
        sleep_unless(wait, || self.is_cancelled())
    }
}

impl fmt::Debug for CancelToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CancelToken({})", self.is_cancelled())
    }
}

/// Whether an optional token is cancelled.
pub(crate) fn is_cancelled(cancel: Option<&CancelToken>) -> bool {
    cancel.is_some_and(CancelToken::is_cancelled)
}

/// Sleeps for `wait` in steps of [`POLL`]; false as soon as `stop` says so.
pub(crate) fn sleep_unless(wait: Duration, stop: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + wait;
    loop {
        if stop() {
            return false;
        }
        let now = Instant::now();
        if now >= deadline {
            return true;
        }
        std::thread::sleep((deadline - now).min(POLL));
    }
}

/// The error a cancelled network operation ends with.
pub(crate) fn cancelled(what: &str) -> PlayerError {
    PlayerError::Network(format!("{what}: cancelled"))
}

/// Runs `f` and returns its result; with a token, on a helper thread that
/// is waited for only until the token is cancelled (then the thread is left
/// to finish its blocking read alone and its result is dropped).
pub(crate) fn interruptible<T, F>(cancel: Option<&CancelToken>, what: &str, f: F) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    let Some(cancel) = cancel else {
        return f();
    };
    if cancel.is_cancelled() {
        return Err(cancelled(what));
    }
    // Kept here too, so the work still runs (inline) without a thread.
    let job = Arc::new(Mutex::new(Some(f)));
    let (tx, rx) = mpsc::sync_channel(1);
    let worker_job = Arc::clone(&job);
    let spawned = std::thread::Builder::new()
        .name("veylo-net-fetch".into())
        .spawn(move || {
            let f = worker_job.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(f) = f {
                let _ = tx.send(f());
            }
        });
    if spawned.is_err() {
        let f = job.lock().unwrap_or_else(|e| e.into_inner()).take();
        return match f {
            Some(f) => f(),
            None => Err(PlayerError::Network(format!("{what}: no fetch thread"))),
        };
    }
    loop {
        match rx.recv_timeout(POLL) {
            Ok(r) => return r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if cancel.is_cancelled() {
                    return Err(cancelled(what));
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(PlayerError::Network(format!("{what}: fetch thread failed")));
            }
        }
    }
}

/// Same scheme, host and port (the default port of the scheme when none
/// is written).
pub(crate) fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str().map(str::to_ascii_lowercase) == b.host_str().map(str::to_ascii_lowercase)
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Headers that never carry credentials and may go to any host.
const PUBLIC_HEADERS: &[&str] = &[
    "user-agent",
    "referer",
    "origin",
    "accept",
    "accept-language",
    "accept-encoding",
    "cache-control",
    "pragma",
    "dnt",
    "x-requested-with",
];

/// Whether a configured header may carry a credential: `Authorization`,
/// `Cookie`, `Proxy-Authorization`, API keys, tokens... (everything but the
/// public ones above and `Sec-*` fetch metadata).
pub(crate) fn is_sensitive_header(name: &HeaderName) -> bool {
    let n = name.as_str();
    !(PUBLIC_HEADERS.contains(&n) || n.starts_with("sec-"))
}

/// `headers` for a request to `target`: all of them on `origin`'s origin,
/// only the public ones anywhere else (another host or port, or `https`
/// downgraded to `http`).
pub(crate) fn headers_for(headers: &HeaderMap, origin: &Url, target: &Url) -> HeaderMap {
    if same_origin(origin, target) {
        return headers.clone();
    }
    let mut out = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        if !is_sensitive_header(name) {
            out.append(name.clone(), value.clone());
        }
    }
    out
}

/// Why [`send`] got no response.
pub(crate) enum SendError {
    /// Connecting, sending or the response head failed.
    Transport(reqwest::Error),
    /// A redirect that cannot be followed (too many, no usable `Location`,
    /// a scheme other than HTTP(S)).
    Redirect(String),
}

/// Sends `method` to `url` with `headers` scoped to `origin` (see
/// [`headers_for`]) plus `extra` (e.g. `Range`), following redirects by
/// hand (the shared clients follow none). Returns the final response and
/// its URL.
pub(crate) fn send(
    client: &Client,
    method: Method,
    url: Url,
    origin: &Url,
    headers: &HeaderMap,
    extra: &[(HeaderName, HeaderValue)],
) -> std::result::Result<(Response, Url), SendError> {
    let mut url = url;
    let mut method = method;
    for _ in 0..=MAX_REDIRECTS {
        let mut req = client
            .request(method.clone(), url.clone())
            .headers(headers_for(headers, origin, &url));
        for (name, value) in extra {
            req = req.header(name.clone(), value.clone());
        }
        let resp = req.send().map_err(SendError::Transport)?;
        let status = resp.status();
        let redirect = matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        );
        if !redirect {
            return Ok((resp, url));
        }
        let next = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|l| url.join(l.trim()).ok())
            .ok_or_else(|| {
                SendError::Redirect(format!("HTTP {status} without a usable Location"))
            })?;
        if next.scheme() != "http" && next.scheme() != "https" {
            return Err(SendError::Redirect(format!(
                "redirect to unsupported scheme {:?}",
                next.scheme()
            )));
        }
        if status == StatusCode::SEE_OTHER && method != Method::HEAD {
            method = Method::GET;
        }
        url = next;
    }
    Err(SendError::Redirect("too many redirects".into()))
}

/// The server's `Retry-After` in seconds (dates are ignored), capped.
pub(crate) fn retry_after(resp: &Response) -> Option<Duration> {
    let secs: u64 = resp
        .headers()
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(secs).min(MAX_RETRY_AFTER))
}

/// Exponential backoff: 100 ms, 200 ms, ... at most [`MAX_BACKOFF`].
pub(crate) fn backoff(tries: u32) -> Duration {
    Duration::from_millis(100 << tries.min(5)).min(MAX_BACKOFF)
}

/// Parses `Content-Range: bytes A-B/T` into (A, B, T); T is `None` for `*`.
pub(crate) fn parse_content_range(v: &str) -> Option<(u64, u64, Option<u64>)> {
    let rest = v.trim().strip_prefix("bytes")?.trim_start();
    let (range, total) = rest.split_once('/')?;
    let (a, b) = range.trim().split_once('-')?;
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse().ok()?),
    };
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?, total))
}

/// Retries of one request within a time budget.
#[derive(Debug)]
pub(crate) struct RetryBudget {
    started: Instant,
    budget: Duration,
    tries: u32,
}

impl RetryBudget {
    /// A budget that starts now (with the first attempt).
    pub(crate) fn new(budget: Duration) -> Self {
        Self {
            started: Instant::now(),
            budget,
            tries: 0,
        }
    }

    /// The pause before the next attempt (`hint`: the server's
    /// `Retry-After`), or `None` when it would end past the budget.
    pub(crate) fn next(&mut self, hint: Option<Duration>) -> Option<Duration> {
        let wait = hint.map_or_else(|| backoff(self.tries), |h| h.max(backoff(0)));
        if self.started.elapsed() + wait > self.budget {
            return None;
        }
        self.tries += 1;
        Some(wait)
    }

    /// Retries granted so far.
    pub(crate) fn tries(&self) -> u32 {
        self.tries
    }
}

/// `host[:port]` of a URL: the only part of it we ever log.
fn host_label(url: &Url) -> String {
    let host = url.host_str().unwrap_or("unknown-host");
    match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    }
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Configured headers as a map whose values are marked sensitive (kept out
/// of debug output), plus `Accept-Encoding: identity`.
pub(crate) fn build_headers(pairs: &[(String, String)]) -> Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        let name = HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|_| PlayerError::Network("invalid HTTP header name".into()))?;
        let mut value = HeaderValue::from_str(value.trim())
            .map_err(|_| PlayerError::Network(format!("invalid value for HTTP header {name}")))?;
        value.set_sensitive(true);
        map.append(name, value);
    }
    map.insert(
        reqwest::header::ACCEPT_ENCODING,
        HeaderValue::from_static("identity"),
    );
    Ok(map)
}

/// Outcome of one failed [`HttpGetter`] attempt.
enum GetFailure {
    /// Worth retrying; with the server's `Retry-After` when it sent one.
    Transient(String, Option<Duration>),
    Fatal(String),
}

/// Message a cancelled download fails with.
const CANCELLED: &str = "cancelled";

/// Describes a transport error without its URL.
fn describe(e: reqwest::Error) -> GetFailure {
    let transient = e.is_timeout() || e.is_connect() || e.is_request() || e.is_body();
    let e = e.without_url();
    let mut msg = e.to_string();
    let mut source = std::error::Error::source(&e);
    while let Some(s) = source {
        msg.push_str(": ");
        msg.push_str(&s.to_string());
        source = s.source();
    }
    if transient {
        GetFailure::Transient(msg, None)
    } else {
        GetFailure::Fatal(msg)
    }
}

/// Most bytes reserved up front on a server's say-so.
const PREALLOC_CAP: u64 = 64 << 20;

/// Reads at most `limit` bytes of a body (more is an error), in chunks so a
/// cancel stops it.
fn read_limited(
    resp: &mut Response,
    limit: u64,
    stop: &dyn Fn() -> bool,
) -> std::result::Result<Vec<u8>, GetFailure> {
    // The announced length sizes the buffer once instead of growing it by
    // doubling (and copying) through a multi-megabyte segment. It is only a
    // hint from the server, so the reservation is capped.
    let hint = resp
        .content_length()
        .map_or(0, |n| n.min(limit).min(PREALLOC_CAP));
    let mut body = Vec::with_capacity(usize::try_from(hint).unwrap_or(0));
    read_into(resp, limit.saturating_add(1), &mut body, stop)?;
    if body.len() as u64 > limit {
        return Err(GetFailure::Fatal(format!(
            "response larger than {limit} bytes"
        )));
    }
    Ok(body)
}

/// Appends up to `max` bytes of `resp` to `body`.
fn read_into(
    resp: &mut Response,
    max: u64,
    body: &mut Vec<u8>,
    stop: &dyn Fn() -> bool,
) -> std::result::Result<(), GetFailure> {
    let mut reader = std::io::Read::take(resp, max);
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        if stop() {
            return Err(GetFailure::Fatal(CANCELLED.into()));
        }
        match std::io::Read::read(&mut reader, &mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                return Err(GetFailure::Transient(
                    format!("reading body: {}", e.kind()),
                    None,
                ))
            }
        }
    }
}

/// Exactly the next `length` bytes of `resp` (and nothing after them); a
/// body that ends early is transient.
fn read_exact_len(
    resp: &mut Response,
    length: u64,
    stop: &dyn Fn() -> bool,
) -> std::result::Result<Vec<u8>, GetFailure> {
    let mut body = Vec::with_capacity(usize::try_from(length.min(PREALLOC_CAP)).unwrap_or(0));
    read_into(resp, length, &mut body, stop)?;
    if (body.len() as u64) < length {
        return Err(GetFailure::Transient(
            format!("body ended after {} of {length} bytes", body.len()),
            None,
        ));
    }
    Ok(body)
}

/// Reads and drops `n` bytes of a body (a server that ignored `Range`
/// sends the resource from byte 0); fails when the body ends first.
fn skip_body(
    resp: &mut Response,
    mut n: u64,
    stop: &dyn Fn() -> bool,
) -> std::result::Result<(), GetFailure> {
    let mut chunk = vec![0u8; 64 << 10];
    while n > 0 {
        if stop() {
            return Err(GetFailure::Fatal(CANCELLED.into()));
        }
        let want = usize::try_from(n.min(chunk.len() as u64)).unwrap_or(chunk.len());
        match std::io::Read::read(resp, &mut chunk[..want]) {
            Ok(0) => return Err(GetFailure::Fatal("byte range outside the resource".into())),
            Ok(got) => n -= got as u64,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                return Err(GetFailure::Transient(
                    format!("reading body: {}", e.kind()),
                    None,
                ))
            }
        }
    }
    Ok(())
}

/// Whole-resource (or byte-range) downloads for playlist and manifest
/// based sources (HLS, DASH): the shared pooled client, the configured
/// headers scoped to the presentation's origin, redirects followed by hand,
/// retries within [`RETRY_BUDGET`] (backoff, `Retry-After`, a fresh
/// connection pool after repeated failures) and cancellation.
#[derive(Clone)]
pub(crate) struct HttpGetter {
    pairs: Vec<(String, String)>,
    headers: Option<HeaderMap>,
    /// The presentation's own URL: credential headers go only to its
    /// origin (see [`headers_for`]).
    origin: Option<Url>,
    client: Option<Client>,
    client_gen: u64,
    loopback: bool,
    timeout: Duration,
    budget: Duration,
    cancel: Option<CancelToken>,
    /// Retries the last download needed (a slow-network hint).
    pub(crate) last_retries: u32,
}

impl HttpGetter {
    pub(crate) fn new(
        headers: &[(String, String)],
        timeout: Duration,
        cancel: Option<CancelToken>,
    ) -> Self {
        Self {
            pairs: headers.to_vec(),
            headers: None,
            origin: None,
            client: None,
            client_gen: 0,
            loopback: false,
            timeout,
            budget: RETRY_BUDGET,
            cancel,
            last_retries: 0,
        }
    }

    /// The presentation's origin, unless the first download already set it.
    pub(crate) fn set_origin(&mut self, url: &Url) {
        self.origin.get_or_insert_with(|| url.clone());
    }

    pub(crate) fn cancel_token(&self) -> Option<&CancelToken> {
        self.cancel.as_ref()
    }

    pub(crate) fn cancelled(&self) -> bool {
        is_cancelled(self.cancel.as_ref())
    }

    /// Whether a download should stop: its own `job` flag, or the whole
    /// presentation's token.
    fn stopped(&self, job: Option<&AtomicBool>) -> bool {
        job.is_some_and(|c| c.load(Ordering::Acquire)) || self.cancelled()
    }

    /// Sleeps for `wait`; false when `job` or the presentation was
    /// cancelled meanwhile.
    pub(crate) fn sleep(&self, wait: Duration, job: Option<&AtomicBool>) -> bool {
        sleep_unless(wait, || self.stopped(job))
    }

    /// The process-wide client for `url`'s kind (the first URL also sets
    /// the origin).
    fn client(&mut self, url: &Url) -> Result<Client> {
        if let Some(c) = &self.client {
            return Ok(c.clone());
        }
        let headers = build_headers(&self.pairs)?;
        let loopback = is_loopback(url);
        let (client, generation) =
            super::http::shared_client(loopback, self.timeout).map_err(|e| {
                let (GetFailure::Transient(m, _) | GetFailure::Fatal(m)) = describe(e);
                PlayerError::Network(format!("HTTP client setup: {m}"))
            })?;
        self.headers = Some(headers);
        self.set_origin(url);
        self.loopback = loopback;
        self.client_gen = generation;
        self.client = Some(client.clone());
        Ok(client)
    }

    /// Drops the shared connection pool and takes the fresh client.
    fn reset_client(&mut self) {
        super::http::reset_shared_client(self.loopback, self.timeout, self.client_gen);
        if let Ok((client, generation)) = super::http::shared_client(self.loopback, self.timeout) {
            self.client = Some(client);
            self.client_gen = generation;
        }
    }

    /// [`Self::get`] on a helper thread when there is a cancel token, so a
    /// cancel does not wait for a stalled read.
    pub(crate) fn get_interruptible(
        &mut self,
        url: &Url,
        range: Option<(u64, u64)>,
        limit: u64,
        what: &str,
    ) -> Result<(Vec<u8>, Url)> {
        if self.cancel.is_none() {
            return self.get(url, range, limit, what, None);
        }
        self.client(url)?;
        let mut worker = self.clone();
        let (url, what_owned) = (url.clone(), what.to_string());
        let token = self.cancel.clone();
        let (bytes, final_url, retries) = interruptible(token.as_ref(), what, move || {
            let r = worker.get(&url, range, limit, &what_owned, None);
            r.map(|(b, u)| (b, u, worker.last_retries))
        })?;
        self.last_retries = retries;
        Ok((bytes, final_url))
    }

    /// Downloads `url` (`range`: `(offset, length)` bytes of it), at most
    /// `limit` bytes, retrying transient failures within the budget.
    /// Returns the bytes and the final URL after redirects. `what` names
    /// the download in errors (with the host, never the URL).
    pub(crate) fn get(
        &mut self,
        url: &Url,
        range: Option<(u64, u64)>,
        limit: u64,
        what: &str,
        job: Option<&AtomicBool>,
    ) -> Result<(Vec<u8>, Url)> {
        self.last_retries = 0;
        let label = host_label(url);
        let mut budget = RetryBudget::new(self.budget);
        loop {
            if self.stopped(job) {
                return Err(cancelled(what));
            }
            let client = self.client(url)?;
            let headers = self.headers.clone().unwrap_or_default();
            let origin = self.origin.clone().unwrap_or_else(|| url.clone());
            let stop = || self.stopped(job);
            let failure = match Self::try_get(&client, &headers, &origin, url, range, limit, &stop)
            {
                Ok(r) => return Ok(r),
                Err(f) => f,
            };
            match failure {
                GetFailure::Transient(msg, hint) if !stop() => match budget.next(hint) {
                    Some(wait) => {
                        log::warn!(
                            "net: {what} from {label} failed ({msg}); retry {} in {wait:?}",
                            budget.tries()
                        );
                        if budget.tries() >= 2 {
                            self.reset_client();
                        }
                        self.last_retries = budget.tries();
                        if !self.sleep(wait, job) {
                            return Err(cancelled(what));
                        }
                    }
                    None => {
                        return Err(PlayerError::Network(format!("{what} from {label}: {msg}")));
                    }
                },
                _ if stop() => return Err(cancelled(what)),
                GetFailure::Transient(msg, _) | GetFailure::Fatal(msg) => {
                    return Err(PlayerError::Network(format!("{what} from {label}: {msg}")));
                }
            }
        }
    }

    fn try_get(
        client: &Client,
        headers: &HeaderMap,
        origin: &Url,
        url: &Url,
        range: Option<(u64, u64)>,
        limit: u64,
        stop: &dyn Fn() -> bool,
    ) -> std::result::Result<(Vec<u8>, Url), GetFailure> {
        let mut extra = Vec::new();
        let mut wanted = None;
        if let Some((offset, length)) = range {
            if length == 0 {
                return Ok((Vec::new(), url.clone()));
            }
            if length > limit {
                return Err(GetFailure::Fatal(format!(
                    "byte range larger than {limit} bytes"
                )));
            }
            let last = offset
                .checked_add(length - 1)
                .ok_or_else(|| GetFailure::Fatal("byte range out of bounds".into()))?;
            let value = HeaderValue::from_str(&format!("bytes={offset}-{last}"))
                .map_err(|_| GetFailure::Fatal("invalid byte range".into()))?;
            extra.push((reqwest::header::RANGE, value));
            wanted = Some((offset, length, last));
        }
        let (mut resp, final_url) = send(client, Method::GET, url.clone(), origin, headers, &extra)
            .map_err(|e| match e {
                SendError::Transport(e) => describe(e),
                SendError::Redirect(m) => GetFailure::Fatal(m),
            })?;
        let status = resp.status();
        if status.is_server_error()
            || status == StatusCode::TOO_MANY_REQUESTS
            || status == StatusCode::REQUEST_TIMEOUT
        {
            return Err(GetFailure::Transient(
                format!("HTTP {status}"),
                retry_after(&resp),
            ));
        }
        if !status.is_success() {
            return Err(GetFailure::Fatal(format!("HTTP {status}")));
        }
        let body = match wanted {
            Some((offset, length, _)) if status == StatusCode::OK => {
                // Range ignored: skip to the sub-range in the stream and keep
                // only it, instead of buffering everything before it.
                skip_body(&mut resp, offset, stop)?;
                read_exact_len(&mut resp, length, stop)?
            }
            Some((offset, length, last)) => {
                // The 206 must carry the range asked for.
                let got = resp
                    .headers()
                    .get(reqwest::header::CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range);
                match got {
                    Some((a, b, _)) if a == offset && b >= last => {}
                    Some((a, b, _)) if a == offset && b >= a => {
                        return Err(GetFailure::Transient(
                            format!(
                                "server sent a short range ({} of {length} bytes)",
                                b - a + 1
                            ),
                            None,
                        ));
                    }
                    Some(_) => {
                        return Err(GetFailure::Fatal("server sent another byte range".into()))
                    }
                    None => {
                        return Err(GetFailure::Fatal(
                            "206 without a valid Content-Range".into(),
                        ))
                    }
                }
                read_exact_len(&mut resp, length, stop)?
            }
            None => read_limited(&mut resp, limit, stop)?,
        };
        Ok((body, final_url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> Url {
        Url::parse(s).unwrap()
    }

    #[test]
    fn origins_compare_scheme_host_and_port() {
        assert!(same_origin(
            &url("https://a.example/x"),
            &url("https://A.example:443/y")
        ));
        assert!(!same_origin(
            &url("https://a.example/x"),
            &url("http://a.example/x")
        ));
        assert!(!same_origin(
            &url("https://a.example/x"),
            &url("https://b.example/x")
        ));
        assert!(!same_origin(
            &url("http://a.example/x"),
            &url("http://a.example:8080/x")
        ));
    }

    #[test]
    fn credentials_stay_on_their_origin() {
        let mut h = HeaderMap::new();
        h.insert("authorization", HeaderValue::from_static("Bearer t"));
        h.insert("cookie", HeaderValue::from_static("s=1"));
        h.insert("x-api-key", HeaderValue::from_static("k"));
        h.insert("referer", HeaderValue::from_static("https://app.example/"));
        h.insert("user-agent", HeaderValue::from_static("ua"));
        let origin = url("https://a.example/v.m3u8");
        assert_eq!(
            headers_for(&h, &origin, &url("https://a.example/s.ts")).len(),
            5
        );
        for target in ["https://cdn.example/s.ts", "http://a.example/s.ts"] {
            let out = headers_for(&h, &origin, &url(target));
            let names: Vec<&str> = out.keys().map(HeaderName::as_str).collect();
            assert_eq!(names.len(), 2, "{names:?}");
            assert!(names.contains(&"referer") && names.contains(&"user-agent"));
        }
    }

    #[test]
    fn budget_backs_off_and_runs_out() {
        let mut b = RetryBudget::new(Duration::from_millis(350));
        assert_eq!(b.next(None), Some(Duration::from_millis(100)));
        assert_eq!(b.next(None), Some(Duration::from_millis(200)));
        assert_eq!(b.next(None), None, "400 ms would pass the budget");
        assert_eq!(b.tries(), 2);
        let mut b = RetryBudget::new(Duration::from_secs(30));
        assert_eq!(
            b.next(Some(Duration::from_secs(3))),
            Some(Duration::from_secs(3))
        );
    }

    #[test]
    fn cancel_stops_sleeps_and_interruptible_waits() {
        let t = CancelToken::new();
        let c = t.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c.cancel();
        });
        let started = Instant::now();
        assert!(!t.sleep(Duration::from_secs(10)));
        assert!(started.elapsed() < Duration::from_secs(2));
        let t = CancelToken::new();
        assert_eq!(interruptible(Some(&t), "x", || Ok(7)).unwrap(), 7);
        let c = t.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            c.cancel();
        });
        let started = Instant::now();
        let r: Result<()> = interruptible(Some(&t), "x", || {
            std::thread::sleep(Duration::from_secs(5));
            Ok(())
        });
        assert!(r.unwrap_err().to_string().contains("cancelled"));
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(
            parse_content_range("bytes 0-99/1000"),
            Some((0, 99, Some(1000)))
        );
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, 9, None)));
        assert_eq!(parse_content_range("items 0-1/2"), None);
    }
}
