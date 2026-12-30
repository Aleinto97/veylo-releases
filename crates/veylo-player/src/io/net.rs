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
//! - Cookies ([`Cookies`]) that a film's servers set go with its later
//!   requests, by the usual rules, from one redirect to the next too.
//! - Retries: [`RetryBudget`] gives a failing request exponential backoff
//!   (or the server's `Retry-After`) within a time budget instead of a
//!   fixed, short number of tries. A connection that falls silent is given
//!   up long before its request runs out ([`Patience`]).
//!
//! Privacy: nothing here logs a URL or a header value.

use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant};
use veylo_base::log;

use reqwest::blocking::{Client, Response};
use reqwest::header::{
    HeaderMap, HeaderName, HeaderValue, CONNECTION, CONTENT_LENGTH, LOCATION, RANGE, RETRY_AFTER,
    TRANSFER_ENCODING,
};
use reqwest::{Method, StatusCode};
use url::Url;

use super::cookies::Cookies;
use crate::{PlayerError, Result};

/// Longest a cancellable wait goes without looking at its token.
pub(crate) const POLL: Duration = Duration::from_millis(50);
/// Redirects followed for one request.
pub(crate) const MAX_REDIRECTS: usize = 10;
/// Longest a failing request keeps being retried, from its first failure on.
pub(crate) const RETRY_BUDGET: Duration = Duration::from_secs(25);
/// How long a body under way may bring nothing before another connection
/// takes its place: a line that comes back with another address leaves the
/// old ones open and dead. Twice as long at each try, to [`MAX_SILENCE`].
const SILENT_AFTER: Duration = Duration::from_secs(5);
const MAX_SILENCE: Duration = Duration::from_secs(20);
/// Longest pause between two attempts (without a `Retry-After`).
pub(crate) const MAX_BACKOFF: Duration = Duration::from_secs(2);
/// Longest `Retry-After` waited for: one that asks for more does not answer
/// now. While a film is being opened another source is there sooner.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(10);
const MAX_RETRY_AFTER_OPENING: Duration = Duration::from_secs(3);

/// Longest a read waits for data once the host's next command waits for the
/// reader (see [`CancelToken::interrupt`]), and how long one takes before
/// playback counts as buffering.
pub(crate) const READ_STALL: Duration = Duration::from_millis(500);

/// Stops the network work of one playback: waits return, retries give up,
/// and blocking fetches stop being waited for. Clones share the flag.
///
/// It also carries what the engine and its source need to know of each
/// other while a read blocks the engine thread: since when, whether a
/// command waits for that thread, and (until playback starts) how long a
/// server may stay silent.
#[derive(Clone, Default)]
pub struct CancelToken {
    cancelled: Arc<AtomicBool>,
    reads: Arc<Reads>,
}

/// The engine thread's blocking reads (see [`CancelToken`]).
#[derive(Default)]
struct Reads {
    /// When the read under way began, and the thread that makes it.
    since: Mutex<Option<(Instant, ThreadId)>>,
    /// A command waits for the engine thread.
    wanted: AtomicBool,
    /// The read under way was given up for that command.
    given_up: AtomicBool,
    /// Longest wait for a server's first answer, in ms (0: no limit).
    answer_limit_ms: AtomicU64,
    /// The engine wants the source back from the thread that reads ahead.
    wanted_back: AtomicBool,
}

thread_local! {
    /// This thread reads a source ahead of the engine (`Some`), and whether
    /// the read under way was given up.
    static AHEAD: Cell<Option<bool>> = const { Cell::new(None) };
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Cancels everything that uses this token (and its clones). Final.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// The shared flag (the engine's stop flag is the same one).
    pub(crate) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancelled)
    }

    /// The engine thread starts a blocking read. `idle`: no command waits
    /// for it, so an [`Self::interrupt`] for one it already ran is dropped.
    pub(crate) fn begin_read(&self, idle: bool) {
        if idle {
            self.reads.wanted.store(false, Ordering::Release);
        }
        self.reads.given_up.store(false, Ordering::Release);
        *self.since() = Some((Instant::now(), std::thread::current().id()));
    }

    /// The read is over; true when it was given up for a command: the
    /// source must then be positioned (seek) again before the next read.
    pub(crate) fn end_read(&self) -> bool {
        *self.since() = None;
        self.reads.given_up.swap(false, Ordering::AcqRel)
    }

    /// Whether the engine thread has sat in one read for [`READ_STALL`].
    pub(crate) fn read_stalled(&self) -> bool {
        self.since().is_some_and(|(t, _)| t.elapsed() >= READ_STALL)
    }

    /// The read under way is made on this thread. (Another may use the same token meanwhile: a
    /// source being opened again.)
    fn reading_here(&self) -> bool {
        let here = std::thread::current().id();
        self.since().is_some_and(|(_, reader)| reader == here)
    }

    fn since(&self) -> std::sync::MutexGuard<'_, Option<(Instant, ThreadId)>> {
        self.reads.since.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// This thread starts a read ahead of the engine, which goes on
    /// meanwhile: no command waits for it, and it is not playback that waits.
    pub(crate) fn begin_ahead() {
        AHEAD.set(Some(false));
    }

    /// That read is over; true when it was given up ([`Self::take_back`]).
    pub(crate) fn end_ahead() -> bool {
        AHEAD.take() == Some(true)
    }

    /// The engine wants the source (`true`), or has it: a read ahead that
    /// waits for data gives way at once, whoever wants it back seeks next.
    pub(crate) fn take_back(&self, wanted: bool) {
        self.reads.wanted_back.store(wanted, Ordering::Release);
    }

    /// A command waits for the engine thread: a read stuck waiting for data
    /// gives up. Call it after the command was queued.
    pub(crate) fn interrupt(&self) {
        self.reads.wanted.store(true, Ordering::Release);
    }

    /// Whether a wait for data that began at `since` gives up now for a
    /// waiting command. Only while the engine reads (not while it opens a
    /// source), and never for a wait short of [`READ_STALL`]; what follows
    /// in a read that was given up gives way at once.
    pub(crate) fn gives_way(&self, since: Instant) -> bool {
        if AHEAD.get().is_some() {
            return self.taken_back();
        }
        if !self.reading_here() {
            return false;
        }
        let yes = self.reads.given_up.load(Ordering::Acquire)
            || self.reads.wanted.load(Ordering::Acquire) && since.elapsed() >= READ_STALL;
        if yes {
            self.reads.given_up.store(true, Ordering::Release);
        }
        yes
    }

    /// Whether the read this thread makes was given up: what failed in it
    /// says nothing about the source.
    pub(crate) fn given_up(&self) -> bool {
        AHEAD.get() == Some(true)
            || self.reading_here() && self.reads.given_up.load(Ordering::Acquire)
    }

    /// Whether this thread reads ahead and the engine wants the source: its
    /// waits end, and what they waited for is asked for again after a seek.
    pub(crate) fn taken_back(&self) -> bool {
        let yes = AHEAD.get().is_some() && self.reads.wanted_back.load(Ordering::Acquire);
        if yes {
            AHEAD.set(Some(true));
        }
        yes
    }

    /// Limits how long a server may leave a request unanswered (`None`: only
    /// the usual timeouts do).
    pub(crate) fn limit_answers(&self, limit: Option<Duration>) {
        let ms = limit.map_or(0, |l| u64::try_from(l.as_millis()).unwrap_or(u64::MAX));
        self.reads.answer_limit_ms.store(ms, Ordering::Release);
    }

    /// Longest `Retry-After` worth waiting for now.
    fn longest_pause(&self) -> Duration {
        match self.answer_limit() {
            Some(_) => MAX_RETRY_AFTER_OPENING,
            None => MAX_RETRY_AFTER,
        }
    }

    fn answer_limit(&self) -> Option<Duration> {
        match self.reads.answer_limit_ms.load(Ordering::Acquire) {
            0 => None,
            ms => Some(Duration::from_millis(ms)),
        }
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

/// When the request in flight went out, while its server says nothing.
#[derive(Clone, Default)]
pub(crate) struct Unanswered(Arc<Mutex<Option<Instant>>>);

impl Unanswered {
    fn set(&self, at: Option<Instant>) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = at;
    }

    /// The error to give up with once the request has gone unanswered for
    /// longer than `cancel` allows.
    pub(crate) fn too_long(&self, cancel: Option<&CancelToken>, what: &str) -> Option<PlayerError> {
        let limit = cancel?.answer_limit()?;
        let since = (*self.0.lock().unwrap_or_else(|e| e.into_inner()))?;
        (since.elapsed() >= limit)
            .then(|| PlayerError::Network(format!("{what}: timed out, no answer in {limit:?}")))
    }
}

/// Whether a server that asks for a pause of `asked` is worth it.
pub(crate) fn worth_waiting(asked: Option<Duration>, cancel: Option<&CancelToken>) -> bool {
    let most = cancel.map_or(MAX_RETRY_AFTER, CancelToken::longest_pause);
    asked.is_none_or(|a| a <= most)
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
    match cancel {
        None => f(),
        cancel => interruptible_until(cancel, what, || None, f),
    }
}

/// [`interruptible`], also given up on once `give_up` returns an error.
pub(crate) fn interruptible_until<T, F>(
    cancel: Option<&CancelToken>,
    what: &str,
    give_up: impl Fn() -> Option<PlayerError>,
    f: F,
) -> Result<T>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    let began = Instant::now();
    let over = || cancel.is_some_and(|c| c.is_cancelled() || c.gives_way(began));
    if over() {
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
                if over() {
                    return Err(cancelled(what));
                }
                if let Some(e) = give_up() {
                    return Err(e);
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
/// hand (the shared clients follow none). `unanswered` knows since when each
/// hop waits for its answer. Returns the final response and its URL.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send(
    client: &Client,
    method: Method,
    url: Url,
    origin: &Url,
    headers: &HeaderMap,
    extra: &[(HeaderName, HeaderValue)],
    cookies: &Cookies,
    unanswered: &Unanswered,
) -> std::result::Result<(Response, Url), SendError> {
    let mut url = url;
    let mut method = method;
    for _ in 0..=MAX_REDIRECTS {
        let mut own = headers_for(headers, origin, &url);
        cookies.add_to(&mut own, &url);
        let mut req = client.request(method.clone(), url.clone()).headers(own);
        for (name, value) in extra {
            req = req.header(name.clone(), value.clone());
        }
        unanswered.set(Some(Instant::now()));
        let resp = req.send();
        unanswered.set(None);
        let resp = resp.map_err(SendError::Transport)?;
        cookies.note(&url, resp.headers());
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
        // (Some write it in plain UTF-8, which is no `str` to the header.)
        let next = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
            .and_then(|l| url.join(l.trim()).ok())
            .ok_or_else(|| {
                SendError::Redirect(format!("HTTP {status} without a usable Location"))
            })?;
        if !veylo_http::may_lead(&url, &next) {
            return Err(SendError::Redirect(match next.scheme() {
                "http" | "https" => "redirect from the internet into the home network".into(),
                other => format!("redirect to unsupported scheme {other:?}"),
            }));
        }
        if status == StatusCode::SEE_OTHER && method != Method::HEAD {
            method = Method::GET;
        }
        url = next;
    }
    Err(SendError::Redirect("too many redirects".into()))
}

/// The server's `Retry-After` in seconds (dates are ignored).
pub(crate) fn retry_after(resp: &Response) -> Option<Duration> {
    let secs: u64 = resp
        .headers()
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(secs))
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
    /// When it failed first.
    failing: Option<Instant>,
    budget: Duration,
    tries: u32,
}

impl RetryBudget {
    /// A budget that starts with the first failure: an attempt may wait
    /// longer for its answer than all of it.
    pub(crate) fn new(budget: Duration) -> Self {
        Self {
            failing: None,
            budget,
            tries: 0,
        }
    }

    /// The pause before the next attempt (`hint`: the server's
    /// `Retry-After`), or `None` when it would end past the budget.
    pub(crate) fn next(&mut self, hint: Option<Duration>) -> Option<Duration> {
        let wait = hint.map_or_else(|| backoff(self.tries), |h| h.max(backoff(0)));
        let failing = *self.failing.get_or_insert_with(Instant::now);
        if failing.elapsed() + wait > self.budget {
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

/// Configured headers as a map whose values are marked sensitive (kept out
/// of debug output), plus `Accept-Encoding: identity`. An add-on that copies a
/// browser's whole request configures some that every request sets itself (two
/// `Range` headers get no range): those are left out.
pub(crate) fn build_headers(pairs: &[(String, String)]) -> Result<HeaderMap> {
    const OF_THE_REQUEST: [HeaderName; 4] = [RANGE, CONTENT_LENGTH, CONNECTION, TRANSFER_ENCODING];
    let mut map = HeaderMap::new();
    for (name, value) in pairs {
        let name = HeaderName::from_bytes(name.trim().as_bytes())
            .map_err(|_| PlayerError::Network("invalid HTTP header name".into()))?;
        if OF_THE_REQUEST.contains(&name) {
            continue;
        }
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

/// A download under way, as other threads see it.
#[derive(Debug, Default)]
pub(crate) struct Download {
    stop: AtomicBool,
    /// Ends with this one.
    with: Option<Arc<Download>>,
    /// Bytes of the body here, and those announced (0: none were).
    got: AtomicU64,
    total: AtomicU64,
}

impl Download {
    /// One that is made for `other`: it ends when that is stopped.
    pub(crate) fn beside(other: &Arc<Download>) -> Self {
        Self {
            with: Some(Arc::clone(other)),
            ..Self::default()
        }
    }

    /// Ends it: nobody wants it any more.
    pub(crate) fn stop(&self) {
        self.stop.store(true, Ordering::Release);
    }

    pub(crate) fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.with.as_ref().is_some_and(|w| w.is_stopped())
    }

    /// Bytes here, and in all when the server said so.
    pub(crate) fn progress(&self) -> (u64, Option<u64>) {
        let total = self.total.load(Ordering::Relaxed);
        (
            self.got.load(Ordering::Relaxed),
            (total > 0).then_some(total),
        )
    }

    fn begin(&self, total: Option<u64>) {
        self.got.store(0, Ordering::Relaxed);
        self.total.store(total.unwrap_or(0), Ordering::Relaxed);
    }
}

/// What one attempt of a download waits for, and since when.
struct Patience {
    /// The answer has begun.
    answered: AtomicBool,
    /// When something came last.
    heard: Mutex<Instant>,
}

impl Patience {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            answered: AtomicBool::new(false),
            heard: Mutex::new(Instant::now()),
        })
    }

    fn heard(&self) {
        *self.heard.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
    }

    /// Whether nothing came for longer than `answer` (before it answers) or
    /// `body` (from then on).
    fn is_over(&self, answer: Duration, body: Duration) -> bool {
        let limit = match self.answered.load(Ordering::Acquire) {
            false => answer,
            true => body,
        };
        self.heard
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .elapsed()
            >= limit
    }
}

/// What a body is read by: who may stop it, and who watches.
#[derive(Clone)]
struct Watch {
    job: Arc<Download>,
    cancel: Option<CancelToken>,
    patience: Arc<Patience>,
    /// The attempt was given up: another one is made in its place.
    given_up: Arc<AtomicBool>,
}

impl Watch {
    fn stopped(&self) -> bool {
        let given_up = self.given_up.load(Ordering::Acquire);
        given_up || self.job.is_stopped() || is_cancelled(self.cancel.as_ref())
    }

    fn came(&self, bytes: usize) {
        // (One that was given up may still bring something.)
        if !self.given_up.load(Ordering::Acquire) {
            self.job.got.fetch_add(bytes as u64, Ordering::Relaxed);
            self.patience.heard();
        }
    }
}

/// Outcome of one failed [`HttpGetter`] attempt.
enum GetFailure {
    /// Worth retrying; with the server's `Retry-After` when it sent one.
    Transient(String, Option<Duration>),
    /// Nothing came for so long: the connection is taken for dead.
    Silent(Duration),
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
    watch: &Watch,
) -> std::result::Result<Vec<u8>, GetFailure> {
    // The announced length sizes the buffer once instead of growing it by
    // doubling (and copying) through a multi-megabyte segment. It is only a
    // hint from the server, so the reservation is capped.
    let hint = resp
        .content_length()
        .map_or(0, |n| n.min(limit).min(PREALLOC_CAP));
    let mut body = Vec::with_capacity(usize::try_from(hint).unwrap_or(0));
    watch.job.begin(resp.content_length());
    read_into(resp, limit.saturating_add(1), &mut body, watch)?;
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
    watch: &Watch,
) -> std::result::Result<(), GetFailure> {
    let mut reader = std::io::Read::take(resp, max);
    let mut chunk = vec![0u8; 64 << 10];
    loop {
        if watch.stopped() {
            return Err(GetFailure::Fatal(CANCELLED.into()));
        }
        match std::io::Read::read(&mut reader, &mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => {
                body.extend_from_slice(&chunk[..n]);
                watch.came(n);
            }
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
    watch: &Watch,
) -> std::result::Result<Vec<u8>, GetFailure> {
    let mut body = Vec::with_capacity(usize::try_from(length.min(PREALLOC_CAP)).unwrap_or(0));
    watch.job.begin(Some(length));
    read_into(resp, length, &mut body, watch)?;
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
    watch: &Watch,
) -> std::result::Result<(), GetFailure> {
    let mut chunk = vec![0u8; 64 << 10];
    while n > 0 {
        if watch.stopped() {
            return Err(GetFailure::Fatal(CANCELLED.into()));
        }
        let want = usize::try_from(n.min(chunk.len() as u64)).unwrap_or(chunk.len());
        match std::io::Read::read(resp, &mut chunk[..want]) {
            Ok(0) => return Err(GetFailure::Fatal("byte range outside the resource".into())),
            Ok(got) => {
                n -= got as u64;
                watch.patience.heard();
            }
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
/// headers scoped to the presentation's origin, its cookies, redirects
/// followed by hand, retries within [`RETRY_BUDGET`] (backoff,
/// `Retry-After`, a fresh connection pool after a silence or repeated
/// failures) and cancellation.
#[derive(Clone)]
pub(crate) struct HttpGetter {
    pairs: Vec<(String, String)>,
    headers: Option<HeaderMap>,
    cookies: Cookies,
    /// The presentation's own URL: credential headers go only to its
    /// origin (see [`headers_for`]).
    origin: Option<Url>,
    client: Option<Client>,
    client_gen: u64,
    loopback: bool,
    timeout: Duration,
    budget: Duration,
    silent_after: Duration,
    /// The slowest answer so far: another one that takes much longer is
    /// not on its way any more.
    slowest: Option<Duration>,
    cancel: Option<CancelToken>,
    unanswered: Unanswered,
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
            cookies: Cookies::default(),
            origin: None,
            client: None,
            client_gen: 0,
            loopback: false,
            timeout,
            budget: RETRY_BUDGET,
            silent_after: SILENT_AFTER,
            slowest: None,
            cancel,
            unanswered: Unanswered::default(),
            last_retries: 0,
        }
    }

    /// Whether what fails is asked for again, or there is another place to ask.
    pub(crate) fn be_patient(&mut self, patient: bool) {
        self.budget = if patient {
            RETRY_BUDGET
        } else {
            Duration::ZERO
        };
    }

    /// The presentation's origin, unless the first download already set it.
    pub(crate) fn set_origin(&mut self, url: &Url) {
        self.origin.get_or_insert_with(|| url.clone());
    }

    /// The cookies its playlist came with, when that was read elsewhere.
    pub(crate) fn set_cookies(&mut self, cookies: Cookies) {
        self.cookies = cookies;
    }

    pub(crate) fn cancel_token(&self) -> Option<&CancelToken> {
        self.cancel.as_ref()
    }

    pub(crate) fn cancelled(&self) -> bool {
        is_cancelled(self.cancel.as_ref())
    }

    /// Whether the read this thread makes was given up (see
    /// [`CancelToken::given_up`]).
    pub(crate) fn given_up(&self) -> bool {
        self.cancel.as_ref().is_some_and(CancelToken::given_up)
    }

    /// Sleeps for `wait`; false when `job` or the presentation was
    /// cancelled meanwhile, or the engine wants this thread.
    pub(crate) fn sleep(&self, wait: Duration, job: Option<&Download>) -> bool {
        let began = Instant::now();
        let wanted = || self.cancel.as_ref().is_some_and(|c| c.gives_way(began));
        let stopped = || job.is_some_and(Download::is_stopped) || self.cancelled();
        sleep_unless(wait, || stopped() || wanted())
    }

    /// The process-wide client for `url`'s kind (the first URL also sets
    /// the origin).
    fn client(&mut self, url: &Url) -> Result<Client> {
        if let Some(c) = &self.client {
            return Ok(c.clone());
        }
        let headers = build_headers(&self.pairs)?;
        let loopback = veylo_http::is_here(url);
        let (client, generation) = super::http::shared_client(loopback, self.timeout)
            .map_err(|e| PlayerError::Network(format!("HTTP client setup: {}", e.without_url())))?;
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

    /// Longest waits of attempt `tries` for an answer, and for more of a body.
    fn patience(&self, tries: u32) -> (Duration, Duration) {
        let body = self.silent_after * (1 << tries.min(4));
        // (The first one says nothing yet of what this server takes.)
        let answer = self.slowest.map_or(self.timeout, |s| (s * 4).max(body));
        (
            answer.min(self.timeout),
            body.min(MAX_SILENCE.max(self.silent_after)),
        )
    }

    /// Downloads `url` (`range`: `(offset, length)` bytes of it), at most
    /// `limit` bytes, retrying transient failures within the budget.
    /// Returns the bytes and the final URL after redirects. `what` names
    /// the download in errors (with the host, never the URL). The work is
    /// done on a thread of its own, so that a cancel (or `job`) does not
    /// wait for a stalled read.
    pub(crate) fn get(
        &mut self,
        url: &Url,
        range: Option<(u64, u64)>,
        limit: u64,
        what: &str,
        job: Option<&Arc<Download>>,
    ) -> Result<(Vec<u8>, Url)> {
        self.last_retries = 0;
        let label = host_label(url);
        let job = job.cloned().unwrap_or_default();
        let mut budget = RetryBudget::new(self.budget);
        loop {
            if job.is_stopped() || self.cancelled() {
                return Err(cancelled(what));
            }
            let client = self.client(url)?;
            let failure =
                match self.attempt(client, url, range, limit, what, &job, budget.tries())? {
                    Ok(r) => return Ok(r),
                    Err(f) => f,
                };
            if job.is_stopped() || self.cancelled() {
                return Err(cancelled(what));
            }
            let (msg, silent, hint) = match failure {
                GetFailure::Fatal(msg) => {
                    return Err(PlayerError::Network(format!("{what} from {label}: {msg}")));
                }
                GetFailure::Transient(msg, hint) => (msg, false, hint),
                GetFailure::Silent(after) => (format!("nothing came for {after:?}"), true, None),
            };
            let wait = worth_waiting(hint, self.cancel.as_ref())
                .then(|| budget.next(hint))
                .flatten();
            let Some(wait) = wait else {
                return Err(PlayerError::Network(format!("{what} from {label}: {msg}")));
            };
            log::warn!(
                "net: {what} from {label} failed ({msg}); retry {} in {wait:?}",
                budget.tries()
            );
            if silent || budget.tries() >= 2 {
                self.reset_client();
            }
            self.last_retries = budget.tries();
            if !self.sleep(wait, Some(&job)) {
                return Err(cancelled(what));
            }
        }
    }

    /// One attempt of [`Self::get`], given up once it falls silent.
    #[allow(clippy::too_many_arguments, clippy::type_complexity)]
    fn attempt(
        &mut self,
        client: Client,
        url: &Url,
        range: Option<(u64, u64)>,
        limit: u64,
        what: &str,
        job: &Arc<Download>,
        tries: u32,
    ) -> Result<std::result::Result<(Vec<u8>, Url), GetFailure>> {
        let watch = Watch {
            job: Arc::clone(job),
            cancel: self.cancel.clone(),
            patience: Patience::new(),
            given_up: Arc::default(),
        };
        self.unanswered = Unanswered::default();
        let worker = (self.clone(), watch.clone(), url.clone());
        let fetch = move || {
            let (this, watch, url) = worker;
            let began = Instant::now();
            let got = this.try_get(&client, &url, range, limit, &watch, began);
            Ok(got)
        };
        let (answer, body) = self.patience(tries);
        let silent = std::cell::Cell::new(None);
        let give_up = || {
            if watch.patience.is_over(answer, body) {
                let answered = watch.patience.answered.load(Ordering::Acquire);
                silent.set(Some(if answered { body } else { answer }));
                return Some(cancelled(what));
            }
            if job.is_stopped() {
                return Some(cancelled(what));
            }
            self.unanswered.too_long(self.cancel.as_ref(), what)
        };
        let got = interruptible_until(self.cancel.as_ref(), what, give_up, fetch);
        // Given up on, it does not go on loading beside whatever comes next.
        watch.given_up.store(true, Ordering::Release);
        if let Some(after) = silent.get() {
            return Ok(Err(GetFailure::Silent(after)));
        }
        let (got, answered_in) = got?;
        if let Some(took) = answered_in {
            self.slowest = Some(self.slowest.map_or(took, |s| s.max(took)));
        }
        Ok(got)
    }

    /// Sends the request and reads its body; also how long the answer took
    /// to begin.
    #[allow(clippy::type_complexity)]
    fn try_get(
        &self,
        client: &Client,
        url: &Url,
        range: Option<(u64, u64)>,
        limit: u64,
        watch: &Watch,
        began: Instant,
    ) -> (
        std::result::Result<(Vec<u8>, Url), GetFailure>,
        Option<Duration>,
    ) {
        let mut answered_in = None;
        let mut fetch = || {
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
            let headers = self.headers.clone().unwrap_or_default();
            let origin = self.origin.as_ref().unwrap_or(url);
            let (mut resp, final_url) = send(
                client,
                Method::GET,
                url.clone(),
                origin,
                &headers,
                &extra,
                &self.cookies,
                &self.unanswered,
            )
            .map_err(|e| match e {
                SendError::Transport(e) => describe(e),
                SendError::Redirect(m) => GetFailure::Fatal(m),
            })?;
            answered_in = Some(began.elapsed());
            watch.patience.heard();
            watch.patience.answered.store(true, Ordering::Release);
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
                    skip_body(&mut resp, offset, watch)?;
                    read_exact_len(&mut resp, length, watch)?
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
                    read_exact_len(&mut resp, length, watch)?
                }
                None => read_limited(&mut resp, limit, watch)?,
            };
            Ok((body, final_url))
        };
        let got = fetch();
        (got, answered_in)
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
    fn a_wait_gives_way_to_a_command_only_in_the_read_it_waits_for() {
        let t = CancelToken::new();
        let long = || {
            std::thread::sleep(Duration::from_secs(3));
            Ok(())
        };
        t.begin_read(true);
        t.interrupt();
        // Another thread's work with the same token goes on.
        let other = t.clone();
        let elsewhere = std::thread::spawn(move || {
            let past = Instant::now() - READ_STALL * 2;
            (other.gives_way(past), other.given_up())
        });
        assert_eq!(elsewhere.join().unwrap(), (false, false));
        let began = Instant::now();
        assert!(interruptible(Some(&t), "x", long).is_err());
        assert!(t.given_up());
        let first = began.elapsed();
        assert!(first >= READ_STALL && first < READ_STALL * 3, "{first:?}");
        // What the same read tries next is over at once.
        assert!(interruptible(Some(&t), "x", long).is_err());
        assert!(began.elapsed() - first < READ_STALL / 2);
        let getter = HttpGetter::new(&[], Duration::from_secs(1), Some(t.clone()));
        assert!(getter.given_up() && !getter.sleep(Duration::from_secs(3), None));
        assert!(t.end_read());
        // With no command waiting, and outside a read, it waits.
        t.begin_read(true);
        assert!(!t.gives_way(Instant::now() - READ_STALL * 2));
        assert!(!t.end_read());
        assert_eq!(interruptible(Some(&t), "x", || Ok(7)).unwrap(), 7);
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
