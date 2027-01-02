//! HTTP/HTTPS byte-range reader with an LRU block cache and a background
//! streaming prefetcher.
//!
//! [`HttpRangeReader`] exposes a remote resource as [`Read`] + [`Seek`].
//! Data lives in fixed-size, block-aligned blocks kept in a shared LRU cache.
//!
//! - Opening costs ONE request: a ranged `GET` of the first block(s) (up to
//!   512 KiB) learns the length from `Content-Range`, confirms range support
//!   and leaves those blocks cached, so a container header is parsed without
//!   further requests. (`HEAD` is only used when the server hides the total.)
//! - Random probes (an MP4 `moov` at the end of the file, Matroska
//!   `SeekHead` / `Cues`) are served by small bounded `Range: bytes=A-B`
//!   requests on the calling thread, so container probing stays cheap.
//! - Once reading turns sequential (and the cache holds at least four
//!   blocks), a background thread keeps ONE open-ended `Range: bytes=A-`
//!   request streaming and hands every block to the cache the moment its
//!   bytes have arrived. Reading sequentially through cached blocks starts it
//!   at the first missing block before the reader gets there, so its round
//!   trip overlaps decoding. It stays up to [`HttpRangeReader::prefetch_ahead`]
//!   blocks ahead of the reader in RAM and then simply stops reading the
//!   socket (TCP flow control holds the server back) until the reader
//!   catches up. Once playback is under way, a seek to an uncached block
//!   moves the stream there directly: one request serves the seek target and
//!   everything after it. A body that breaks off mid-stream is resumed from
//!   the next missing block with a fresh range request.
//!
//! - Optional disk tier ([`HttpConfig::disk_cache_bytes`]): blocks evicted
//!   from the RAM cache go to a [`DiskCache`] ring file, and a RAM miss
//!   checks it before the network, so seeking back minutes costs no request.
//!   The stream also runs further ahead (half the disk ring, at most 256
//!   blocks) and writes the blocks past the RAM window straight to disk, so
//!   the buffer grows without using more RAM.
//! - Optional helper connections ([`HttpConfig::parallel_connections`]):
//!   while the stream's lead over the reader is under a quarter of its
//!   target, up to three helper threads fetch bounded chunks well ahead of
//!   it into the same cache. The stream never drops its connection for a
//!   helper's chunk; it reads through (discarding duplicates) and only
//!   reopens past a long run of blocks that are already cached. A seek (new
//!   generation) or dropping the reader stops the helpers.
//! - [`HttpStatsHandle`] reports cache fill, request count and smoothed
//!   download throughput, even after the reader moved into a demuxer.
//!
//! Timeouts: `HttpConfig::timeout` is for each wait anew (for the answer, then
//! for every single read of its body), so it bounds how long a socket may
//! stall, never the lifetime of a healthy multi-hour stream.
//!
//! - [`prewarm_head`] keeps the head it fetched in a small in-memory cache
//!   (at most [`PREWARM_MAX_ENTRIES`] entries, [`PREWARM_MAX_BYTES`] in all,
//!   each for [`PREWARM_TTL`]); [`HttpRangeReader::open`] of the same URL
//!   and headers takes it from there instead of sending the open probe.
//! - A line that comes back with another address leaves its connections open
//!   and dead. A stream that was wanted and brought nothing for
//!   [`HttpConfig::silent_after`] is replaced by one on another connection,
//!   while what was read ahead still plays, and not when its read times out.
//! - Connection failures (reset, broken pipe, timeout, a body cut short) get
//!   two retries more than [`HttpConfig::max_retries`] (when retries are on
//!   at all), and from the second one in a row on the client is rebuilt, so
//!   no pooled connection to a dead peer is reused.
//!
//! Privacy: the URL (path, query string, tokens) and the configured headers
//! are never logged or put into errors; only the host (see
//! [`HttpRangeReader::label`]) is.

use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, RwLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use veylo_base::log;

use veylo_base::url::Url;
use veylo_http::header::{
    HeaderMap, HeaderName, HeaderValue, CONTENT_LENGTH, CONTENT_RANGE, RANGE,
};
use veylo_http::here::Response;
use veylo_http::{Client, Method, Redirects, StatusCode};

use super::cookies::Cookies;
use super::disk_cache::DiskCache;
use super::net::{self, parse_content_range, CancelToken, SendError};
use crate::demux::StreamHints;
use crate::{PlayerError, Result};

mod line;
mod sequential;
mod side;
use line::LineMeter;
pub use sequential::SequentialHttpReader;
pub(crate) use side::{Blocks, SideNotes};

/// Longest run of blocks one bounded request fetches during sequential reads
/// when the background stream is off (caches of fewer than four blocks).
pub const MAX_READAHEAD_BLOCKS: u64 = 8;
/// Most blocks the background stream keeps ahead of the reader in RAM (128 MiB
/// of 256 KiB blocks). The default cache is smaller and keeps 48 MiB, ~5 s of
/// an 80 Mb/s 4K remux.
pub const MAX_PREFETCH_BLOCKS: u64 = 512;
/// Smallest accepted block size.
const MIN_BLOCK_SIZE: usize = 1024;
/// Longest wait between retries.
/// How long dropping the reader waits for the prefetch thread to exit before
/// detaching it (it can only be stuck in a socket read, which times out).
const DROP_JOIN_WAIT: Duration = Duration::from_secs(1);
/// The same once the source was cancelled.
const CANCELLED_JOIN_WAIT: Duration = Duration::from_millis(100);
/// Most connections one reader opens at once (stream + helpers).
pub const MAX_PARALLEL_CONNECTIONS: usize = 4;
/// Most blocks one helper request fetches.
const MAX_HELPER_CHUNK: u64 = 16;
/// How far past the stream's next block helpers start (at most).
const MAX_HELPER_GAP: u64 = 24;
/// The stream reopens past cached blocks only when at least this many
/// follow in a row; shorter runs are read through on the open connection
/// (a reconnect costs far more than a few duplicate blocks).
const REOPEN_SKIP_BLOCKS: u64 = 8;
/// A jump to where the stream would take longer than this to arrive reopens it there: a new
/// request costs some 0.3 s, while ten seconds of a 4K remux take 6 s to come through at
/// 100 Mbit/s.
const REOPEN_AFTER_SECS: f64 = 1.0;
/// Most bytes the open probe fetches (whole blocks, one or two).
const PROBE_BYTES: u64 = 512 * 1024;
/// The same for a film whose beginning is read on, or is not wanted.
const FIRST_BYTES: u64 = 256 * 1024;
/// And for a Matroska file that is gone on with elsewhere: its header is small
/// and says where its index is, and a connection that has just been opened
/// brings little at a time.
const GLANCE_BYTES: u64 = 64 * 1024;
/// A server that gives only one connection says so within this.
const REFUSED_WITHIN: Duration = Duration::from_secs(5);
/// How long a stream that is given up has to be gone.
const STREAM_GOES: Duration = Duration::from_millis(150);
/// Blocks in a row read elsewhere while a source is opened, and its stream
/// goes there after all.
const OPENING_LOOKS: u8 = 32;
/// Most blocks the stream runs past the RAM window onto the disk cache.
const MAX_DISK_AHEAD_BLOCKS: u64 = 256;
/// Blocks kept in RAM where there is a disk cache (16 MiB of 256 KiB ones).
const RAM_BESIDE_DISK: usize = 64;
/// Blocks the stream still keeps ahead of the reader while it gives way to
/// something else on the same line ([`State::gives_way`]).
const GIVING_WAY_AHEAD: u64 = 8;
/// Blocks read inside a stream window before reads count as playback (and
/// a seek miss moves the stream at once instead of a bounded probe fetch).
const PLAYING_AFTER_BLOCKS: u64 = 4;
/// Active download time gathered before one throughput sample.
const METER_WINDOW: Duration = Duration::from_millis(100);
/// Extra retries a connection failure gets on top of `max_retries`.
const EXTRA_RECONNECTS: u32 = 2;
/// Least time between two restarts of a failed stream while the reader still
/// reads from the cache.
const RESTART_EVERY: Duration = Duration::from_secs(2);
/// Most block buffers kept for reuse (16 x 256 KiB = 4 MiB).
const POOL_BUFFERS: usize = 16;
/// TCP keep-alive interval of every connection, so a dead peer behind a NAT
/// is noticed instead of stalling a long-idle stream until the timeout.
const TCP_KEEPALIVE: Duration = Duration::from_secs(30);
/// Blocks the reader reads in a row at a far-away position (after it jumped
/// beyond the stream's reach during playback) before the background stream
/// moves there; fewer are container probes, served by bounded requests so
/// the playback stream and its connection survive.
const PROBE_RESTART_BLOCKS: u8 = 2;
/// Blocks [`HttpRangeReader`] keeps handy without taking the cache lock
/// (a progressive MP4 alternates between its video and audio chunks).
const CURRENT_SLOTS: usize = 3;
/// A bounded fetch starting this close to the end of the resource (in
/// blocks; 4 MiB of 256 KiB blocks) runs on to the end in the same request:
/// MP4 `moov` at the end, MKV Cues and MPEG-TS tail scans then cost one
/// round trip instead of two.
const TAIL_FETCH_BLOCKS: u64 = 16;
/// Most heads [`prewarm_head`] keeps for a later [`HttpRangeReader::open`].
pub const PREWARM_MAX_ENTRIES: usize = 4;
/// Most bytes all prewarmed heads together keep.
pub const PREWARM_MAX_BYTES: usize = 32 << 20;
/// How long a prewarmed head stays usable.
pub const PREWARM_TTL: Duration = Duration::from_secs(300);

type Block = Arc<Vec<u8>>;
/// A block evicted from RAM on its way to disk, with the reader's block then.
type Spilled = (u64, Block, u64);

/// Settings for [`HttpRangeReader`].
#[derive(Clone)]
pub struct HttpConfig {
    /// Extra request headers (e.g. `Authorization`, `Cookie`, `Referer`).
    /// Sent on every request; never logged.
    pub headers: Vec<(String, String)>,
    /// Where the link led when somebody last asked: the first request goes
    /// there, without its redirects. The link itself is asked again once that
    /// address is no more (they are good for an hour or a day). Never logged.
    pub start_at: Option<String>,
    /// Size of one cached block.
    pub block_size: usize,
    /// Blocks kept in the LRU cache (`block_size * max_cached_blocks` bytes).
    /// Three quarters of it (half below 32 blocks; at most
    /// [`MAX_PREFETCH_BLOCKS`]) is streamed ahead of the reader; below four
    /// blocks there is no background stream.
    pub max_cached_blocks: usize,
    /// Longest stall of one network wait: connecting and sending a request,
    /// or a single body read. Not a limit on a whole (streaming) request.
    pub timeout: Duration,
    /// How long the stream may bring nothing before another connection takes
    /// its place; twice as long each time that brings nothing either.
    pub silent_after: Duration,
    /// Retries for transient failures (I/O errors, timeouts, 5xx, 408, 429).
    pub max_retries: u32,
    /// Size of the on-disk ring cache behind the RAM cache; 0 (default)
    /// turns it off. `256 << 20` keeps recently played media on disk and
    /// lets the stream buffer up to 64 MiB further ahead there.
    pub disk_cache_bytes: u64,
    /// Directory of the disk cache file; `None` uses the first usable of
    /// [`DiskCache::default_dirs`] (`$XDG_CACHE_HOME/veylo/stream-cache`,
    /// `~/.cache/veylo/stream-cache`, then the temp dir). The file is nameless (Unix) or removed on
    /// drop, and its name never carries anything about the source.
    pub disk_cache_dir: Option<PathBuf>,
    /// Connections used while streaming sequentially (1, the default, keeps
    /// one persistent stream). 2..=[`MAX_PARALLEL_CONNECTIONS`] adds helper
    /// range fetchers whenever the stream's lead falls under a quarter of its
    /// target.
    pub parallel_connections: usize,
    /// It will be read from its beginning on: what follows the first bytes
    /// comes with the same answer, instead of another request once the
    /// source is open. (An index that stands elsewhere is then asked for
    /// over a second connection.)
    pub goes_on: bool,
    /// What is known for the choice of a quality, when it is a stream (HLS,
    /// DASH) and not a file.
    pub stream: StreamHints,
    /// Stops this source's network waits (the engine cancels it on stop):
    /// reads, retries and the open then fail at once instead of waiting
    /// out a stalled connection. `None`: not cancellable.
    pub cancel: Option<CancelToken>,
}

impl Default for HttpConfig {
    fn default() -> Self {
        Self {
            headers: Vec::new(),
            start_at: None,
            block_size: 256 * 1024,
            // 64 MiB of cache: 48 MiB streamed ahead (~5 s of a 4K remux at
            // 80 Mb/s, enough to ride out network jitter) and ~16 MiB behind
            // the reader for short seeks back.
            max_cached_blocks: 256,
            timeout: Duration::from_secs(30),
            silent_after: Duration::from_secs(5),
            max_retries: 3,
            disk_cache_bytes: 0,
            disk_cache_dir: None,
            parallel_connections: 1,
            goes_on: false,
            stream: StreamHints::default(),
            cancel: None,
        }
    }
}

impl HttpConfig {
    /// The bytes of a film that may be held in memory.
    pub(crate) fn memory(&self) -> usize {
        self.block_size.saturating_mul(self.max_cached_blocks)
    }
}

/// Live network and cache figures of one [`HttpRangeReader`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct HttpStats {
    pub ram_cached_bytes: u64,
    pub ram_capacity_bytes: u64,
    /// Bytes cached (in RAM or on disk) contiguously after the reader's
    /// block.
    pub prefetch_ahead_bytes: u64,
    /// Bytes of the file after the reader's block: no more can be cached.
    pub remaining_bytes: u64,
    pub disk_cached_bytes: u64,
    pub disk_capacity_bytes: u64,
    pub disk_hits: u64,
    pub total_downloaded_bytes: u64,
    /// Exponentially smoothed download throughput in bytes/sec. (Of what was
    /// taken in while the stream waited for room too: see `line_bps`.)
    pub throughput_bps: u64,
    /// Bytes a second the line itself brings, measured while nothing else
    /// held the loading up; 0 until that is known.
    pub line_bps: u64,
    pub http_requests: u64,
    /// Failed request attempts that were tried again.
    pub retries: u64,
    /// Times the connection pool was dropped after repeated failures.
    pub connection_resets: u64,
    /// Reads that had to wait for the stream (or a helper) to deliver.
    pub read_stalls: u64,
    /// Time those reads waited, in ms.
    pub read_stall_ms: u64,
    /// Requests that failed for good (retries exhausted or fatal).
    pub failed_requests: u64,
}

impl std::fmt::Debug for HttpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Header values may be credentials: show names only.
        let names: Vec<&str> = self.headers.iter().map(|(n, _)| n.as_str()).collect();
        f.debug_struct("HttpConfig")
            .field("headers", &names)
            .field("start_at", &self.start_at.is_some())
            .field("block_size", &self.block_size)
            .field("max_cached_blocks", &self.max_cached_blocks)
            .field("timeout", &self.timeout)
            .field("max_retries", &self.max_retries)
            .field("disk_cache_bytes", &self.disk_cache_bytes)
            .field("disk_cache_dir", &self.disk_cache_dir)
            .field("parallel_connections", &self.parallel_connections)
            .field("goes_on", &self.goes_on)
            .field("cancel", &self.cancel)
            .finish()
    }
}

/// Outcome of one request attempt.
enum Failure {
    /// Worth retrying (network hiccup, 5xx, short body).
    Transient(String),
    /// The connection broke (reset, broken pipe, timeout, cut body): worth
    /// a few more retries than `Transient`, on a fresh client.
    Connection(String),
    /// Retrying will not help (4xx, protocol violation).
    Fatal(String),
    /// A 4xx on a redirected URL; the original URL may still work.
    Stale(String),
    /// 429 / 503 with a `Retry-After`: retry, but not before that.
    Throttled(String, Duration),
}

/// `host[:port]` of a URL: the only part of it we ever log.
fn host_label(url: &Url) -> String {
    let host = url.host_str().unwrap_or("unknown-host");
    match url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    }
}

fn send_failure(e: &veylo_http::Error) -> Failure {
    match e.is_request() || e.is_body() {
        true => Failure::Connection(e.to_string()),
        false => Failure::Fatal(e.to_string()),
    }
}

fn retryable_status(s: StatusCode) -> bool {
    s.is_server_error() || s == StatusCode::TOO_MANY_REQUESTS || s == StatusCode::REQUEST_TIMEOUT
}

/// The failure a retryable status is: throttled when the server said how
/// long to wait.
fn retryable_failure(resp: &Response) -> Failure {
    let msg = format!("HTTP {}", resp.status());
    match net::retry_after(resp) {
        Some(wait) => Failure::Throttled(msg, wait),
        None => Failure::Transient(msg),
    }
}

fn header_str(resp: &Response, name: HeaderName) -> Option<&str> {
    resp.headers().get(name)?.to_str().ok()
}

fn backoff(tries: u32) -> Duration {
    net::backoff(tries)
}

/// What a range response carries.
struct Span {
    /// Last byte (inclusive) the body will deliver; `u64::MAX` if unknown.
    end: u64,
    /// Total length stated by the server.
    total: Option<u64>,
    /// `200 OK`: the server ignored the range and sends the whole resource.
    whole: bool,
}

/// What the open probe learnt.
enum ProbeReply {
    /// `206`: the first bytes, the stated total (`None` for `*`), and the
    /// answer itself where more of it is to come.
    Ranged {
        body: Vec<u8>,
        total: Option<u64>,
        rest: Option<Begun>,
    },
    /// `200`: the server ignores byte ranges; the response streams the
    /// whole resource from byte 0.
    NoRanges(Response),
    /// `416` with `bytes */0`: the resource is empty.
    Empty,
}

/// An answer that goes on, read up to the end of a block.
type Begun = (Response, Span);

/// What one source sends with every request: its headers (values marked
/// sensitive), plus the timeout and URL kind that pick its pooled [`Client`],
/// which is process-wide (see [`shared_client`]).
#[derive(Clone)]
struct ClientSpec {
    timeout: Duration,
    headers: HeaderMap,
    loopback: bool,
}

/// Longest wait for a TCP connect.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// A process-wide pooled client, the settings it was built for, and how many
/// times it was replaced.
struct PooledClient {
    loopback: bool,
    timeout: Duration,
    client: Client,
    generation: u64,
}

/// The shared clients: in practice one standard client and one `no_proxy`
/// loopback client (local relays such as the media proxy and tests must never
/// use a system proxy); a source that configures another timeout gets (and
/// shares) a client of its own, which waits that long each time.
static CLIENTS: Mutex<Vec<PooledClient>> = Mutex::new(Vec::new());

fn build_shared_client(loopback: bool, timeout: Duration) -> Client {
    // No client-level headers: those are per source and go on every request.
    // Redirects are followed by hand ([`net::send`]), so credentials are
    // scoped to their origin on every hop.
    let mut builder = Client::builder()
        .redirects(Redirects::None)
        .read_timeout(timeout)
        .connect_timeout(timeout.min(CONNECT_TIMEOUT))
        .user_agent(concat!("veylo-player/", env!("CARGO_PKG_VERSION")))
        .tcp_keepalive(TCP_KEEPALIVE)
        .in_common();
    if loopback {
        builder = builder.no_proxy();
    }
    builder.build()
}

/// The process-wide client for `loopback` URLs and `timeout`, with its
/// generation, built on first use. They share their connections, among each
/// other and with whoever checked the link before, so sources, probes,
/// prewarms, dual sources and HLS all reuse warm ones (and TLS sessions) to
/// the same host.
pub(crate) fn shared_client(loopback: bool, timeout: Duration) -> (Client, u64) {
    let mut clients = CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = clients
        .iter()
        .find(|c| c.loopback == loopback && c.timeout == timeout)
    {
        return (c.client.clone(), c.generation);
    }
    let client = build_shared_client(loopback, timeout);
    clients.push(PooledClient {
        loopback,
        timeout,
        client: client.clone(),
        generation: 0,
    });
    (client, 0)
}

/// Replaces the shared client (a new, empty connection pool) unless another
/// source already did since the caller got generation `seen`. Requests in
/// flight keep their old client. Returns whether a fresh pool is in place.
pub(crate) fn reset_shared_client(loopback: bool, timeout: Duration, seen: u64) -> bool {
    let mut clients = CLIENTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = clients
        .iter_mut()
        .find(|c| c.loopback == loopback && c.timeout == timeout)
    else {
        return false;
    };
    // (Somebody else may have dropped the pool already after our failure.)
    if slot.generation == seen {
        slot.generation = slot.generation.wrapping_add(1);
        slot.client.forget_connections();
    }
    true
}

/// Issues requests for one resource; shared by the reader and its prefetch
/// thread.
struct Fetcher {
    spec: ClientSpec,
    /// Generation of the shared client this source last used (see
    /// [`reset_shared_client`]).
    client_gen: AtomicU64,
    /// Times this source dropped the shared connection pool.
    client_resets: AtomicU64,
    /// URL as given; never logged. Its origin is the only one the
    /// configured credentials go to (see [`net::headers_for`]).
    origin: Url,
    /// URL requests go to (the final URL after the latest redirects); never logged.
    url: Mutex<Url>,
    /// `host[:port]`, safe for logs and errors.
    label: String,
    max_retries: u32,
    /// Cancels waits, retries and blocking fetches (see [`HttpConfig::cancel`]).
    cancel: Option<CancelToken>,
    /// Since when a server owes the latest request its answer.
    unanswered: net::Unanswered,
    /// What the servers of this film set. Never logged.
    cookies: Cookies,
    /// The open gave up on a silent server: no more tries.
    given_up: AtomicBool,
    /// The length of the file it opened (0: not known yet).
    len: AtomicU64,
    /// It may replace the client that all share. Not one beside a film: the
    /// thread of a client has the priority of the one that made it, and those
    /// that read beside a film have a low one.
    resets: bool,
    requests: AtomicU64,
    /// Failed attempts tried again (diagnostics).
    retries: AtomicU64,
    /// Requests given up on (diagnostics).
    failed_requests: AtomicU64,
}

/// Retry bookkeeping of one request (or one stream between deliveries).
#[derive(Debug, Default)]
struct RetryState {
    tries: u32,
    /// The original URL was tried again after a stale redirect.
    restarted: bool,
    /// First failure since the last success: retries stop after
    /// [`net::RETRY_BUDGET`].
    since: Option<Instant>,
}

impl RetryState {
    /// A success: the next failure starts afresh. (An address that brought
    /// something and expires later is not the first one's fault: a film left
    /// paused twice for an hour outlives two of them.)
    fn succeeded(&mut self) {
        *self = Self::default();
    }
}

impl Fetcher {
    /// The shared client for this source's kind of URL.
    fn client(&self) -> Client {
        let (client, generation) = shared_client(self.spec.loopback, self.spec.timeout);
        self.client_gen.store(generation, Ordering::Relaxed);
        client
    }

    fn cancelled(&self) -> bool {
        self.given_up.load(Ordering::Acquire) || net::is_cancelled(self.cancel.as_ref())
    }

    /// The error to fail with once the server has kept silent for longer
    /// than the open allows.
    fn silent(&self) -> Option<PlayerError> {
        self.unanswered.too_long(self.cancel.as_ref(), &self.label)
    }

    /// Waits out a backoff; false when cancelled meanwhile.
    fn sleep(&self, wait: Duration) -> bool {
        match &self.cancel {
            Some(c) => c.sleep(wait),
            None => {
                std::thread::sleep(wait);
                true
            }
        }
    }

    /// Sends `method` (plus `extra` headers) to the current URL, following
    /// redirects by hand with this source's headers scoped to its origin:
    /// (response, whether the request went to a remembered redirect target).
    /// A successful reply's final URL is remembered, so later requests skip
    /// the redirect chain.
    fn send(
        &self,
        method: Method,
        extra: &[(HeaderName, HeaderValue)],
    ) -> std::result::Result<(Response, bool), Failure> {
        if self.cancelled() {
            return Err(Failure::Fatal("cancelled".into()));
        }
        self.requests.fetch_add(1, Ordering::Relaxed);
        let url = self.url();
        let redirected = url != self.origin;
        let client = self.client();
        let asked = Instant::now();
        let (resp, final_url) = net::send(
            &client,
            method,
            url.clone(),
            &self.origin,
            &self.spec.headers,
            extra,
            &self.cookies,
            &self.unanswered,
        )
        .map_err(|e| match e {
            SendError::Transport(e) => send_failure(&e),
            SendError::Redirect(m) => Failure::Fatal(m),
        })?;
        log::debug!(
            "http: {} answered {} in {} ms",
            self.label,
            header_str(&resp, CONTENT_RANGE).unwrap_or("without a range"),
            asked.elapsed().as_millis()
        );
        if final_url != url && resp.status().is_success() {
            self.set_url(final_url);
        }
        Ok((resp, redirected))
    }

    /// Drops the connection pool: later requests open fresh connections.
    /// Requests in flight keep their (old) client.
    fn reset_client(&self) {
        let seen = self.client_gen.load(Ordering::Relaxed);
        if self.resets && reset_shared_client(self.spec.loopback, self.spec.timeout, seen) {
            self.client_resets.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Retries a connection failure gets (none when retries are off).
    fn connection_budget(&self) -> u32 {
        if self.max_retries == 0 {
            0
        } else {
            self.max_retries + EXTRA_RECONNECTS
        }
    }

    fn url(&self) -> Url {
        self.url.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether the address ends as the name of a file of one of these kinds.
    fn names(&self, kinds: &[&str]) -> bool {
        let url = self.url();
        let name = url.path().to_ascii_lowercase();
        let kind = name.rsplit_once('.').map_or("", |(_, kind)| kind);
        kinds.contains(&kind)
    }

    /// Has another connection to the server, beside the one that is used now,
    /// ready for the next request.
    fn ready_another(&self) {
        let (client, url) = (self.client(), self.url());
        if client.waiting(&url) > 1 {
            return;
        }
        let thread = std::thread::Builder::new().name("veylo-http-ready".into());
        // (Who needs it and does not find it makes one of its own.)
        let _ = thread.spawn(move || client.warm(&url));
    }

    fn set_url(&self, url: Url) {
        *self.url.lock().unwrap_or_else(|e| e.into_inner()) = url;
    }

    /// `HEAD`: the length the server states (when it states one).
    fn try_head(&self) -> std::result::Result<Option<u64>, Failure> {
        let (resp, _) = self.send(Method::HEAD, &[])?;
        let status = resp.status();
        if retryable_status(status) {
            return Err(retryable_failure(&resp));
        }
        if !status.is_success() {
            return Err(Failure::Fatal(format!("HTTP {status}")));
        }
        let len = header_str(&resp, CONTENT_LENGTH).and_then(|v| v.trim().parse::<u64>().ok());
        Ok(len.filter(|&l| l > 0))
    }

    /// `GET` of the whole resource (no `Range`), for servers without byte
    /// ranges: the streaming response and its stated length.
    fn try_get_whole(&self) -> std::result::Result<(Response, Option<u64>), Failure> {
        let (resp, redirected) = self.send(Method::GET, &[])?;
        match resp.status() {
            s if s.is_success() => {
                let len = resp.content_length();
                Ok((resp, len))
            }
            s if retryable_status(s) => Err(retryable_failure(&resp)),
            s if s.is_client_error() && redirected => Err(Failure::Stale(format!("HTTP {s}"))),
            s => Err(Failure::Fatal(format!("HTTP {s}"))),
        }
    }

    /// Sends `GET` with `Range: bytes=start-end` (open-ended for `None`) and
    /// checks the response status and range.
    fn send_range(
        &self,
        start: u64,
        end: Option<u64>,
    ) -> std::result::Result<(Response, Span), Failure> {
        let (resp, redirected) = self.get_range(start, end)?;
        self.check_range(resp, redirected, start, end)
    }

    /// Sends `GET` with `Range: bytes=start-end` (open-ended for `None`):
    /// (response, whether it went to a redirected URL).
    fn get_range(
        &self,
        start: u64,
        end: Option<u64>,
    ) -> std::result::Result<(Response, bool), Failure> {
        let range = match end {
            Some(end) => format!("bytes={start}-{end}"),
            None => format!("bytes={start}-"),
        };
        let value = HeaderValue::from_str(&range)
            .map_err(|_| Failure::Fatal("invalid byte range".into()))?;
        self.send(Method::GET, &[(RANGE, value)])
    }

    /// Checks a range response's status and range.
    fn check_range(
        &self,
        resp: Response,
        redirected: bool,
        start: u64,
        end: Option<u64>,
    ) -> std::result::Result<(Response, Span), Failure> {
        let describe_range = || match end {
            Some(end) => format!("{start}-{end}"),
            None => format!("{start}-"),
        };
        match resp.status() {
            StatusCode::PARTIAL_CONTENT => {
                let (a, b, total) = header_str(&resp, CONTENT_RANGE)
                    .and_then(parse_content_range)
                    .ok_or_else(|| Failure::Fatal("206 without a valid Content-Range".into()))?;
                if a != start || b < a {
                    return Err(Failure::Fatal(format!(
                        "server returned range {a}-{b} for {}",
                        describe_range()
                    )));
                }
                let len = self.len.load(Ordering::Relaxed);
                if len > 0 && total.is_some_and(|t| t != len) {
                    // A link that ran out leads to a notice, or to another
                    // release: its bytes do not go with those of this one.
                    let msg = "another file is there now".to_string();
                    return Err(match redirected {
                        true => Failure::Stale(msg),
                        false => Failure::Fatal(msg),
                    });
                }
                Ok((
                    resp,
                    Span {
                        end: b,
                        total,
                        whole: false,
                    },
                ))
            }
            StatusCode::OK if start == 0 => {
                // Range ignored: the body is the whole resource from byte 0.
                let total = resp.content_length();
                let end = total.map_or(u64::MAX, |t| t.saturating_sub(1));
                Ok((
                    resp,
                    Span {
                        end,
                        total,
                        whole: true,
                    },
                ))
            }
            StatusCode::OK => Err(Failure::Fatal("server ignored the byte range".into())),
            StatusCode::RANGE_NOT_SATISFIABLE => Err(Failure::Fatal(format!(
                "range {} not satisfiable",
                describe_range()
            ))),
            s if retryable_status(s) => Err(retryable_failure(&resp)),
            s if s.is_client_error() && redirected => Err(Failure::Stale(format!("HTTP {s}"))),
            s => Err(Failure::Fatal(format!("HTTP {s}"))),
        }
    }

    /// The open probe: one ranged `GET` of bytes `0..=end` that also learns
    /// the length and whether ranges work. With `on` it asks for all that
    /// follows as well.
    fn try_probe(&self, end: u64, on: bool) -> std::result::Result<ProbeReply, Failure> {
        let asked = (!on).then_some(end);
        let (resp, redirected) = self.get_range(0, asked)?;
        if resp.status() == StatusCode::RANGE_NOT_SATISFIABLE {
            // `bytes */0`: an empty resource (no byte 0 to send).
            let total = header_str(&resp, CONTENT_RANGE)
                .and_then(|v| v.trim().strip_prefix("bytes")?.trim().strip_prefix("*/"))
                .and_then(|t| t.trim().parse::<u64>().ok());
            if total == Some(0) {
                return Ok(ProbeReply::Empty);
            }
        }
        let (mut resp, span) = self.check_range(resp, redirected, 0, asked)?;
        if span.whole {
            return Ok(ProbeReply::NoRanges(resp));
        }
        let want = span.end.min(end).saturating_add(1);
        let body = read_body(&mut resp, want)?;
        Ok(ProbeReply::Ranged {
            body,
            total: span.total,
            rest: (on && span.end > end).then_some((resp, span)),
        })
    }

    /// Ranged `GET` of `start..=end` read straight into one buffer per
    /// block of `block_size` bytes (the last may be shorter), each obtained
    /// from `alloc`: no whole-body buffer and no second copy of the bytes.
    /// A server that sends a shorter range than asked still delivers the
    /// whole blocks it covers (at least one, else the attempt failed).
    fn try_blocks(
        &self,
        start: u64,
        end: u64,
        block_size: u64,
        alloc: &dyn Fn(usize) -> Vec<u8>,
    ) -> std::result::Result<Vec<Vec<u8>>, Failure> {
        let (mut resp, span) = self.send_range(start, Some(end))?;
        let mut total = end - start + 1;
        if span.end < end {
            // Only whole blocks count: a partial one is fetched again later.
            let got = span.end.saturating_sub(start).saturating_add(1);
            let whole = got / block_size * block_size;
            if whole == 0 {
                return Err(Failure::Transient(format!(
                    "short read ({got} of {total} bytes)"
                )));
            }
            total = whole;
        }
        let mut blocks = Vec::with_capacity(total.div_ceil(block_size) as usize);
        let mut done = 0u64;
        while done < total {
            if self.cancelled() {
                return Err(Failure::Fatal("cancelled".into()));
            }
            let size = (total - done).min(block_size) as usize;
            let mut buf = alloc(size);
            read_full(&mut resp, &mut buf, || ())?;
            blocks.push(buf);
            done += size as u64;
        }
        Ok(blocks)
    }

    /// Runs `attempt` with retries and exponential backoff for transient
    /// failures. `sleep` waits out a backoff and returns false to give up
    /// (the prefetch thread being cancelled).
    fn with_retries<T>(
        &self,
        what: &str,
        sleep: &mut dyn FnMut(Duration) -> bool,
        mut attempt: impl FnMut(&Self) -> std::result::Result<T, Failure>,
    ) -> Result<T> {
        let mut state = RetryState::default();
        loop {
            let failure = match attempt(self) {
                Ok(v) => return Ok(v),
                Err(f) => f,
            };
            match self.retry_decision(what, failure, &mut state) {
                Ok(None) => {}
                Ok(Some(wait)) => {
                    if !sleep(wait) {
                        return Err(net::cancelled(&format!("{} {what}", self.label)));
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Whether to retry a failure: `Ok(None)` retries at once (stale
    /// redirect), `Ok(Some(backoff))` after a pause, `Err` gives up (retries
    /// used up, past [`net::RETRY_BUDGET`] since the first failure, or
    /// cancelled).
    fn retry_decision(
        &self,
        what: &str,
        failure: Failure,
        state: &mut RetryState,
    ) -> Result<Option<Duration>> {
        if self.cancelled() {
            return Err(net::cancelled(&format!("{} {what}", self.label)));
        }
        let since = *state.since.get_or_insert_with(Instant::now);
        let fits = |wait: Duration| since.elapsed() + wait <= net::RETRY_BUDGET;
        let tries = state.tries;
        match failure {
            Failure::Stale(msg) if !state.restarted => {
                log::debug!(
                    "http: {} {what}: {msg} on redirected URL, retrying the original",
                    self.label
                );
                self.set_url(self.origin.clone());
                state.restarted = true;
                self.retries.fetch_add(1, Ordering::Relaxed);
                Ok(None)
            }
            // A server that asks for a long pause does not answer now.
            Failure::Throttled(msg, after)
                if !net::worth_waiting(Some(after), self.cancel.as_ref()) =>
            {
                self.failed_requests.fetch_add(1, Ordering::Relaxed);
                Err(PlayerError::Network(format!(
                    "{} {what}: {msg}",
                    self.label
                )))
            }
            Failure::Transient(msg) if tries < self.max_retries && fits(backoff(tries)) => {
                let wait = backoff(tries);
                log::warn!(
                    "http: {} {what} failed ({msg}); retry {} of {} in {wait:?}",
                    self.label,
                    tries + 1,
                    self.max_retries
                );
                state.tries += 1;
                self.retries.fetch_add(1, Ordering::Relaxed);
                Ok(Some(wait))
            }
            Failure::Throttled(msg, after)
                if tries < self.max_retries && fits(after.max(backoff(tries))) =>
            {
                let wait = after.max(backoff(tries));
                log::warn!(
                    "http: {} {what} throttled ({msg}); retry {} of {} in {wait:?}",
                    self.label,
                    tries + 1,
                    self.max_retries
                );
                state.tries += 1;
                self.retries.fetch_add(1, Ordering::Relaxed);
                Ok(Some(wait))
            }
            Failure::Connection(msg)
                if tries < self.connection_budget() && fits(backoff(tries)) =>
            {
                let wait = backoff(tries);
                if tries >= 1 {
                    // Failing again: do not trust any pooled connection, nor
                    // that the server a redirect named is still there.
                    self.reset_client();
                    if !state.restarted && self.url() != self.origin {
                        self.set_url(self.origin.clone());
                        state.restarted = true;
                    }
                }
                log::warn!(
                    "http: {} {what} connection failed ({msg}); reconnect {} of {} in {wait:?}",
                    self.label,
                    tries + 1,
                    self.connection_budget()
                );
                state.tries += 1;
                self.retries.fetch_add(1, Ordering::Relaxed);
                Ok(Some(wait))
            }
            // The server that a redirect named fails for good: the link may
            // lead to another one by now.
            Failure::Transient(msg) | Failure::Connection(msg) | Failure::Throttled(msg, _)
                if self.max_retries > 0 && !state.restarted && self.url() != self.origin =>
            {
                log::warn!("http: {} {what}: {msg}; asking the link again", self.label);
                self.set_url(self.origin.clone());
                *state = RetryState {
                    restarted: true,
                    ..RetryState::default()
                };
                self.retries.fetch_add(1, Ordering::Relaxed);
                Ok(Some(backoff(0)))
            }
            Failure::Transient(msg)
            | Failure::Connection(msg)
            | Failure::Fatal(msg)
            | Failure::Stale(msg)
            | Failure::Throttled(msg, _) => {
                self.failed_requests.fetch_add(1, Ordering::Relaxed);
                Err(PlayerError::Network(format!(
                    "{} {what}: {msg}",
                    self.label
                )))
            }
        }
    }
}

/// Reads up to `want` bytes of a response body; a short body is transient.
fn read_body(resp: &mut Response, want: u64) -> std::result::Result<Vec<u8>, Failure> {
    let mut body = Vec::with_capacity(want.min(64 << 20) as usize);
    resp.take(want)
        .read_to_end(&mut body)
        .map_err(|e| Failure::Connection(format!("reading body: {}", e.kind())))?;
    if (body.len() as u64) < want {
        return Err(Failure::Connection(format!(
            "body ended after {} of {want} bytes",
            body.len()
        )));
    }
    Ok(body)
}

/// Fills `buf` from a streaming body; an early end or I/O error is transient.
/// `heard` is told whenever some of it comes.
fn read_full(
    resp: &mut Response,
    buf: &mut [u8],
    heard: impl Fn(),
) -> std::result::Result<(), Failure> {
    let mut filled = 0;
    while filled < buf.len() {
        match resp.read(&mut buf[filled..]) {
            Ok(0) => {
                return Err(Failure::Connection(format!(
                    "stream ended {filled} bytes into a {}-byte block",
                    buf.len()
                )))
            }
            Ok(n) => {
                filled += n;
                heard();
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(Failure::Connection(format!("reading stream: {}", e.kind()))),
        }
    }
    Ok(())
}

/// A helper connection's chunk in flight (inclusive block range).
#[derive(Debug, Clone, Copy)]
struct Claim {
    generation: u64,
    first: u64,
    last: u64,
}

/// How many helper connections are worth having. Where the stream alone
/// brings more than the film takes none is, and what one would load far
/// ahead would only keep back what is waited for. Where it is the line that
/// holds the film up they take from each other: each one has to show that
/// more comes with it than without.
#[derive(Debug, Default)]
struct Boost {
    /// Helpers that may load.
    allowed: usize,
    /// Since when no more are tried: the last one brought nothing, or all are
    /// there.
    settled: Option<Instant>,
    /// Since when it is measured, and what had been loaded by then.
    since: Option<(Instant, u64)>,
    /// Bytes a second before the last one joined.
    before: f64,
}

/// What the stream brings alone before a helper joins it.
const HELP_AFTER: u64 = 2 << 20;
/// How long a number of connections is measured for.
const HELP_MEASURE: Duration = Duration::from_millis(1000);
/// One more has to bring this many times as much.
const HELP_GAIN: f64 = 1.2;
/// A stream that brings this many times what the film takes needs no help.
const HELP_NEEDLESS: f64 = 2.0;
/// What was found out is true for so long, also where the film goes on
/// somewhere else.
const HELP_KNOWN: Duration = Duration::from_secs(120);

impl Boost {
    /// The stream is short of its lead, and `loaded` bytes have come in all
    /// by now: how many helpers may give it, for a film that `takes` so many
    /// bytes a second (0: not known).
    fn helpers(&mut self, now: Instant, loaded: u64, takes: u64, most: usize) -> usize {
        let (since, before) = *self.since.get_or_insert((now, loaded));
        let (time, came) = (now - since, loaded.saturating_sub(before));
        let known = match self.allowed {
            0 => came >= HELP_AFTER,
            _ => time >= HELP_MEASURE,
        };
        if !known || self.settled.is_some() || most == 0 {
            return self.allowed.min(most);
        }
        let brings = came as f64 / time.as_secs_f64().max(1e-3);
        if self.allowed == 0 && takes > 0 && brings >= takes as f64 * HELP_NEEDLESS {
            self.since = Some((now, loaded));
            return 0;
        }
        if self.allowed > 0 && brings < self.before * HELP_GAIN {
            self.allowed -= 1;
            self.settled = Some(now);
        } else if self.allowed < most {
            self.allowed += 1;
        } else {
            self.settled = Some(now);
        }
        (self.before, self.since) = (brings, Some((now, loaded)));
        self.allowed.min(most)
    }

    /// The stream's answer begins: until now it was on its way to the server, which says nothing
    /// of how much comes.
    fn answered(&mut self, now: Instant, loaded: u64) {
        if self.allowed == 0 {
            self.since = Some((now, loaded));
        }
    }

    /// It needs none for now: what comes says nothing.
    fn rest(&mut self) {
        self.since = None;
    }

    /// For the same resource from another place on.
    fn again(&self, now: Instant) -> Self {
        let known = self
            .settled
            .filter(|at| now.saturating_duration_since(*at) < HELP_KNOWN);
        Self {
            allowed: known.map_or(0, |_| self.allowed),
            settled: known,
            since: None,
            before: 0.,
        }
    }
}

/// LRU block cache plus the reader <-> prefetch thread protocol.
struct State {
    blocks: HashMap<u64, Block>,
    /// Block indices, least recently used first.
    lru: VecDeque<u64>,
    max_cached: usize,
    /// Bytes held in `blocks`.
    ram_bytes: u64,
    /// Evicted blocks waiting to be written to disk (`None`: no disk cache).
    spill: Option<Vec<Spilled>>,
    /// Leading entries of `spill` already handed to a writer (see
    /// [`State::take_spill`]); they stay listed, and findable, until written.
    spill_taken: usize,
    /// Bumped by the reader whenever the wanted stream changes.
    generation: u64,
    /// First block of the wanted stream; `None` when no stream is wanted
    /// (never started, finished at EOF, or failed).
    target: Option<u64>,
    /// The block the stream started at (its window's lower edge).
    window_start: u64,
    /// Next block the prefetch thread will deliver for `generation`.
    next: u64,
    /// The reader's latest block inside the stream window (backpressure).
    consumer: u64,
    /// The reader's latest block anywhere (stats, disk eviction order).
    reader_block: u64,
    /// The answer that the stream of the wanted generation goes on with,
    /// where its first bytes were read from one already.
    opened: Option<Begun>,
    /// Chunks helper connections are fetching.
    claims: Vec<Claim>,
    boost: Boost,
    /// A failure that ended the stream of the given generation.
    failed: Option<(u64, String)>,
    shutdown: bool,
    /// The prefetch thread that serves the reader; one of another number was
    /// replaced and ends when its read does.
    worker: u64,
    worker_exited: bool,
    /// When a failed stream was last started again ahead of the reader.
    restarted: Option<Instant>,
    /// Helper threads still running.
    helpers_alive: usize,
    /// Fetcher threads (stream, helpers) parked in [`Shared::wait`]; the
    /// reader only wakes them when there is somebody to wake.
    fetch_waiters: usize,
    /// Recycled block buffers (see [`State::recycle`]).
    pool: Vec<Vec<u8>>,
    /// Length of the buffers worth recycling (the block size; 0: no pool).
    pool_block: usize,
    /// The disk tier, for presence checks under the state lock.
    disk: Option<Arc<DiskCache>>,
    /// Blocks in the resource (bounds the look-ahead tracking below).
    block_count: u64,
    /// The film stands still and something beside it is wanted sooner: the
    /// stream loads no further than it must.
    gives_way: bool,
    /// Whether `ahead_end` is current. Look-ahead tracking: while valid,
    /// every block in `reader_block + 1..ahead_end` is cached (RAM, pending
    /// disk write or disk) and `ahead_end` is the first one that is not, so
    /// the buffered bytes after the reader are known without a walk.
    ahead_valid: bool,
    ahead_end: u64,
}

impl State {
    fn new(max_cached: usize, disk: bool) -> Self {
        Self {
            blocks: HashMap::new(),
            lru: VecDeque::new(),
            max_cached,
            ram_bytes: 0,
            spill: disk.then(Vec::new),
            spill_taken: 0,
            generation: 0,
            target: None,
            window_start: 0,
            next: 0,
            consumer: 0,
            reader_block: 0,
            opened: None,
            claims: Vec::new(),
            boost: Boost::default(),
            failed: None,
            shutdown: false,
            worker: 0,
            worker_exited: false,
            restarted: None,
            helpers_alive: 0,
            fetch_waiters: 0,
            pool: Vec::new(),
            pool_block: 0,
            disk: None,
            block_count: 0,
            gives_way: false,
            ahead_valid: false,
            ahead_end: 0,
        }
    }

    /// Whether `idx` is cached anywhere: RAM, waiting for its disk write, or
    /// on disk.
    fn have(&self, idx: u64) -> bool {
        self.blocks.contains_key(&idx)
            || self.spilled(idx).is_some()
            || self.disk.as_ref().is_some_and(|d| d.contains(idx))
    }

    /// Keeps `buf` for reuse instead of freeing it, if it is a full block
    /// buffer and the pool has room.
    fn recycle_vec(&mut self, buf: Vec<u8>) {
        if self.pool.len() < POOL_BUFFERS
            && self.pool_block > 0
            && buf.len() == self.pool_block
            && buf.capacity() == self.pool_block
        {
            self.pool.push(buf);
        }
    }

    /// Recycles an evicted block's buffer when nothing else still holds it.
    fn recycle(&mut self, block: Block) {
        if self.pool.len() < POOL_BUFFERS {
            if let Ok(buf) = Arc::try_unwrap(block) {
                self.recycle_vec(buf);
            }
        }
    }

    /// The reader moved to block `idx`. Keeps the look-ahead tracking valid
    /// for the common step forward inside the buffered run.
    fn set_reader(&mut self, idx: u64) {
        let old = self.reader_block;
        if idx == old {
            return;
        }
        self.reader_block = idx;
        if !(idx > old && idx < self.ahead_end) {
            self.ahead_valid = false;
        }
    }

    /// Block `idx` just became cached.
    fn note_present(&mut self, idx: u64) {
        if self.ahead_valid && idx == self.ahead_end {
            self.advance_ahead();
        }
    }

    /// Block `idx` just stopped being cached anywhere.
    fn note_absent(&mut self, idx: u64) {
        if self.ahead_valid && idx > self.reader_block && idx < self.ahead_end {
            self.ahead_end = idx;
        }
    }

    fn advance_ahead(&mut self) {
        while self.ahead_end < self.block_count && self.have(self.ahead_end) {
            self.ahead_end += 1;
        }
    }

    /// The first block after the reader's that is not cached. Walks the
    /// cache only after the reader moved somewhere unexpected.
    fn first_missing(&mut self) -> u64 {
        if !self.ahead_valid {
            self.ahead_end = self.reader_block + 1;
            self.advance_ahead();
            self.ahead_valid = true;
        }
        self.ahead_end
    }

    /// Whether a failed stream may be started again by now.
    fn due_again(&self) -> bool {
        self.restarted.is_none_or(|t| t.elapsed() >= RESTART_EVERY)
    }

    /// Whether the stream last wanted ended in a failure.
    fn stream_failed(&self) -> bool {
        self.target.is_none() && matches!(self.failed, Some((g, _)) if g == self.generation)
    }

    /// Bytes cached contiguously after the reader's block (`len` bytes in
    /// blocks of `block_size`).
    fn ahead_bytes(&mut self, len: u64, block_size: u64) -> u64 {
        let first = ((self.reader_block + 1) * block_size).min(len);
        let end = (self.first_missing() * block_size).min(len);
        end.saturating_sub(first)
    }

    /// Queues a block for the disk cache without putting it in RAM (the
    /// stream's disk look-ahead).
    fn push_spill(&mut self, idx: u64, block: Block, reader: u64) {
        if let Some(spill) = &mut self.spill {
            spill.push((idx, block, reader));
            self.note_present(idx);
        }
    }

    /// Returns a cached block and marks it most recently used.
    fn get(&mut self, idx: u64) -> Option<Block> {
        let block = self.blocks.get(&idx)?.clone();
        if self.lru.back() != Some(&idx) {
            if let Some(p) = self.lru.iter().rposition(|&b| b == idx) {
                self.lru.remove(p);
            }
            self.lru.push_back(idx);
        }
        Some(block)
    }

    fn insert(&mut self, idx: u64, mut data: Vec<u8>) -> Block {
        // A short (last) block or an over-allocated body keeps no slack.
        if data.capacity() > data.len() {
            data.shrink_to_fit();
        }
        self.insert_block(idx, Arc::new(data))
    }

    fn insert_block(&mut self, idx: u64, block: Block) -> Block {
        self.ram_bytes += block.len() as u64;
        if let Some(old) = self.blocks.insert(idx, block.clone()) {
            self.ram_bytes -= old.len() as u64;
            if let Some(p) = self.lru.iter().rposition(|&b| b == idx) {
                self.lru.remove(p);
            }
            self.recycle(old);
        }
        self.lru.push_back(idx);
        while self.lru.len() > self.max_cached {
            // Already-played blocks behind the reader go first, so prefetched
            // blocks ahead of it survive; with none of those the one that is
            // needed last.
            let consumer = self.consumer;
            let played = self.lru.iter().position(|&b| b < consumer && b != idx);
            let victim = played.or_else(|| {
                let others = self.lru.iter().enumerate().filter(|(_, &b)| b != idx);
                others.max_by_key(|(_, &b)| b).map(|(i, _)| i)
            });
            if let Some(old) = self.lru.remove(victim.unwrap_or(0)) {
                if let Some(b) = self.blocks.remove(&old) {
                    self.ram_bytes -= b.len() as u64;
                    let reader = self.reader_block;
                    if let Some(spill) = &mut self.spill {
                        // Still cached until its disk write finishes.
                        spill.push((old, b, reader));
                    } else {
                        self.note_absent(old);
                        self.recycle(b);
                    }
                }
            }
        }
        self.note_present(idx);
        block
    }

    /// Evicted blocks to hand to the disk cache (after unlocking). They stay
    /// listed (and findable) until [`Shared::spill`] has written them.
    ///
    /// Only entries queued since the last call are returned (and so written
    /// once): earlier ones are already in some writer's hands, and the list
    /// is neither copied whole nor written twice.
    fn take_spill(&mut self) -> Vec<Spilled> {
        let Some(spill) = &self.spill else {
            return Vec::new();
        };
        let from = self.spill_taken.min(spill.len());
        self.spill_taken = spill.len();
        spill[from..].to_vec()
    }

    /// An evicted block still waiting for its disk write.
    fn spilled(&self, idx: u64) -> Option<Block> {
        let spill = self.spill.as_ref()?;
        spill
            .iter()
            .rev()
            .find(|(i, ..)| *i == idx)
            .map(|(_, b, _)| b.clone())
    }

    /// A cached block, also taking it back from the pending disk writes.
    fn get_or_unspill(&mut self, idx: u64) -> Option<Block> {
        if let Some(b) = self.get(idx) {
            return Some(b);
        }
        let b = self.spilled(idx)?;
        Some(self.insert_block(idx, b))
    }

    fn cancelled(&self, generation: u64) -> bool {
        self.shutdown || self.generation != generation
    }

    /// Whether `idx` lies in the active stream's window.
    fn in_window(&self, idx: u64, ahead: u64) -> bool {
        self.target.is_some() && idx >= self.window_start && idx <= self.next + ahead
    }

    /// Whether a helper of the current generation is fetching `idx`.
    fn claimed(&self, idx: u64) -> bool {
        self.claims
            .iter()
            .any(|c| c.generation == self.generation && (c.first..=c.last).contains(&idx))
    }

    fn release(&mut self, generation: u64, first: u64) {
        if let Some(p) = self
            .claims
            .iter()
            .position(|c| c.generation == generation && c.first == first)
        {
            self.claims.swap_remove(p);
        }
    }
}

/// The threads that load ahead, made when they are first needed.
#[derive(Default)]
struct Threads {
    worker: Option<JoinHandle<()>>,
    helpers: Vec<JoinHandle<()>>,
}

struct Shared {
    fetcher: Arc<Fetcher>,
    block_size: u64,
    len: u64,
    /// Blocks kept in RAM without a disk tier.
    max_cached: usize,
    /// Blocks the stream keeps ahead of the reader in RAM; 0 disables
    /// streaming.
    ahead: u64,
    /// The same once there is no disk tier (any more).
    ahead_alone: u64,
    /// Blocks the stream may run ahead of the reader in all: `ahead` plus
    /// the disk look-ahead (blocks past `ahead` go straight to disk).
    stream_ahead: u64,
    /// Helper connections next to the stream (0..=3).
    helpers: usize,
    /// Blocks one helper request fetches.
    helper_chunk: u64,
    /// Blocks between the stream's next block and the first one a helper
    /// claims (room for the stream to reach without meeting a helper).
    helper_gap: u64,
    state: Mutex<State>,
    /// Wakes the fetcher threads (stream, helpers) and timed sleeps; the
    /// reader signals it when it moved, a seek bumps the generation, and
    /// shutdown wakes everything.
    cond: Condvar,
    /// Wakes the (single) reader waiting for a block: a block arrived, a
    /// claim ended, or the stream failed or finished.
    ready: Condvar,
    /// The disk tier. It synchronises itself (and never holds its index lock
    /// across file I/O), so threads share it without a lock of ours; the
    /// `RwLock` only swaps it out on drop.
    disk: RwLock<Option<Arc<DiskCache>>>,
    disk_enabled: bool,
    downloaded: AtomicU64,
    throughput_bps: AtomicU64,
    line_bps: AtomicU64,
    /// What the film takes, bytes a second ([`HttpStatsHandle::film_takes`]).
    film_takes: AtomicU64,
    /// Reader waits on the stream, and their total length in µs.
    read_stalls: AtomicU64,
    read_stall_us: AtomicU64,
    /// The next block read is where playback goes on ([`HttpStatsHandle::reads_on`]).
    reads_on: AtomicBool,
    /// The block read last, also where the reader had it at hand.
    at: AtomicU64,
    threads: Mutex<Threads>,
    /// The generation whose stream waits for its connection now (0: none),
    /// and when that brought something last (ms since `born`).
    listening: AtomicU64,
    heard_ms: AtomicU64,
    /// It waits for an answer to its request, not for more of a body.
    asking: AtomicBool,
    born: Instant,
}

impl Shared {
    fn threads(&self) -> MutexGuard<'_, Threads> {
        self.threads.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Points the background stream at block `idx` (the reader being at
    /// block `consumer`, `idx` or just before it), spawning the thread (and
    /// any helper connections) on first use. Returns at once.
    fn start_stream(self: &Arc<Self>, idx: u64, consumer: u64) {
        self.stream_on(idx, consumer, None);
    }

    /// The same, with an answer that goes on with block `idx`.
    fn stream_on(self: &Arc<Self>, idx: u64, consumer: u64, opened: Option<Begun>) {
        let mut threads = self.threads();
        if threads.worker.is_none() {
            let shared = self.clone();
            let number = {
                let mut st = self.lock();
                st.worker += 1;
                st.worker_exited = false;
                st.worker
            };
            match std::thread::Builder::new()
                .name("veylo-http-prefetch".into())
                .spawn(move || prefetch_main(shared, number))
            {
                Ok(h) => threads.worker = Some(h),
                Err(e) => {
                    self.lock().worker_exited = true;
                    log::warn!("http: {} no prefetch thread ({e})", self.fetcher.label);
                    return;
                }
            }
            let missing = threads.helpers.len()..self.helpers;
            for i in missing {
                let shared = self.clone();
                self.lock().helpers_alive += 1;
                match std::thread::Builder::new()
                    .name(format!("veylo-http-helper-{i}"))
                    .spawn(move || helper_main(shared))
                {
                    Ok(h) => threads.helpers.push(h),
                    Err(e) => {
                        self.lock().helpers_alive -= 1;
                        log::warn!("http: {} no helper thread ({e})", self.fetcher.label);
                        break;
                    }
                }
            }
        }
        let mut st = self.lock();
        st.generation += 1;
        st.target = Some(idx);
        let unused = std::mem::replace(&mut st.opened, opened);
        // From the reader on, so its reads up to `idx` count as following
        // the stream (they let it run on).
        st.window_start = consumer.min(idx);
        st.next = idx;
        st.consumer = consumer;
        st.failed = None;
        st.claims.clear();
        st.boost = st.boost.again(Instant::now());
        drop(st);
        drop(unused);
        // A new generation: the stream and the helpers start over.
        self.cond.notify_all();
    }

    /// Starts the stream behind what there is from the reader on, where none
    /// runs. Whether something is on its way then.
    fn load_on(self: &Arc<Self>) -> bool {
        let (next, reader) = {
            let mut st = self.lock();
            if st.target.is_some() {
                return true;
            }
            st.set_reader(self.at.load(Ordering::Relaxed));
            let next = st.first_missing();
            if self.ahead == 0 || st.shutdown || next >= self.block_count() {
                return false;
            }
            if st.stream_failed() && !st.due_again() {
                return true;
            }
            st.restarted = Some(Instant::now());
            (next, st.reader_block)
        };
        self.start_stream(next, reader);
        true
    }

    fn since_born(&self) -> u64 {
        u64::try_from(self.born.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// The stream of `generation` reads from its connection from now on, or
    /// (`asking`) waits for the answer to its request.
    fn listen(&self, generation: u64, asking: bool) {
        self.heard_ms.store(self.since_born(), Ordering::Release);
        self.asking.store(asking, Ordering::Release);
        self.listening.store(generation, Ordering::Release);
    }

    /// Its connection brought something.
    fn heard(&self, generation: u64) {
        if self.listening.load(Ordering::Acquire) == generation {
            self.heard_ms.store(self.since_born(), Ordering::Release);
        }
    }

    /// It reads no more, for now.
    fn rest(&self, generation: u64) {
        let _ = self
            .listening
            .compare_exchange(generation, 0, Ordering::AcqRel, Ordering::Acquire);
    }

    /// How long the stream has been waiting for its connection in vain;
    /// `None` when it does not wait.
    fn silent_for(&self) -> Option<Duration> {
        if self.listening.load(Ordering::Acquire) == 0 {
            return None;
        }
        let heard = self.heard_ms.load(Ordering::Acquire);
        Some(Duration::from_millis(
            self.since_born().saturating_sub(heard),
        ))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Parks a fetcher thread until the reader or the stream signals
    /// [`Shared::cond`].
    fn wait<'a>(&self, mut guard: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        guard.fetch_waiters += 1;
        let mut guard = self.cond.wait(guard).unwrap_or_else(|e| e.into_inner());
        guard.fetch_waiters = guard.fetch_waiters.saturating_sub(1);
        guard
    }

    /// Parks the reader until a block arrives or the stream's fate changes.
    fn wait_ready<'a>(&self, guard: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        self.ready.wait(guard).unwrap_or_else(|e| e.into_inner())
    }

    /// Wakes everything that waits on the state (shutdown, new generation,
    /// failure).
    fn wake_all(&self) {
        self.cond.notify_all();
        self.ready.notify_all();
    }

    fn disk(&self) -> Option<Arc<DiskCache>> {
        self.disk.read().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Releases the disk tier (the reader is gone).
    fn close_disk(&self) {
        *self.disk.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// A buffer of `size` bytes for one block: a recycled one when it fits
    /// (no allocation, no zero-fill), else a fresh one.
    fn take_buf(&self, size: usize) -> Vec<u8> {
        let recycled = if size as u64 == self.block_size {
            self.lock().pool.pop()
        } else {
            None
        };
        match recycled {
            Some(mut v) => {
                v.resize(size, 0);
                v
            }
            None => vec![0u8; size],
        }
    }

    /// Blocks the stream may run ahead of the reader now: without a disk
    /// that takes them, only what fits in RAM.
    fn reach(&self, st: &State) -> u64 {
        let reach = if st.spill.is_some() {
            self.stream_ahead
        } else {
            self.ahead_alone
        };
        if st.gives_way {
            reach.min(GIVING_WAY_AHEAD)
        } else {
            reach
        }
    }

    fn block_count(&self) -> u64 {
        self.len.div_ceil(self.block_size)
    }

    /// Bytes in block `idx`.
    fn block_len(&self, idx: u64) -> u64 {
        self.block_size
            .min(self.len.saturating_sub(idx * self.block_size))
    }

    /// Whether the stream need not fetch `idx`: cached in RAM or on disk, or
    /// being fetched by a helper. Called with the state lock held.
    fn present(&self, st: &State, idx: u64) -> bool {
        st.claimed(idx) || self.cached(st, idx)
    }

    /// Whether `idx` is cached: in RAM, waiting for its disk write, or on
    /// disk. Called with the state lock held.
    fn cached(&self, st: &State, idx: u64) -> bool {
        st.have(idx)
    }

    /// Whether at least [`REOPEN_SKIP_BLOCKS`] cached blocks follow from
    /// `idx` on (or all of them up to the end).
    fn long_cached_run(&self, st: &State, idx: u64) -> bool {
        let end = (idx + REOPEN_SKIP_BLOCKS).min(self.block_count());
        idx < end && (idx..end).all(|b| self.cached(st, b))
    }

    /// Writes evicted blocks to the disk cache. Call without the state lock.
    fn spill(&self, blocks: Vec<Spilled>) {
        if blocks.is_empty() {
            return;
        }
        let mut evicted: Vec<u64> = Vec::new();
        let mut failed = false;
        if let Some(disk) = self.disk() {
            for (idx, block, consumer) in &blocks {
                // The disk evicts blocks to make room: none of them can have
                // been a pending block of this batch (those are not on disk
                // yet), but they may lie in the reader's look-ahead.
                if let Some(victim) = disk.put(*idx, block, *consumer) {
                    evicted.push(victim);
                }
            }
            failed = disk.write_failed();
        }
        let mut done: Vec<u64> = blocks.iter().map(|(i, ..)| *i).collect();
        done.sort_unstable();
        done.dedup();
        // Our references first: the pending list's may then be the last, and
        // its buffers are worth recycling.
        drop(blocks);
        // Written: no longer pending (a block evicted twice meanwhile has the
        // same bytes, so dropping every entry for it is fine).
        let mut st = self.lock();
        if let Some(pending) = st.spill.take() {
            let taken = st.spill_taken;
            let mut keep = Vec::with_capacity(pending.len());
            let mut finished = Vec::new();
            let mut finished_taken = 0usize;
            for (pos, entry) in pending.into_iter().enumerate() {
                if done.binary_search(&entry.0).is_ok() {
                    finished_taken += usize::from(pos < taken);
                    finished.push(entry);
                } else {
                    keep.push(entry);
                }
            }
            st.spill = Some(keep);
            st.spill_taken = taken - finished_taken;
            for (_, block, _) in finished {
                st.recycle(block);
            }
        }
        if failed && st.spill.is_some() {
            // Storage full, say: blocks sent past the RAM window would be
            // lost and downloaded again. The stream stays inside RAM, and
            // the storage is given back at once: others need it more (where
            // the film was left is written there too).
            log::warn!("http: disk cache cannot write; buffering in memory only");
            st.spill = None;
            st.spill_taken = 0;
            st.disk = None;
            st.max_cached = self.max_cached;
            st.ahead_valid = false;
            drop(st);
            self.close_disk();
            self.wake_all();
            return;
        }
        // What is neither in RAM nor on disk now (the disk declined it or
        // evicted it) leaves the reader's look-ahead.
        for idx in done.iter().chain(evicted.iter()) {
            if !st.have(*idx) {
                st.note_absent(*idx);
            }
        }
    }

    /// Inserts a block, then moves whatever it evicted to disk.
    fn insert_and_spill(&self, idx: u64, data: Vec<u8>) -> Block {
        let mut st = self.lock();
        let block = st.insert(idx, data);
        let spilled = st.take_spill();
        drop(st);
        self.spill(spilled);
        block
    }

    /// Block `idx` from the disk cache, promoted into RAM.
    fn disk_block(&self, idx: u64) -> Option<Block> {
        if !self.disk_enabled {
            return None;
        }
        let disk = self.disk()?;
        // A recycled buffer is long enough already: no zero-fill.
        let mut data = self.lock().pool.pop().unwrap_or_default();
        if !disk.get_into(idx, &mut data) {
            return None;
        }
        Some(self.insert_and_spill(idx, data))
    }

    /// Folds one throughput sample into the moving average.
    fn sample(&self, bytes: u64, busy: Duration) {
        if bytes == 0 {
            return;
        }
        let micros = busy.as_micros().max(1);
        let bps = u64::try_from(u128::from(bytes) * 1_000_000 / micros).unwrap_or(u64::MAX);
        let mut old = self.throughput_bps.load(Ordering::Relaxed);
        loop {
            let new = if old == 0 {
                bps
            } else {
                // EMA with alpha = 1/5.
                ((u128::from(old) * 4 + u128::from(bps)) / 5) as u64
            };
            match self.throughput_bps.compare_exchange_weak(
                old,
                new,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(cur) => old = cur,
            }
        }
    }

    /// The line was measured once more: two parts of what was known, one of this.
    fn line_brings(&self, per_sec: u64) {
        let known = match self.line_bps.load(Ordering::Relaxed) {
            0 => per_sec,
            old => (old / 3 * 2).saturating_add(per_sec / 3),
        };
        self.line_bps.store(known, Ordering::Relaxed);
    }

    fn stats(&self) -> HttpStats {
        // Contiguous buffer after the reader (RAM, pending disk writes and
        // the disk look-ahead): tracked incrementally, not walked per call.
        let mut st = self.lock();
        let prefetch_ahead_bytes = st.ahead_bytes(self.len, self.block_size);
        let next = (st.reader_block + 1).saturating_mul(self.block_size);
        let remaining_bytes = self.len.saturating_sub(next);
        let ram_cached_bytes = st.ram_bytes;
        let ram_capacity_bytes = st.max_cached as u64 * self.block_size;
        drop(st);
        let (disk_cached_bytes, disk_capacity_bytes, disk_hits) = match self.disk() {
            Some(d) => (d.used_bytes(), d.capacity_bytes(), d.hits()),
            None => (0, 0, 0),
        };
        HttpStats {
            ram_cached_bytes,
            ram_capacity_bytes,
            prefetch_ahead_bytes,
            remaining_bytes,
            disk_cached_bytes,
            disk_capacity_bytes,
            disk_hits,
            total_downloaded_bytes: self.downloaded.load(Ordering::Relaxed),
            throughput_bps: self.throughput_bps.load(Ordering::Relaxed),
            line_bps: self.line_bps.load(Ordering::Relaxed),
            http_requests: self.fetcher.requests.load(Ordering::Relaxed),
            retries: self.fetcher.retries.load(Ordering::Relaxed),
            connection_resets: self.fetcher.client_resets.load(Ordering::Relaxed),
            read_stalls: self.read_stalls.load(Ordering::Relaxed),
            read_stall_ms: self.read_stall_us.load(Ordering::Relaxed) / 1000,
            failed_requests: self.fetcher.failed_requests.load(Ordering::Relaxed),
        }
    }

    /// Waits out a backoff; false when `generation` (or the whole source)
    /// is cancelled meanwhile.
    fn sleep_unless_cancelled(&self, generation: u64, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let mut st = self.lock();
        loop {
            if st.cancelled(generation) || self.fetcher.cancelled() {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            st = self
                .cond
                .wait_timeout(st, (deadline - now).min(net::POLL))
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

/// Collects active transfer time of one connection and feeds the
/// throughput average in windows of [`METER_WINDOW`] (the rest on drop).
struct Meter<'a> {
    shared: &'a Shared,
    bytes: u64,
    busy: Duration,
}

impl<'a> Meter<'a> {
    fn new(shared: &'a Shared) -> Self {
        Self {
            shared,
            bytes: 0,
            busy: Duration::ZERO,
        }
    }

    fn add(&mut self, bytes: u64, busy: Duration) {
        self.shared.downloaded.fetch_add(bytes, Ordering::Relaxed);
        self.bytes += bytes;
        self.busy += busy;
        if self.busy >= METER_WINDOW {
            self.flush();
        }
    }

    fn flush(&mut self) {
        self.shared.sample(self.bytes, self.busy);
        self.bytes = 0;
        self.busy = Duration::ZERO;
    }
}

impl Drop for Meter<'_> {
    fn drop(&mut self) {
        self.flush();
    }
}

/// Marks the prefetch thread of this number as gone, even if it panics.
struct ExitGuard(Arc<Shared>, u64);

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        if st.worker == self.1 {
            st.worker_exited = true;
        }
        drop(st);
        self.0.wake_all();
    }
}

/// Counts a helper thread out, even if it panics.
struct HelperGuard(Arc<Shared>);

impl Drop for HelperGuard {
    fn drop(&mut self) {
        let mut st = self.0.lock();
        st.helpers_alive = st.helpers_alive.saturating_sub(1);
        drop(st);
        self.0.wake_all();
    }
}

/// Body of the prefetch thread `number`: serves stream requests until shutdown
/// or until another one takes over.
fn prefetch_main(shared: Arc<Shared>, number: u64) {
    let _exit = ExitGuard(shared.clone(), number);
    loop {
        let (generation, start) = {
            let mut st = shared.lock();
            loop {
                if st.shutdown || st.worker != number {
                    return;
                }
                if let Some(t) = st.target {
                    break (st.generation, t);
                }
                st = shared.wait(st);
            }
        };
        run_stream(&shared, generation, start);
        // Done, failed or superseded: let the next loop pick up any new target.
        let mut st = shared.lock();
        if st.generation == generation && st.target.is_some() {
            // Cancelled by nothing yet still marked wanted: stop it here so
            // the loop above does not spin.
            st.target = None;
            drop(st);
            shared.wake_all();
        }
    }
}

/// Streams blocks from `blk` on for one generation, reopening the request as
/// needed, until EOF, failure or cancellation.
fn run_stream(shared: &Shared, generation: u64, mut blk: u64) {
    let fetcher = &shared.fetcher;
    let count = shared.block_count();
    let mut retry = RetryState::default();
    let mut meter = Meter::new(shared);
    // Interruptible backoff: false when cancelled.
    let sleep = |wait: Duration| -> bool { shared.sleep_unless_cancelled(generation, wait) };
    let mut opened = {
        let mut st = shared.lock();
        let is_ours = !st.cancelled(generation);
        is_ours.then(|| st.opened.take()).flatten()
    };
    let begins = blk;
    'open: loop {
        {
            let mut st = shared.lock();
            // Skip what is already cached (or being fetched), then wait for
            // room ahead.
            loop {
                if st.cancelled(generation) {
                    return;
                }
                while blk < count && shared.present(&st, blk) {
                    blk += 1;
                }
                st.next = blk;
                if blk >= count {
                    st.target = None;
                    drop(st);
                    shared.wake_all();
                    return;
                }
                if blk <= st.consumer + shared.reach(&st) {
                    break;
                }
                st = shared.wait(st);
            }
        }
        let mut line = LineMeter::new();
        log::debug!("http: {} streaming from block {blk}", fetcher.label);
        let answer = match opened.take().filter(|_| blk == begins) {
            Some(answer) => Ok(answer),
            None => {
                shared.listen(generation, true);
                let answer = fetcher.send_range(blk * shared.block_size, None);
                shared.rest(generation);
                answer
            }
        };
        let (mut resp, span) = match answer {
            Ok(r) => r,
            Err(f) => {
                match fetcher.retry_decision("GET", f, &mut retry) {
                    Ok(None) => {}
                    Ok(Some(wait)) => {
                        if !sleep(wait) {
                            return;
                        }
                    }
                    Err(e) => return fail_stream(shared, generation, e),
                }
                continue 'open;
            }
        };
        {
            let loaded = shared.downloaded.load(Ordering::Relaxed);
            shared.lock().boost.answered(Instant::now(), loaded);
        }
        let mut delivered = 0u64;
        loop {
            let start = blk * shared.block_size;
            let size = shared.block_len(blk);
            if start + size - 1 > span.end {
                // The server sent a shorter range than asked: ask again from here.
                if delivered == 0 {
                    let f = Failure::Transient("server range ends inside a block".into());
                    match fetcher.retry_decision("GET", f, &mut retry) {
                        Ok(None) => {}
                        Ok(Some(wait)) => {
                            if !sleep(wait) {
                                return;
                            }
                        }
                        Err(e) => return fail_stream(shared, generation, e),
                    }
                }
                continue 'open;
            }
            let mut buf = shared.take_buf(size as usize);
            let t = Instant::now();
            shared.listen(generation, false);
            let read = read_full(&mut resp, &mut buf, || shared.heard(generation));
            shared.rest(generation);
            if let Err(f) = read {
                // Mid-body drop: resume from this block with a new range request.
                drop(resp);
                if shared.lock().cancelled(generation) {
                    return;
                }
                match fetcher.retry_decision("GET", f, &mut retry) {
                    Ok(None) => {}
                    Ok(Some(wait)) => {
                        if !sleep(wait) {
                            return;
                        }
                    }
                    Err(e) => return fail_stream(shared, generation, e),
                }
                continue 'open;
            }
            meter.add(size, t.elapsed());
            let loaded = shared.downloaded.load(Ordering::Relaxed);
            if let Some(per_sec) = line.came(Instant::now(), size, loaded) {
                shared.line_brings(per_sec);
            }
            delivered += 1;
            retry.succeeded();
            let mut st = shared.lock();
            if st.cancelled(generation) {
                return;
            }
            if shared.cached(&st, blk) {
                // A helper (or an earlier pass) has it: same bytes, keep
                // reading the open connection rather than reconnecting.
                st.recycle_vec(buf);
            } else if st.spill.is_some() && blk > st.consumer + shared.ahead {
                // Disk look-ahead: past the RAM window, straight to disk
                // (listed as pending, so the reader finds it meanwhile)
                // without evicting anything from RAM.
                let consumer = st.consumer;
                st.push_spill(blk, Arc::new(buf), consumer);
            } else {
                st.insert(blk, buf);
            }
            blk += 1;
            st.next = blk;
            // Only the reader can be waiting for this block.
            shared.ready.notify_one();
            let spilled = st.take_spill();
            if blk >= count {
                st.target = None;
                drop(st);
                shared.spill(spilled);
                return;
            }
            if !spilled.is_empty() {
                drop(st);
                shared.spill(spilled);
                st = shared.lock();
                if st.cancelled(generation) {
                    return;
                }
            }
            // Backpressure: stop reading the socket until the reader nears.
            while blk > st.consumer + shared.reach(&st) {
                line.rested();
                st = shared.wait(st);
                if st.cancelled(generation) {
                    return;
                }
            }
            // A long run ahead is already cached: reopening past it saves
            // more than the new request's round trip costs. Anything shorter
            // (or still in a helper's flight) is read through instead.
            if shared.long_cached_run(&st, blk) {
                continue 'open;
            }
        }
    }
}

fn fail_stream(shared: &Shared, generation: u64, e: PlayerError) {
    let mut st = shared.lock();
    if st.generation == generation {
        log::warn!("http: prefetch stopped: {e}");
        st.failed = Some((generation, e.to_string()));
        st.target = None;
        drop(st);
        shared.wake_all();
    }
}

/// Picks and claims the next chunk for a helper: [`Shared::helper_gap`]
/// blocks past the stream's next block (so the stream does not catch up with
/// it), inside the RAM window, nothing cached or claimed. Only while the
/// stream's lead is genuinely starved (under a quarter of its target).
fn claim_chunk(shared: &Shared, st: &mut State) -> Option<Claim> {
    st.target?;
    let count = shared.block_count();
    let starved = st.next.saturating_sub(st.consumer) < (shared.ahead / 4).max(1);
    if count == 0 || !starved || st.gives_way {
        st.boost.rest();
        return None;
    }
    let loaded = shared.downloaded.load(Ordering::Relaxed);
    let takes = shared.film_takes.load(Ordering::Relaxed);
    let helpers = st
        .boost
        .helpers(Instant::now(), loaded, takes, shared.helpers);
    if st.claims.len() >= helpers {
        return None;
    }
    let chunk = shared.helper_chunk;
    let limit = (st.consumer + shared.ahead).min(count - 1);
    let mut first = st.next + shared.helper_gap;
    while first <= limit && shared.present(st, first) {
        first += 1;
    }
    if first > limit {
        return None;
    }
    let mut last = first;
    while last < limit && last + 1 < first + chunk && !shared.present(st, last + 1) {
        last += 1;
    }
    let claim = Claim {
        generation: st.generation,
        first,
        last,
    };
    st.claims.push(claim);
    Some(claim)
}

/// Body of one helper connection thread.
fn helper_main(shared: Arc<Shared>) {
    let _exit = HelperGuard(shared.clone());
    let max_retries = shared.fetcher.max_retries;
    let mut tries = 0u32;
    // A generation this helper gave up on (fatal error, retries used up).
    let mut gave_up: Option<u64> = None;
    let mut meter = Meter::new(&shared);
    loop {
        let claim = {
            let mut st = shared.lock();
            loop {
                if st.shutdown {
                    return;
                }
                if gave_up != Some(st.generation) {
                    if let Some(c) = claim_chunk(&shared, &mut st) {
                        break c;
                    }
                }
                st = shared.wait(st);
            }
        };
        let result = fetch_chunk(&shared, claim, &mut meter);
        {
            let mut st = shared.lock();
            st.release(claim.generation, claim.first);
            drop(st);
            shared.wake_all();
        }
        match result {
            Ok(()) => tries = 0,
            Err(Failure::Fatal(msg)) => {
                log::debug!("http: {} helper stopped: {msg}", shared.fetcher.label);
                gave_up = Some(claim.generation);
            }
            Err(
                Failure::Transient(msg)
                | Failure::Stale(msg)
                | Failure::Connection(msg)
                | Failure::Throttled(msg, _),
            ) => {
                if tries >= max_retries {
                    log::debug!("http: {} helper stopped: {msg}", shared.fetcher.label);
                    gave_up = Some(claim.generation);
                    tries = 0;
                } else {
                    log::debug!("http: {} helper retrying: {msg}", shared.fetcher.label);
                    let wait = backoff(tries);
                    tries += 1;
                    if !shared.sleep_unless_cancelled(claim.generation, wait) {
                        tries = 0;
                    }
                }
            }
        }
    }
}

/// Fetches a claimed chunk with one bounded request, handing each block to
/// the cache as it arrives. Stops quietly when the generation is cancelled.
fn fetch_chunk(
    shared: &Shared,
    claim: Claim,
    meter: &mut Meter<'_>,
) -> std::result::Result<(), Failure> {
    let bs = shared.block_size;
    let start = claim.first * bs;
    let end = ((claim.last + 1) * bs).min(shared.len) - 1;
    let (mut resp, span) = shared.fetcher.send_range(start, Some(end))?;
    if span.whole {
        return Err(Failure::Fatal("server ignored the byte range".into()));
    }
    for blk in claim.first..=claim.last {
        if shared.lock().cancelled(claim.generation) {
            return Ok(());
        }
        let size = shared.block_len(blk);
        if blk * bs + size - 1 > span.end {
            return Err(Failure::Transient(
                "server range ends inside a block".into(),
            ));
        }
        let mut buf = shared.take_buf(size as usize);
        let t = Instant::now();
        read_full(&mut resp, &mut buf, || ())?;
        meter.add(size, t.elapsed());
        let mut st = shared.lock();
        if st.cancelled(claim.generation) {
            return Ok(());
        }
        st.insert(blk, buf);
        shared.ready.notify_one();
        let spilled = st.take_spill();
        drop(st);
        shared.spill(spilled);
    }
    Ok(())
}

/// Remote resource read through HTTP Range requests.
pub struct HttpRangeReader {
    shared: Arc<Shared>,
    label: String,
    pos: u64,
    /// The first bytes, where they are less than a block ([`GLANCE_BYTES`]).
    glance: Vec<u8>,
    /// The source is still being opened, and its stream runs from the
    /// beginning: what is looked for elsewhere (an index) leaves it there.
    opening: bool,
    /// The blocks the latest reads used (served without locking): a
    /// progressive MP4 alternates between video and audio chunks.
    current: CurrentSlots,
    /// Index of the last block read (sequential detection).
    last_block: Option<u64>,
    /// Block index right after the last fetched run (sequential detection).
    next_sequential: Option<u64>,
    readahead: u64,
    cache_hits: u64,
    /// Set once the reader has read on through a stream window (container
    /// probing is over): from then on a cache miss close to the stream is a
    /// seek and moves the stream there at once. A jump far beyond the
    /// stream's reach clears it again (see `far_probe`).
    playing: bool,
    /// Blocks read in a row since the reader jumped far away from the
    /// stream during playback (0: not probing). A probe (a Matroska `Cues`
    /// lookup, a TS binary search) reads one or two blocks and goes back, so
    /// the stream, with its TCP/TLS connection, is only moved once
    /// [`PROBE_RESTART_BLOCKS`] consecutive blocks show a real seek.
    far_probe: u8,
    /// See [`HttpConfig::silent_after`].
    silent_after: Duration,
    /// Streams given up in a row because their connection was silent, and what
    /// had been downloaded by the last time.
    silent: (u32, u64),
    /// Where a prewarmed head was found, after redirects; never logged.
    prewarmed_from: Option<Url>,
}

/// A few recently used blocks, least recently used replaced first.
struct CurrentSlots {
    slots: [Option<(u64, Block)>; CURRENT_SLOTS],
    stamps: [u64; CURRENT_SLOTS],
    tick: u64,
    active: usize,
}

impl CurrentSlots {
    /// `active` slots (1..=[`CURRENT_SLOTS`]) are used. The blocks held here
    /// are not part of the LRU cache's budget, so a tiny cache gets one
    /// slot only and never holds more than it was configured to.
    fn new(active: usize) -> Self {
        Self {
            slots: std::array::from_fn(|_| None),
            stamps: [0; CURRENT_SLOTS],
            tick: 0,
            active: active.clamp(1, CURRENT_SLOTS),
        }
    }

    fn get(&mut self, idx: u64) -> Option<Block> {
        let i = self.slots[..self.active]
            .iter()
            .position(|s| s.as_ref().is_some_and(|(k, _)| *k == idx))?;
        self.tick += 1;
        self.stamps[i] = self.tick;
        self.slots[i].as_ref().map(|(_, b)| b.clone())
    }

    fn contains(&self, idx: u64) -> bool {
        self.slots[..self.active]
            .iter()
            .any(|s| s.as_ref().is_some_and(|(k, _)| *k == idx))
    }

    fn put(&mut self, idx: u64, block: Block) {
        let active = self.active;
        let i = self.slots[..active]
            .iter()
            .position(|s| s.as_ref().is_some_and(|(k, _)| *k == idx))
            .or_else(|| self.slots[..active].iter().position(Option::is_none))
            .unwrap_or_else(|| (0..active).min_by_key(|&i| self.stamps[i]).unwrap_or(0));
        self.tick += 1;
        self.stamps[i] = self.tick;
        self.slots[i] = Some((idx, block));
    }
}

impl std::fmt::Debug for HttpRangeReader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpRangeReader")
            .field("host", &self.label)
            .field("len", &self.shared.len)
            .field("pos", &self.pos)
            .field("cached_blocks", &self.cached_blocks())
            .finish_non_exhaustive()
    }
}

/// Live [`HttpStats`] of a reader, usable after the reader itself moved
/// into a demuxer (`Box<dyn ReadSeek>`). Cheap to clone; once the reader is
/// dropped its caches are released and the figures stop changing.
#[derive(Clone)]
pub struct HttpStatsHandle {
    /// The reader in use: another one once the source was opened again.
    reader: Arc<Mutex<Arc<Shared>>>,
}

impl HttpStatsHandle {
    fn shared(&self) -> Arc<Shared> {
        self.reader
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The source was opened again: this handle and all its clones speak
    /// of `other`'s reader from now on.
    pub(crate) fn follow(&self, other: &Self) {
        let reader = other.shared();
        let mut ours = self.reader.lock().unwrap_or_else(|e| e.into_inner());
        let takes = ours.film_takes.load(Ordering::Relaxed);
        reader.film_takes.fetch_max(takes, Ordering::Relaxed);
        *ours = reader;
    }

    /// Says how many bytes of the resource a second of the film takes: a
    /// stream that alone brings much more than that gets no help.
    pub fn film_takes(&self, bytes_a_second: f64) {
        if bytes_a_second.is_finite() && bytes_a_second >= 1.0 {
            let takes = bytes_a_second as u64;
            self.shared().film_takes.store(takes, Ordering::Relaxed);
        }
    }

    pub fn stats(&self) -> HttpStats {
        self.shared().stats()
    }

    /// Length of the resource in bytes.
    pub fn content_length(&self) -> u64 {
        self.shared().len
    }

    /// Where the requests go now (the final URL after redirects); never log it.
    pub(crate) fn led_to(&self) -> Url {
        self.shared().fetcher.url()
    }

    /// Says that the reader reads on from where it is now (the demuxer's seek is done or the
    /// source is open, its probes are behind it): the stream moves there with the next read,
    /// instead of a bounded request first and the stream only once the reads prove sequential.
    /// Saves a round trip and a block per jump, and starts it where all that is read at first
    /// came with the opening.
    pub fn reads_on(&self) {
        self.shared().reads_on.store(true, Ordering::Relaxed);
    }

    /// Loads what follows the reader's place although it reads nothing now: whoever waits for a
    /// reserve, with all of its queues full, else waits for nobody. Whether something is on its
    /// way.
    pub fn load_on(&self) -> bool {
        self.shared().load_on()
    }

    /// Whether anything is being loaded ahead of the reader.
    pub fn loading(&self) -> bool {
        self.shared().lock().target.is_some()
    }

    /// The most bytes the background stream keeps ahead of the reader (RAM
    /// look-ahead plus disk look-ahead); 0 when no stream runs.
    pub fn stream_lead_capacity_bytes(&self) -> u64 {
        let reader = self.shared();
        reader.stream_ahead.saturating_mul(reader.block_size)
    }
}

impl std::fmt::Debug for HttpStatsHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpStatsHandle")
            .field("host", &self.shared().fetcher.label)
            .finish_non_exhaustive()
    }
}

/// Builds the client and request state for `url`; never logs it.
fn new_fetcher(url: &str, config: &HttpConfig) -> Result<Fetcher> {
    let parsed = Url::parse(url).map_err(|e| PlayerError::Network(format!("invalid URL: {e}")))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(PlayerError::Network(format!(
            "unsupported URL scheme {:?}",
            parsed.scheme()
        )));
    }
    let label = host_label(&parsed);
    let spec = ClientSpec {
        timeout: config.timeout,
        headers: net::build_headers(&config.headers)?,
        loopback: veylo_http::is_here(&parsed),
    };
    // Surfaces a client that cannot be built at open time.
    let (_, generation) = shared_client(spec.loopback, spec.timeout);
    // (Held to the rule of a redirect, which it was.)
    let start = config
        .start_at
        .as_deref()
        .and_then(|at| Url::parse(at).ok());
    let start = start.filter(|at| veylo_http::may_lead(&parsed, at));
    Ok(Fetcher {
        spec,
        client_gen: AtomicU64::new(generation),
        client_resets: AtomicU64::new(0),
        url: Mutex::new(start.unwrap_or_else(|| parsed.clone())),
        origin: parsed,
        label,
        max_retries: config.max_retries,
        cancel: config.cancel.clone(),
        unanswered: net::Unanswered::default(),
        cookies: Cookies::default(),
        given_up: AtomicBool::new(false),
        len: AtomicU64::new(0),
        resets: true,
        requests: AtomicU64::new(0),
        retries: AtomicU64::new(0),
        failed_requests: AtomicU64::new(0),
    })
}

/// A head fetched by [`prewarm_head`], waiting for [`HttpRangeReader::open`].
#[derive(Debug, Clone)]
struct Prewarmed {
    /// Resource length from `Content-Range`.
    total_len: u64,
    /// The resource from its byte 0 on, in blocks that a reader takes over
    /// as they are.
    blocks: Vec<Vec<u8>>,
    /// Where the redirects ended (see [`HttpRangeReader::final_url`]); never logged.
    final_url: Url,
    /// What was set on the way there.
    cookies: Cookies,
    stored_at: Instant,
}

impl Prewarmed {
    fn bytes(&self) -> usize {
        self.blocks.iter().map(Vec::len).sum()
    }
}

/// (URL, hash of the normalised headers): a head is only reused for the
/// same request. Held in memory only; never logged.
type PrewarmKey = (String, u64);

fn prewarm_key(url: &str, headers: &[(String, String)]) -> PrewarmKey {
    let mut pairs: Vec<(String, &str)> = headers
        .iter()
        .map(|(n, v)| (n.trim().to_ascii_lowercase(), v.trim()))
        .collect();
    pairs.sort();
    let mut h = std::collections::hash_map::DefaultHasher::new();
    pairs.hash(&mut h);
    (url.trim().to_string(), h.finish())
}

/// Bounded LRU/TTL cache of prewarmed heads, oldest first.
struct PrewarmCache {
    entries: VecDeque<(PrewarmKey, Prewarmed)>,
    max_entries: usize,
    max_bytes: usize,
    ttl: Duration,
}

impl PrewarmCache {
    const fn new(max_entries: usize, max_bytes: usize, ttl: Duration) -> Self {
        Self {
            entries: VecDeque::new(),
            max_entries,
            max_bytes,
            ttl,
        }
    }

    fn bytes(&self) -> usize {
        self.entries.iter().map(|(_, e)| e.bytes()).sum()
    }

    /// Drops entries older than the TTL.
    fn purge(&mut self, now: Instant) {
        let ttl = self.ttl;
        self.entries
            .retain(|(_, e)| now.saturating_duration_since(e.stored_at) < ttl);
    }

    /// Stores (or replaces) `key`, evicting the oldest entries over the
    /// limits. A head larger than the whole cache is not kept.
    fn insert(&mut self, key: PrewarmKey, entry: Prewarmed, now: Instant) {
        self.purge(now);
        self.entries.retain(|(k, _)| *k != key);
        if entry.bytes() == 0 || entry.bytes() > self.max_bytes || self.max_entries == 0 {
            return;
        }
        self.entries.push_back((key, entry));
        while self.entries.len() > self.max_entries || self.bytes() > self.max_bytes {
            self.entries.pop_front();
        }
    }

    /// Removes and returns a fresh entry for `key`.
    fn take(&mut self, key: &PrewarmKey, now: Instant) -> Option<Prewarmed> {
        self.purge(now);
        let p = self.entries.iter().position(|(k, _)| k == key)?;
        self.entries.remove(p).map(|(_, e)| e)
    }
}

static PREWARM_CACHE: Mutex<PrewarmCache> = Mutex::new(PrewarmCache::new(
    PREWARM_MAX_ENTRIES,
    PREWARM_MAX_BYTES,
    PREWARM_TTL,
));

fn prewarm_cache() -> MutexGuard<'static, PrewarmCache> {
    PREWARM_CACHE.lock().unwrap_or_else(|e| e.into_inner())
}

/// Downloads the first `bytes` bytes of `url` (fewer if it is shorter) with
/// one bounded request, e.g. to warm the next episode's connection and CDN
/// edge before it plays, and says how many came. The head is kept in memory
/// for a while (see [`PREWARM_TTL`]), and an [`HttpRangeReader::open`] of the
/// same URL with the same headers starts from it without the open probe. Same
/// privacy rules as [`HttpRangeReader`].
pub fn prewarm_head(url: &str, config: &HttpConfig, bytes: u64) -> Result<u64> {
    let fetcher = new_fetcher(url, config)?;
    if bytes == 0 {
        return Ok(0);
    }
    let block = config.block_size.max(MIN_BLOCK_SIZE) as u64;
    let mut sleep = |d: Duration| fetcher.sleep(d);
    let (blocks, total, ranged) = fetcher.with_retries("GET", &mut sleep, |f| {
        let (mut resp, span) = f.send_range(0, Some(bytes - 1))?;
        let mut left = span.end.min(bytes - 1).saturating_add(1);
        let mut blocks = Vec::new();
        while left > 0 {
            let size = left.min(block);
            blocks.push(read_body(&mut resp, size)?);
            left -= size;
        }
        Ok((blocks, span.total, !span.whole))
    })?;
    let came = blocks.iter().map(|b| b.len() as u64).sum();
    // Only a ranged reply with a stated total can stand in for the probe.
    if let Some(total_len) = total.filter(|t| ranged && came <= *t) {
        let head = Prewarmed {
            total_len,
            blocks,
            final_url: fetcher.url(),
            cookies: fetcher.cookies.clone(),
            stored_at: Instant::now(),
        };
        prewarm_cache().insert(prewarm_key(url, &config.headers), head, Instant::now());
        forget_later();
    }
    Ok(came)
}

/// Sees to it that a head nobody opens goes once its time is up.
fn forget_later() {
    let thread = std::thread::Builder::new().name("veylo-http-forget".into());
    let _ = thread.spawn(|| {
        std::thread::sleep(PREWARM_TTL + Duration::from_secs(1));
        prewarm_cache().purge(Instant::now());
    });
}

/// An opened HTTP source: ranged when the server supports byte ranges,
/// else read front to back.
pub(crate) enum HttpSource {
    Ranged(Box<HttpRangeReader>),
    /// The server ignores byte ranges (or hides the length): see
    /// [`SequentialHttpReader`].
    Sequential(SequentialHttpReader),
}

/// Opens `url` as an [`HttpRangeReader`] when the server supports byte
/// ranges, else as a [`SequentialHttpReader`] that streams the response the
/// probe already started (no second request). Errors are real failures
/// (unreachable, refused, 4xx): there is nothing to fall back to.
pub(crate) fn open_http_source(url: &str, config: HttpConfig) -> Result<HttpSource> {
    match HttpRangeReader::open_inner(url, config)? {
        Opened::Ranged(r) => Ok(HttpSource::Ranged(r)),
        Opened::Sequential(r) => Ok(HttpSource::Sequential(r)),
    }
}

/// What [`HttpRangeReader::open_inner`] opened.
enum Opened {
    Ranged(Box<HttpRangeReader>),
    Sequential(SequentialHttpReader),
}

impl HttpRangeReader {
    /// Opens `url` with ONE ranged `GET` of its first block(s) (up to
    /// 512 KiB): the reply states the size, confirms byte-range support and
    /// leaves those blocks cached for the container header. A server
    /// without byte ranges is an error here (see [`open_http_source`] for a
    /// fallback).
    pub fn open(url: &str, config: HttpConfig) -> Result<Self> {
        match Self::open_inner(url, config)? {
            Opened::Ranged(r) => Ok(*r),
            Opened::Sequential(r) => Err(PlayerError::Network(format!(
                "{}: server does not support byte ranges",
                r.label()
            ))),
        }
    }

    fn open_inner(url: &str, config: HttpConfig) -> Result<Opened> {
        let mut fetcher = new_fetcher(url, &config)?;
        let key = prewarm_key(url, &config.headers);
        let prewarmed = prewarm_cache().take(&key, Instant::now());
        if let Some(p) = &prewarmed {
            fetcher.cookies = p.cookies.clone();
        }
        let fetcher = Arc::new(fetcher);
        let label = fetcher.label.clone();
        let block_size = config.block_size.max(MIN_BLOCK_SIZE) as u64;
        let max_cached = config.max_cached_blocks.max(2);
        let goes_on = config.goes_on && max_cached >= 4;
        // (What goes on comes as it is read: its first block is enough to
        // begin with. A film that is gone on with elsewhere only needs to
        // know where: its first answer ends soon, and the connection is there
        // for what follows.)
        let probe_bytes = match goes_on || config.stream.start_secs > 0.0 {
            true => FIRST_BYTES,
            false => PROBE_BYTES,
        };
        let probe_blocks = (probe_bytes / block_size).clamp(1, 2);
        let resumes = !goes_on && config.stream.start_secs > 0.0;
        let first_bytes = match resumes && fetcher.names(&["mkv", "mk3d", "webm"]) {
            true => GLANCE_BYTES.min(block_size),
            false => probe_blocks * block_size,
        };
        let from_prewarm = prewarmed.is_some();
        let mut prewarmed_from = None;
        let mut begun = None;
        let probe_started = Instant::now();
        let (len, first) = match prewarmed {
            Some(p) => {
                prewarmed_from = Some(p.final_url);
                log::debug!("http: {label} opening from a prewarmed head");
                let same = |b: &Vec<u8>| b.len() as u64 == block_size;
                let blocks = match p.blocks.split_last() {
                    Some((last, all))
                        if all.iter().all(same) && last.len() as u64 <= block_size =>
                    {
                        p.blocks
                    }
                    // (Loaded for a reader of other blocks.)
                    _ => {
                        let whole = p.blocks.concat();
                        whole
                            .chunks(block_size as usize)
                            .map(<[u8]>::to_vec)
                            .collect()
                    }
                };
                (p.total_len, blocks)
            }
            None => {
                let probe_fetcher = Arc::clone(&fetcher);
                let give_up = || {
                    let e = fetcher.silent()?;
                    fetcher.given_up.store(true, Ordering::Release);
                    Some(e)
                };
                // (A film's index may stand at its end: then a second
                // connection is needed at once.)
                if goes_on && fetcher.names(&["mkv", "mk3d", "webm", "mp4", "m4v", "mov"]) {
                    fetcher.ready_another();
                }
                let job = move || probe(&probe_fetcher, first_bytes, goes_on);
                let probed =
                    net::interruptible_until(config.cancel.as_ref(), &label, give_up, job)?;
                match probed {
                    Probed::Ranged(len, first, rest) => {
                        begun = rest;
                        let blocks = first.chunks(block_size as usize).map(<[u8]>::to_vec);
                        (len, blocks.collect())
                    }
                    Probed::NoRanges(resp) => {
                        log::info!("http: {label} has no byte ranges; reading it front to back");
                        let memory = max_cached.saturating_mul(block_size as usize);
                        let timeout = config.timeout;
                        return SequentialHttpReader::start(fetcher, resp, timeout, memory)
                            .map(Opened::Sequential);
                    }
                }
            }
        };
        let probe_time = probe_started.elapsed();
        let ahead = if max_cached >= 32 {
            (max_cached as u64 * 3 / 4).min(MAX_PREFETCH_BLOCKS)
        } else if max_cached >= 4 {
            (max_cached as u64 / 2).min(MAX_PREFETCH_BLOCKS)
        } else {
            0
        };
        let disk = if config.disk_cache_bytes > 0 {
            // An explicit directory is used as given (tests pass isolated
            // ones); the default tries the on-disk user cache first.
            let opened = match &config.disk_cache_dir {
                Some(dir) => DiskCache::fitting(dir, block_size as usize, config.disk_cache_bytes),
                None => DiskCache::in_default_dir(block_size as usize, config.disk_cache_bytes),
            };
            match opened {
                Ok(d) => Some(Arc::new(d)),
                Err(e) => {
                    log::warn!("http: {label} no disk cache ({})", e.kind());
                    None
                }
            }
        } else {
            None
        };
        let helpers = if ahead > 0 {
            config
                .parallel_connections
                .clamp(1, MAX_PARALLEL_CONNECTIONS)
                - 1
        } else {
            0
        };
        let disk_enabled = disk.is_some();
        // Stream past the RAM window onto disk: half the ring (the other half
        // keeps played media for seeking back), at most 64 MiB of 256 KiB
        // blocks more than memory alone would hold, and never so much that
        // blocks ahead of the reader (the look-ahead plus RAM-window blocks
        // promoted from disk) fill the ring.
        let in_memory = ahead;
        let (in_ram, ahead) = match &disk {
            // (With a ring, memory is but the way to it: what lies further on
            // goes there at once, and what was played is there too.)
            Some(_) if max_cached > RAM_BESIDE_DISK => {
                (RAM_BESIDE_DISK, ahead.min(RAM_BESIDE_DISK as u64 * 3 / 4))
            }
            _ => (max_cached, ahead),
        };
        let disk_ahead = match &disk {
            Some(d) if ahead > 0 => {
                let slots = d.slots() as u64;
                (slots / 2)
                    .min(slots.saturating_sub(ahead))
                    .min(MAX_DISK_AHEAD_BLOCKS + in_memory - ahead)
            }
            _ => 0,
        };
        let mut state = State::new(in_ram, disk_enabled);
        state.pool_block = block_size as usize;
        state.disk = disk.clone();
        state.block_count = len.div_ceil(block_size);
        let mut next_sequential = None;
        let first_len = first.iter().map(|b| b.len() as u64).sum::<u64>();
        // Cache every whole block of the probe (a short last block only at
        // the end of the resource).
        // A prewarmed head may be long: what memory has no room for goes to
        // the disk, and without one half of memory is all of it.
        let seed_limit = match from_prewarm && disk.is_none() {
            true => (max_cached as u64 / 2).max(probe_blocks),
            false => u64::MAX,
        };
        let mut cached = 0u64;
        let mut glance = Vec::new();
        for (idx, block) in (0u64..).zip(first) {
            let want = block_size.min(len.saturating_sub(idx * block_size));
            if idx == 0 && (block.len() as u64) < want {
                glance = block;
                break;
            }
            if idx >= seed_limit || block.len() as u64 != want {
                break;
            }
            if disk.is_some() && idx >= ahead.max(probe_blocks) {
                state.push_spill(idx, Arc::new(block), 0);
            } else {
                state.insert(idx, block);
            }
            cached += 1;
        }
        let spilled = state.take_spill();
        if cached > 0 {
            next_sequential = Some(cached);
        }
        fetcher.len.store(len, Ordering::Relaxed);
        let shared = Arc::new(Shared {
            fetcher,
            block_size,
            len,
            max_cached,
            ahead,
            ahead_alone: in_memory,
            stream_ahead: ahead + disk_ahead,
            helpers,
            helper_chunk: (ahead / 4).clamp(1, MAX_HELPER_CHUNK),
            helper_gap: (ahead / 2).clamp(1, MAX_HELPER_GAP),
            state: Mutex::new(state),
            cond: Condvar::new(),
            ready: Condvar::new(),
            disk: RwLock::new(disk),
            disk_enabled,
            downloaded: AtomicU64::new(0),
            throughput_bps: AtomicU64::new(0),
            line_bps: AtomicU64::new(0),
            film_takes: AtomicU64::new(0),
            read_stalls: AtomicU64::new(0),
            read_stall_us: AtomicU64::new(0),
            reads_on: AtomicBool::new(false),
            at: AtomicU64::new(0),
            threads: Mutex::default(),
            listening: AtomicU64::new(0),
            heard_ms: AtomicU64::new(0),
            asking: AtomicBool::new(false),
            born: Instant::now(),
        });
        shared.spill(spilled);
        // Prewarmed bytes were downloaded earlier, by another request.
        if first_len > 0 && !from_prewarm {
            shared.downloaded.fetch_add(first_len, Ordering::Relaxed);
            shared.sample(first_len, probe_time);
        }
        let reader = Self {
            shared,
            label,
            pos: 0,
            glance,
            opening: false,
            current: CurrentSlots::new(in_ram / 2),
            last_block: None,
            next_sequential,
            readahead: 1,
            cache_hits: 0,
            playing: false,
            far_probe: 0,
            silent_after: config.silent_after,
            silent: (0, 0),
            prewarmed_from,
        };
        let mut reader = reader;
        if let Some(rest) = begun.filter(|_| cached == probe_blocks && ahead > 0) {
            reader.opening = true;
            reader.shared.stream_on(cached, 0, Some(rest));
        }
        log::info!(
            "http: streaming {} bytes from {} ({} requests to open)",
            reader.shared.len,
            reader.label,
            reader.http_requests()
        );
        Ok(Opened::Ranged(Box::new(reader)))
    }

    /// Total size of the resource in bytes.
    pub fn content_length(&self) -> u64 {
        self.shared.len
    }

    /// Block lookups served from the cache.
    pub fn cache_hits(&self) -> u64 {
        self.cache_hits
    }

    /// HTTP requests sent so far (including the probe, retries and the
    /// background stream).
    pub fn http_requests(&self) -> u64 {
        self.shared.fetcher.requests.load(Ordering::Relaxed)
    }

    /// `host[:port]` of the source, safe to show or log.
    pub fn label(&self) -> &str {
        &self.label
    }

    /// Where the resource was found (the final URL after redirects); never log it.
    pub(crate) fn final_url(&self) -> Url {
        let fetcher = &self.shared.fetcher;
        let url = fetcher.url();
        match &self.prewarmed_from {
            // Read from the prewarmed head alone: no request of this reader
            // has met the redirects.
            Some(found) if url == fetcher.origin => found.clone(),
            _ => url,
        }
    }

    /// What its servers have set so far.
    pub(crate) fn cookies(&self) -> Cookies {
        self.shared.fetcher.cookies.clone()
    }

    /// Blocks currently held in the cache.
    pub fn cached_blocks(&self) -> usize {
        self.shared.lock().blocks.len()
    }

    /// Forgets a failure that stopped the background stream and drops pooled
    /// connections, so the next read retries on fresh connections (e.g.
    /// after the network came back). Reads after a failure retry anyway;
    /// this also clears an error not yet reported to a read.
    pub fn clear_failed(&self) {
        let mut st = self.shared.lock();
        st.failed = None;
        drop(st);
        self.shared.wake_all();
        self.shared.fetcher.reset_client();
    }

    /// Blocks the background stream keeps ahead of the reader (0: no stream).
    pub fn prefetch_ahead(&self) -> u64 {
        self.shared.ahead
    }

    /// Current network and cache figures.
    pub fn stats(&self) -> HttpStats {
        self.shared.stats()
    }

    /// A handle that keeps reporting [`HttpStats`] after the reader moved
    /// into a demuxer.
    pub fn stats_handle(&self) -> HttpStatsHandle {
        HttpStatsHandle {
            reader: Arc::new(Mutex::new(self.shared.clone())),
        }
    }

    /// The block holding byte `idx * block_size`, from the cache, the disk
    /// cache, the background stream, or a bounded request (fetching up to
    /// block `last`).
    fn block(&mut self, idx: u64, last: u64) -> io::Result<Block> {
        self.shared.at.store(idx, Ordering::Relaxed);
        let landing = self.shared.reads_on.load(Ordering::Relaxed)
            && self.shared.reads_on.swap(false, Ordering::Relaxed);
        if landing {
            self.opening = false;
        } else {
            if let Some(b) = self.current.get(idx) {
                self.cache_hits += 1;
                return Ok(b);
            }
        }
        if self.silent_too_long() {
            self.replace_silent_stream();
        }
        let sequential = landing
            || idx > 0 && self.last_block == Some(idx - 1)
            || self.next_sequential == Some(idx);
        let ahead = self.shared.ahead;
        let (cached, in_window, stream_next, streaming) = {
            let mut st = self.shared.lock();
            st.set_reader(idx);
            if landing && idx < st.window_start && st.first_missing() >= st.next {
                // Before where the stream began, with all in between here: it
                // already brings what follows.
                st.window_start = idx;
            }
            // (What the stream brings much later is asked for by itself.)
            // While the film is opened its index is looked for far from where
            // the stream is: that stays where the film begins.
            let aside = self.opening && idx > st.next + REOPEN_SKIP_BLOCKS && !st.have(idx);
            let long = aside || self.long_wait(&st, idx);
            let in_window = st.in_window(idx, ahead) && !long;
            // Still to come from the stream or a helper connection.
            let upcoming = idx >= st.next || st.claimed(idx);
            let cached = st.get_or_unspill(idx);
            let here = cached.is_some() || st.have(idx);
            let far = long || idx.abs_diff(st.consumer) > ahead;
            if in_window && (upcoming || !far || here) {
                if st.consumer != idx {
                    // The reader moved inside the stream: let it run ahead
                    // (if it is parked waiting for room).
                    st.consumer = idx;
                    if st.fetch_waiters > 0 {
                        self.shared.cond.notify_all();
                    }
                }
                if idx >= st.window_start + PLAYING_AFTER_BLOCKS {
                    self.playing = true;
                }
                self.far_probe = 0;
            } else if landing {
                self.far_probe = 0;
            } else if self.opening {
                self.far_probe = match sequential {
                    true => self.far_probe.saturating_add(1),
                    false => 1,
                };
                // So much in a row is no index any more.
                self.opening = self.far_probe < OPENING_LOOKS;
            } else if self.playing && far && !here {
                // A miss far beyond the stream's reach: a container probe or
                // a seek. Serve it with bounded requests first, and move the
                // stream only once the reads turn out to be sequential
                // there, so a probe does not cost the playback connection.
                self.playing = false;
                self.far_probe = 1;
            } else if self.far_probe > 0 {
                self.far_probe = if sequential {
                    self.far_probe.saturating_add(1)
                } else {
                    1
                };
            }
            let probing = self.far_probe > 0 && self.far_probe < PROBE_RESTART_BLOCKS
                || self.opening && !in_window;
            let streaming = ahead > 0 && (sequential || self.playing) && !probing;
            // Reading on through cached blocks outside any stream: start it
            // at the next missing block now, so its round trip overlaps the
            // decoding of what is cached instead of stalling there.
            // After a stream that failed (a short outage), that is wherever
            // the buffer ends: starting only there would drain it first. The
            // same where playback begins or goes on in what is cached: the
            // engine waits for what follows it, which nobody else asks for.
            let stream_next = if cached.is_none() || in_window || !streaming {
                None
            } else if st.stream_failed() {
                st.due_again().then(|| st.first_missing())
            } else if landing {
                Some(st.first_missing())
            } else {
                (!self.shared.present(&st, idx + 1)).then_some(idx + 1)
            }
            .filter(|&b| b < self.shared.block_count());
            let spilled = st.take_spill();
            drop(st);
            self.shared.spill(spilled);
            (
                cached,
                in_window.then_some(upcoming),
                stream_next,
                streaming,
            )
        };
        let block = match cached {
            Some(b) => {
                self.cache_hits += 1;
                if let Some(next) = stream_next {
                    self.shared.lock().restarted = Some(Instant::now());
                    self.shared.start_stream(next, idx);
                }
                b
            }
            None => match self.shared.disk_block(idx) {
                Some(b) => {
                    // Reading on through the disk cache: get the stream going
                    // so it is ready where the disk copy ends.
                    if in_window.is_none() && streaming {
                        self.shared.start_stream(idx + 1, idx);
                    }
                    b
                }
                None => {
                    // In the stream's window and not yet delivered: wait for
                    // it. Sequential reading elsewhere, or any miss once
                    // playback runs (a seek): move the stream here, so ONE
                    // request serves this block and all that follow.
                    // Anything else (container probes): one bounded request.
                    let wait = match in_window {
                        Some(true) => true,
                        _ if streaming => {
                            self.shared.start_stream(idx, idx);
                            true
                        }
                        _ => false,
                    };
                    let streamed = if wait { self.wait_for(idx)? } else { None };
                    match streamed {
                        Some(b) => b,
                        // The stream may have put it on disk meanwhile.
                        None => match self.shared.disk_block(idx) {
                            Some(b) => b,
                            None => self.fetch_aside(idx, last).map_err(io::Error::other)?,
                        },
                    }
                }
            },
        };
        self.last_block = Some(idx);
        self.current.put(idx, block.clone());
        Ok(block)
    }

    /// Whether the running stream has so much left before block `idx` that a new request there
    /// is faster ([`REOPEN_AFTER_SECS`]).
    fn long_wait(&self, st: &State, idx: u64) -> bool {
        let before = idx.saturating_sub(st.next);
        if before <= REOPEN_SKIP_BLOCKS || st.target.is_none() || st.claimed(idx) || st.have(idx) {
            return false;
        }
        // (How fast what the system took in meanwhile is read says nothing
        // of the line: that counts only until the line is known.)
        let per_sec = match self.shared.line_bps.load(Ordering::Relaxed) {
            0 => self.shared.throughput_bps.load(Ordering::Relaxed),
            line => line,
        };
        (before * self.shared.block_size) as f64 > per_sec as f64 * REOPEN_AFTER_SECS
    }

    /// Whether block `idx` can be served right now without waiting for the
    /// network or the disk: it is one of the reader's current blocks, in the
    /// RAM cache, or only waiting for its disk write.
    fn try_block(&mut self, idx: u64) -> bool {
        if self.current.contains(idx) {
            return true;
        }
        let st = self.shared.lock();
        st.blocks.contains_key(&idx) || st.spilled(idx).is_some()
    }

    /// Whether the stream's connection has been silent for longer than one
    /// may be ([`HttpConfig::silent_after`]).
    fn silent_too_long(&self) -> bool {
        let Some(silent) = self.shared.silent_for() else {
            return false;
        };
        let (vain, by_then) = self.silent;
        let vain = if self.shared.downloaded.load(Ordering::Relaxed) == by_then {
            vain.min(6)
        } else {
            0
        };
        // (A server may think for a while before it answers.)
        let asking = u32::from(self.shared.asking.load(Ordering::Acquire));
        silent >= self.silent_after * (1 << (vain + asking))
    }

    /// Goes on with the stream on another connection and another thread; the
    /// ones it had are left to their read, which ends some day.
    fn replace_silent_stream(&mut self) {
        let (wanted, next, consumer) = {
            let st = self.shared.lock();
            (st.target.is_some(), st.next, st.consumer)
        };
        let silent = self.shared.silent_for().unwrap_or_default();
        if !wanted {
            return;
        }
        let got = self.shared.downloaded.load(Ordering::Relaxed);
        let vain = if got == self.silent.1 {
            self.silent.0 + 1
        } else {
            1
        };
        self.silent = (vain, got);
        log::info!(
            "http: {} silent for {:.1} s at block {next}: another connection",
            self.label,
            silent.as_secs_f64()
        );
        self.shared.listening.store(0, Ordering::Release);
        self.shared.fetcher.retries.fetch_add(1, Ordering::Relaxed);
        // The others of the pool are as dead as this one.
        self.shared.fetcher.reset_client();
        self.shared.threads().worker = None;
        self.shared.start_stream(next, consumer);
    }

    /// Block `idx` from the stream or a helper; see [`Self::wait_stream`].
    fn wait_for(&mut self, idx: u64) -> io::Result<Option<Block>> {
        loop {
            match self.wait_stream(idx)? {
                Waited::Here(block) => return Ok(Some(block)),
                Waited::Gone => return Ok(None),
                Waited::Silent => self.replace_silent_stream(),
            }
        }
    }

    /// Waits for the stream (or a helper) to deliver block `idx`.
    fn wait_stream(&self, idx: u64) -> io::Result<Waited> {
        // Declared before the lock guard, so it records after the unlock.
        let mut stall = StallTimer {
            shared: &self.shared,
            since: None,
        };
        let mut st = self.shared.lock();
        let generation = st.generation;
        loop {
            if let Some(b) = st.get_or_unspill(idx) {
                return Ok(Waited::Here(b));
            }
            if let Some((g, msg)) = &st.failed {
                if *g == generation {
                    let msg = msg.clone();
                    st.failed = None;
                    return Err(io::Error::other(PlayerError::Network(msg)));
                }
            }
            if self.shared.fetcher.cancelled() {
                return Err(io::Error::other(net::cancelled(&self.label)));
            }
            if st.shutdown
                || st.generation != generation
                || st.worker == 0
                || st.worker_exited
                || !(st.claimed(idx) || st.target.is_some() && st.next <= idx)
            {
                return Ok(Waited::Gone);
            }
            if self.silent_too_long() {
                return Ok(Waited::Silent);
            }
            let since = *stall.since.get_or_insert_with(Instant::now);
            if let Some(e) = self.gives_way(since) {
                return Err(io::Error::other(e));
            }
            if since.elapsed() >= self.silent_after && st.claimed(idx) {
                // The connection of its helper is silent: no more waiting
                // for that one.
                st.claims.retain(|c| !(c.first..=c.last).contains(&idx));
                continue;
            }
            st = if self.shared.fetcher.cancel.is_some() {
                // Wakes up now and then to look at the cancel token.
                self.shared
                    .ready
                    .wait_timeout(st, net::POLL)
                    .unwrap_or_else(|e| e.into_inner())
                    .0
            } else {
                self.shared.wait_ready(st)
            };
        }
    }

    /// The error a wait for data that began at `since` ends with when a
    /// command waits for this thread, or the server never answered an open.
    /// Nothing is lost: the block still arrives, for a later read.
    fn gives_way(&self, since: Instant) -> Option<PlayerError> {
        let fetcher = &self.shared.fetcher;
        if fetcher.cancel.as_ref().is_some_and(|c| c.gives_way(since)) {
            return Some(PlayerError::Network(format!(
                "{}: read interrupted",
                self.label
            )));
        }
        fetcher.silent()
    }

    /// [`Self::fetch_from`]. A server may give everybody a single connection: then the stream that
    /// runs while the source is opened makes way for its index.
    fn fetch_aside(&mut self, first: u64, last: u64) -> Result<Block> {
        let began = Instant::now();
        let fetched = self.fetch_from(first, last);
        // (One that says nothing at all is not asked for as long again.)
        let refused = fetched.is_err() && began.elapsed() < REFUSED_WITHIN;
        if !(refused && self.opening) || self.shared.fetcher.cancelled() {
            return fetched;
        }
        log::info!(
            "http: {} nothing beside the stream: one after the other",
            self.label
        );
        self.opening = false;
        {
            let mut st = self.shared.lock();
            st.generation += 1;
            st.target = None;
            st.claims.clear();
        }
        self.shared.wake_all();
        // (Its connection goes once the block it is at has come.)
        self.shared.fetcher.sleep(STREAM_GOES);
        self.fetch_from(first, last)
    }

    /// Fetches block `first` (not cached), plus following uncached blocks up
    /// to `last` or the read-ahead run, in one bounded request on the calling
    /// thread. Returns block `first`. The body is read straight into one
    /// buffer per block (recycled ones where possible), so a long run never
    /// exists twice in RAM.
    fn fetch_from(&mut self, first: u64, last: u64) -> Result<Block> {
        if self.next_sequential == Some(first) {
            self.readahead = (self.readahead * 2).min(MAX_READAHEAD_BLOCKS);
        } else {
            self.readahead = 1;
        }
        let shared = self.shared.clone();
        let (max_cached, streaming) = {
            let st = shared.lock();
            (st.max_cached as u64, st.target.is_some())
        };
        let cap = (max_cached / 2).max(1);
        let count = shared.block_count();
        let mut end_block = last.max(first + self.readahead - 1);
        if first + TAIL_FETCH_BLOCKS >= count && (!streaming || self.opening) {
            // Open-time probe near the end (moov-at-end MP4, MKV Cues, TS
            // tail scan): the rest comes along in this one request. Not
            // while the film plays: a probe then is a side trip, and must not
            // push the playback window out of the cache.
            end_block = count.saturating_sub(1);
        }
        end_block = end_block.min(first + cap - 1).min(count.saturating_sub(1));
        // Stop the run at the first block we already have.
        {
            let st = shared.lock();
            if let Some(cached) = (first + 1..=end_block).find(|&b| shared.present(&st, b)) {
                end_block = cached - 1;
            }
        }
        let bs = shared.block_size;
        let start = first * bs;
        let end = ((end_block + 1) * bs).min(shared.len) - 1;
        let t = Instant::now();
        let worker = Arc::clone(&shared);
        // With a cancel token, on a helper thread: a stalled read then
        // cannot hold up a stop.
        let job = move || {
            let fetcher = &worker.fetcher;
            fetcher.with_retries("GET", &mut |d| fetcher.sleep(d), |f| {
                f.try_blocks(start, end, bs, &|size| worker.take_buf(size))
            })
        };
        let blocks = net::interruptible_until(
            shared.fetcher.cancel.as_ref(),
            &self.label,
            || self.gives_way(t),
            job,
        )?;
        let fetched: u64 = blocks.iter().map(|b| b.len() as u64).sum();
        let mut meter = Meter::new(&shared);
        meter.add(fetched, t.elapsed());
        drop(meter);
        let mut st = shared.lock();
        let mut blocks = blocks.into_iter().enumerate();
        let first_block = match blocks.next() {
            Some((_, b)) => st.insert(first, b),
            None => return Err(PlayerError::Network("empty range response".into())),
        };
        let mut next = first + 1;
        for (i, b) in blocks {
            next = first + i as u64 + 1;
            st.insert(first + i as u64, b);
        }
        let spilled = st.take_spill();
        drop(st);
        shared.spill(spilled);
        // A short range delivered fewer blocks than asked.
        self.next_sequential = Some(next.min(end_block + 1));
        Ok(first_block)
    }
}

/// What became of a wait for the stream.
enum Waited {
    Here(Block),
    /// Neither the stream nor a helper will bring it: to be fetched directly.
    Gone,
    /// The connection is silent.
    Silent,
}

/// What [`probe`] learnt.
enum Probed {
    /// Byte ranges work: the length, the first bytes, and the answer where it
    /// goes on.
    Ranged(u64, Vec<u8>, Option<Begun>),
    /// No byte ranges (or no length to seek in): read the resource front to
    /// back, continuing the probe's own response when there is one.
    NoRanges(Option<Response>),
}

/// Learns the resource length, confirms byte ranges and fetches the first
/// `probe_bytes` (whole blocks) with ONE ranged `GET`; the bytes come back
/// so they are not fetched twice. Only a server that hides the total
/// (`Content-Range: bytes 0-B/*`) costs a second request (`HEAD`), whose
/// length is trusted without `Accept-Ranges` (the `206` proved ranges).
/// `on`: what follows is wanted next, and comes with the same answer.
fn probe(fetcher: &Fetcher, probe_bytes: u64, on: bool) -> Result<Probed> {
    let mut sleep = |d: Duration| fetcher.sleep(d);
    match fetcher.with_retries("GET", &mut sleep, |f| f.try_probe(probe_bytes - 1, on))? {
        ProbeReply::Ranged {
            body,
            total: Some(total),
            rest,
        } => Ok(Probed::Ranged(total, body, rest)),
        ProbeReply::Ranged {
            body, total: None, ..
        } => {
            log::debug!(
                "http: {} hides the total length, asking HEAD",
                fetcher.label
            );
            match fetcher.with_retries("HEAD", &mut sleep, Fetcher::try_head) {
                Ok(Some(len)) if len >= body.len() as u64 => Ok(Probed::Ranged(len, body, None)),
                Err(e) if fetcher.cancelled() => Err(e),
                _ => Ok(Probed::NoRanges(None)),
            }
        }
        // (Some answer a range from the beginning to the end as if it were none. Not a live stream:
        // that has no length, and may have one place only for whoever asks.)
        ProbeReply::NoRanges(resp)
            if on && resp.content_length().is_some_and(|n| n > probe_bytes) =>
        {
            drop(resp);
            probe(fetcher, probe_bytes, false)
        }
        ProbeReply::NoRanges(resp) => Ok(Probed::NoRanges(Some(resp))),
        ProbeReply::Empty => Ok(Probed::Ranged(0, Vec::new(), None)),
    }
}

impl Drop for HttpRangeReader {
    fn drop(&mut self) {
        // A cancelled source (the player stopping) does not wait for
        // threads that may sit in a stalled read.
        let wait = if self.shared.fetcher.cancelled() {
            CANCELLED_JOIN_WAIT
        } else {
            DROP_JOIN_WAIT
        };
        let deadline = Instant::now() + wait;
        let has_worker = self.shared.threads().worker.is_some();
        let mut st = self.shared.lock();
        st.shutdown = true;
        self.shared.wake_all();
        while has_worker && !st.worker_exited || st.helpers_alive > 0 {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            st = self
                .shared
                .cond
                .wait_timeout(st, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let exited = (!has_worker || st.worker_exited) && st.helpers_alive == 0;
        // Stats handles may outlive the reader: release the caches now.
        st.blocks.clear();
        st.lru.clear();
        st.ram_bytes = 0;
        st.spill = None;
        st.spill_taken = 0;
        st.pool.clear();
        st.disk = None;
        st.ahead_valid = false;
        drop(st);
        self.shared.close_disk();
        if exited {
            let threads = std::mem::take(&mut *self.shared.threads());
            for h in threads.worker.into_iter().chain(threads.helpers) {
                let _ = h.join();
            }
        } else {
            // Blocked in a socket read; they exit once that read returns or
            // times out, and only hold their own reference to the cache.
            log::debug!(
                "http: {} network threads still in a read; detached",
                self.label
            );
        }
    }
}

/// Counts one read stall in [`HttpStats`] when dropped, if the read waited.
struct StallTimer<'a> {
    shared: &'a Shared,
    since: Option<Instant>,
}

impl Drop for StallTimer<'_> {
    fn drop(&mut self) {
        if let Some(since) = self.since {
            let us = u64::try_from(since.elapsed().as_micros()).unwrap_or(u64::MAX);
            self.shared.read_stalls.fetch_add(1, Ordering::Relaxed);
            self.shared.read_stall_us.fetch_add(us, Ordering::Relaxed);
        }
    }
}

impl Read for HttpRangeReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.shared.len;
        if buf.is_empty() || self.pos >= len {
            return Ok(0);
        }
        let from = usize::try_from(self.pos).unwrap_or(usize::MAX);
        if let Some(here) = self.glance.get(from..).filter(|here| !here.is_empty()) {
            let many = here.len().min(buf.len());
            buf[..many].copy_from_slice(&here[..many]);
            self.pos += many as u64;
            return Ok(many);
        }
        let bs = self.shared.block_size;
        let end = self.pos.saturating_add(buf.len() as u64).min(len);
        let last = (end - 1) / bs;
        // A buffer of at most one block (a `BufReader` top-off, a small
        // record) needs just the block it starts in: the request is sized to
        // that, not stretched over the next block as well. A bigger buffer
        // wants all of its bytes, so one request covers them.
        let wanted_last = if buf.len() as u64 > bs {
            last
        } else {
            self.pos / bs
        };
        let mut done = 0usize;
        while self.pos < end {
            let idx = self.pos / bs;
            // Short read: once something was copied, go on only through
            // blocks that are already in memory. Waiting for another
            // network block just to fill the caller's buffer would delay
            // the bytes it already has.
            if done > 0 && !self.try_block(idx) {
                break;
            }
            let block = match self.block(idx, wanted_last.max(idx)) {
                Ok(b) => b,
                // Report what was copied (and `pos` covers); the error comes
                // back on the next read, which retries the block.
                Err(_) if done > 0 => break,
                Err(e) => return Err(e),
            };
            let off = (self.pos - idx * bs) as usize;
            let n = block
                .len()
                .saturating_sub(off)
                .min((end - self.pos) as usize);
            if n == 0 {
                break;
            }
            buf[done..done + n].copy_from_slice(&block[off..off + n]);
            done += n;
            self.pos += n as u64;
        }
        Ok(done)
    }
}

impl Seek for HttpRangeReader {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::End(d) => self.shared.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        let target = target.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek to a negative or overflowing position",
            )
        })?;
        // Past-the-end positions are allowed (reads then return 0), as for files.
        self.pos = target;
        Ok(target)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::io::test_server::{ServerOptions, TestServer};
    use std::sync::atomic::Ordering;

    pub(super) fn pattern(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| (i as u32).wrapping_mul(2_654_435_761).rotate_left(7) as u8)
            .collect()
    }

    pub(super) fn small_blocks() -> HttpConfig {
        HttpConfig {
            block_size: 4096,
            max_cached_blocks: 8,
            ..HttpConfig::default()
        }
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(
            parse_content_range("bytes 0-99/1000"),
            Some((0, 99, Some(1000)))
        );
        assert_eq!(parse_content_range("bytes 5-9/*"), Some((5, 9, None)));
        assert_eq!(parse_content_range("items 0-1/2"), None);
        assert_eq!(parse_content_range("bytes x-1/2"), None);
    }

    #[test]
    fn reads_whole_resource_sequentially() {
        let data = pattern(100_000);
        let server = TestServer::start(vec![("/blob.bin", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/blob.bin"), small_blocks()).unwrap();
        assert_eq!(r.content_length(), data.len() as u64);
        let mut out = Vec::new();
        let mut chunk = [0u8; 1000];
        loop {
            let n = r.read(&mut chunk).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&chunk[..n]);
        }
        assert_eq!(out, data);
        // 25 blocks: the probe (blocks 0-1) plus one stream for the rest,
        // and most block lookups are cache hits. No HEAD.
        assert!(r.http_requests() <= 3, "requests {}", r.http_requests());
        assert!(r.cache_hits() >= 75, "hits {}", r.cache_hits());
        assert_eq!(server.state.heads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn seeks_and_random_access() {
        let data = pattern(50_000);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), small_blocks()).unwrap();

        let mut buf = [0u8; 16];
        assert_eq!(r.seek(SeekFrom::End(-16)).unwrap(), 49_984);
        r.read_exact(&mut buf).unwrap();
        assert_eq!(&buf[..], &data[49_984..]);
        assert_eq!(r.read(&mut buf).unwrap(), 0, "EOF");

        assert_eq!(r.seek(SeekFrom::Start(4090)).unwrap(), 4090);
        let mut cross = [0u8; 20];
        r.read_exact(&mut cross).unwrap();
        assert_eq!(&cross[..], &data[4090..4110], "read across a block edge");

        assert_eq!(r.seek(SeekFrom::Current(-10)).unwrap(), 4100);
        r.read_exact(&mut buf).unwrap();
        assert_eq!(&buf[..], &data[4100..4116]);
        let hits = r.cache_hits();
        r.seek(SeekFrom::Start(10)).unwrap();
        r.read_exact(&mut buf).unwrap();
        assert_eq!(&buf[..], &data[10..26]);
        let from_zero = server.state.ranges();
        let from_zero = from_zero.iter().filter(|r| r.starts_with("bytes=0-"));
        assert_eq!(from_zero.count(), 1, "block 0 still cached from the probe");
        assert!(r.cache_hits() > hits);

        assert!(
            r.seek(SeekFrom::Current(-1000)).is_err(),
            "negative position"
        );
        assert_eq!(r.seek(SeekFrom::Start(60_000)).unwrap(), 60_000);
        assert_eq!(r.read(&mut buf).unwrap(), 0, "past the end");
        assert!(r.seek(SeekFrom::End(-60_000)).is_err());
    }

    #[test]
    fn lru_evicts_old_blocks() {
        let data = pattern(64 * 1024);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = HttpConfig {
            block_size: 4096,
            max_cached_blocks: 2,
            ..HttpConfig::default()
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        let mut b = [0u8; 4];
        for at in [0u64, 20_000, 40_000, 0] {
            r.seek(SeekFrom::Start(at)).unwrap();
            r.read_exact(&mut b).unwrap();
            assert_eq!(&b[..], &data[at as usize..at as usize + 4]);
        }
        assert!(r.cached_blocks() <= 2);
        // Probe (blocks 0-1) + 2 block fetches: the furthest went for each.
        assert_eq!(r.http_requests(), 3);
        assert_eq!(server.state.heads.load(Ordering::SeqCst), 0);
    }

    fn bare_state(max_cached: usize) -> State {
        State::new(max_cached, false)
    }

    #[test]
    fn eviction_prefers_blocks_behind_the_reader() {
        let mut st = bare_state(4);
        // Prefetched ahead first (oldest in LRU order), then played blocks.
        for idx in [10, 11, 12] {
            st.insert(idx, vec![0; 8]);
        }
        st.insert(3, vec![0; 8]);
        st.consumer = 10;
        st.insert(13, vec![0; 8]);
        assert!(!st.blocks.contains_key(&3), "played block evicted first");
        assert!((10..=13).all(|b| st.blocks.contains_key(&b)));
        // Nothing behind the reader: the one it needs last goes.
        st.insert(14, vec![0; 8]);
        assert!(!st.blocks.contains_key(&13));
        assert!([10, 11, 12, 14].iter().all(|b| st.blocks.contains_key(b)));
        assert_eq!(st.lru.len(), 4);
        assert_eq!(st.blocks.len(), 4);
        // The block just inserted is never its own victim.
        st.consumer = 20;
        st.insert(5, vec![0; 8]);
        assert!(st.blocks.contains_key(&5));
        assert!(!st.blocks.contains_key(&10));
    }

    #[test]
    fn short_blocks_keep_no_spare_capacity() {
        let mut st = bare_state(4);
        let mut v = Vec::with_capacity(4096);
        v.extend_from_slice(&[1u8; 100]);
        let b = st.insert(0, v);
        assert_eq!(b.capacity(), b.len());
    }

    #[test]
    fn default_cache_is_64_mib_with_48_mib_ahead() {
        let data = pattern(64 * 1024);
        let server = TestServer::start(vec![("/d", data)], ServerOptions::default());
        let cfg = HttpConfig::default();
        assert_eq!(cfg.block_size * cfg.max_cached_blocks, 64 << 20);
        let r = HttpRangeReader::open(&server.url("/d"), cfg.clone()).unwrap();
        assert_eq!(r.prefetch_ahead(), 192);
        assert_eq!(r.prefetch_ahead() * cfg.block_size as u64, 48 << 20);
        // Asked for more, three quarters of that.
        let big = HttpConfig {
            max_cached_blocks: 512,
            ..cfg
        };
        let r = HttpRangeReader::open(&server.url("/d"), big).unwrap();
        assert_eq!(r.prefetch_ahead(), 384);
        assert!(r.prefetch_ahead() < MAX_PREFETCH_BLOCKS);
    }

    #[test]
    fn head_fallback_and_custom_headers() {
        let data = pattern(10_000);
        let opts = ServerOptions {
            head_allowed: false,
            required_header: Some(("x-veylo-key".into(), "s3cret".into())),
            ..ServerOptions::default()
        };
        let server = TestServer::start(vec![("/v.bin", data.clone())], opts);
        let url = server.url("/v.bin?token=SUPERSECRETTOKEN");

        // Missing header: the server refuses, and the error names only the host.
        let e = HttpRangeReader::open(&url, small_blocks()).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("403"), "{msg}");
        assert!(msg.contains("127.0.0.1"), "{msg}");
        assert!(
            !msg.contains("SUPERSECRETTOKEN") && !msg.contains("v.bin"),
            "{msg}"
        );

        let cfg = HttpConfig {
            headers: vec![
                ("X-Veylo-Key".into(), "s3cret".into()),
                // (Copied from a browser, with the rest of its request.)
                ("range".into(), "bytes=0-".into()),
                ("Connection".into(), "close".into()),
            ],
            ..small_blocks()
        };
        let mut r = HttpRangeReader::open(&url, cfg).unwrap();
        for request in server.state.seen() {
            let range = request.headers.get("range").map_or("", String::as_str);
            assert!(range != "bytes=0-" && !request.headers.contains_key("connection"));
        }
        assert_eq!(r.content_length(), 10_000);
        let requests = r.http_requests();
        let mut head = [0u8; 100];
        r.read_exact(&mut head).unwrap();
        assert_eq!(&head[..], &data[..100]);
        assert_eq!(r.http_requests(), requests, "probe GET filled block 0");
        assert_eq!(r.cache_hits(), 1);
        assert!(!format!("{r:?}").contains("SUPERSECRETTOKEN"));
    }

    #[test]
    fn retries_transient_failures() {
        let data = pattern(9000);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), small_blocks()).unwrap();
        server.state.fail_gets.store(2, Ordering::SeqCst);
        let mut out = vec![0u8; 9000];
        r.read_exact(&mut out).unwrap();
        assert_eq!(out, data);

        let cfg = HttpConfig {
            max_retries: 0,
            ..small_blocks()
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        server.state.fail_gets.store(1, Ordering::SeqCst);
        // Blocks 0-1 came with the probe; the failure is block 2's. (A read
        // that already copied cached bytes returns those first instead.)
        r.seek(SeekFrom::Start(8192)).unwrap();
        let e = r.read_exact(&mut out[..808]).unwrap_err();
        assert!(e.to_string().contains("503"), "{e}");
        // The next read retries and succeeds.
        r.seek(SeekFrom::Start(0)).unwrap();
        r.read_exact(&mut out).unwrap();
        assert_eq!(out, data);
    }

    #[test]
    fn rejects_bad_urls_and_missing_resources() {
        assert!(HttpRangeReader::open("not a url", HttpConfig::default()).is_err());
        assert!(HttpRangeReader::open("ftp://example.com/x", HttpConfig::default()).is_err());
        let server = TestServer::start(vec![], ServerOptions::default());
        let e = HttpRangeReader::open(&server.url("/missing"), small_blocks()).unwrap_err();
        assert!(e.to_string().contains("404"), "{e}");
    }

    fn read_all(r: &mut HttpRangeReader, chunk: usize) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buf = vec![0u8; chunk];
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                return out;
            }
            out.extend_from_slice(&buf[..n]);
        }
    }

    fn blocks(block: usize, cached: usize) -> HttpConfig {
        HttpConfig {
            block_size: block,
            max_cached_blocks: cached,
            ..HttpConfig::default()
        }
    }

    /// Waits up to 3 s for `cond`.
    fn eventually(mut cond: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        cond()
    }

    #[test]
    fn streams_large_resource_in_one_request() {
        let data = pattern(8 << 20);
        let server = TestServer::start(vec![("/big", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/big"), HttpConfig::default()).unwrap();
        assert_eq!(r.prefetch_ahead(), 192);
        let out = read_all(&mut r, 64 * 1024);
        assert!(out == data, "data differs");
        // Blocks 0-1 with the open probe, then one open-ended stream for the
        // rest. No HEAD.
        assert_eq!(
            server.state.ranges(),
            vec!["bytes=0-524287".to_string(), "bytes=524288-".to_string()]
        );
        assert_eq!(r.http_requests(), 2, "2 GETs");
    }

    #[test]
    fn prefetch_fills_ahead_while_reader_pauses() {
        let data = pattern(64 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        assert_eq!(r.prefetch_ahead(), 8);
        let mut buf = vec![0u8; 4096];
        r.read_exact(&mut buf).unwrap(); // block 0: from the open probe
        r.read_exact(&mut buf).unwrap(); // block 1: probe too; stream starts at 2
        assert_eq!(&buf[..], &data[4096..8192]);
        // The reader pauses on block 1; the stream fills blocks 2..=9 and stops.
        let shared = r.shared.clone();
        assert!(eventually(|| shared.lock().next == 10), "prefetched ahead");
        std::thread::sleep(Duration::from_millis(100));
        {
            let st = shared.lock();
            assert_eq!(st.next, 10, "backpressure holds the stream");
            assert!((2..10).all(|b| st.blocks.contains_key(&b)));
        }
        let hits = r.cache_hits();
        let mut ahead = vec![0u8; 8 * 4096];
        r.read_exact(&mut ahead).unwrap();
        assert_eq!(&ahead[..], &data[8192..8192 + 8 * 4096]);
        assert!(
            r.cache_hits() >= hits + 8,
            "served from the prefetched cache"
        );
        let rest = read_all(&mut r, 3000);
        assert!(rest == data[10 * 4096..], "rest differs");
        assert_eq!(server.state.gets.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn seeking_moves_the_stream_without_corruption() {
        let data = pattern(200 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        let check = |r: &mut HttpRangeReader, at: usize, n: usize| {
            r.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut got = vec![0u8; n];
            for c in got.chunks_mut(1500) {
                r.read_exact(c).unwrap();
            }
            assert!(got == data[at..at + n], "data at {at}");
        };
        check(&mut r, 0, 5 * 4096);
        // A far single probe (as for Cues / moov) is one bounded request.
        let gets = server.state.gets.load(Ordering::SeqCst);
        check(&mut r, 199 * 4096 + 10, 100);
        assert_eq!(server.state.gets.load(Ordering::SeqCst), gets + 1);
        assert_eq!(server.state.ranges().last().unwrap(), "bytes=815104-819199");
        // Sequential reading far away moves the stream there.
        check(&mut r, 150 * 4096 + 7, 20 * 4096);
        assert!(server
            .state
            .ranges()
            .contains(&format!("bytes={}-", 151 * 4096)));
        // And back again.
        check(&mut r, 3 * 4096 + 1, 40 * 4096);
        check(&mut r, 100, 60 * 4096);
        // (The same twice is a connection that broke off, on a busy machine.)
        let mut ranges = server.state.ranges();
        ranges.dedup();
        assert!(ranges.len() <= 10, "{ranges:?}");
    }

    #[test]
    fn drop_mid_stream_is_prompt() {
        let data = pattern(256 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());

        // Stream paused by backpressure.
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        let mut buf = vec![0u8; 2 * 4096];
        r.read_exact(&mut buf).unwrap();
        r.read_exact(&mut buf).unwrap();
        let shared = r.shared.clone();
        assert!(eventually(|| shared.lock().next >= 9));
        let t = Instant::now();
        drop(r);
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        assert!(shared.lock().worker_exited, "thread joined");

        // Stream stuck in a read on a stalled server: drop still returns.
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        let mut b = [0u8; 16];
        r.read_exact(&mut b).unwrap(); // block 0
        server.state.stall_after.store(2 * 4096, Ordering::SeqCst);
        r.seek(SeekFrom::Start(4096)).unwrap();
        r.read_exact(&mut b).unwrap(); // block 1: cached; the stream starts at 2
        assert_eq!(&b[..], &data[4096..4112]);
        let shared = r.shared.clone();
        assert!(eventually(|| shared.lock().next >= 3));
        let t = Instant::now();
        drop(r);
        assert!(
            t.elapsed() < Duration::from_millis(1500),
            "{:?}",
            t.elapsed()
        );
        server.state.stall_after.store(0, Ordering::SeqCst);
    }

    /// The line came back with another address: the connection stays open and
    /// brings nothing any more, but another one works.
    #[test]
    fn a_connection_that_falls_silent_is_replaced() {
        let data = pattern(100 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = HttpConfig {
            cancel: Some(CancelToken::new()),
            silent_after: Duration::from_millis(1000),
            ..blocks(4096, 64)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        let mut b = vec![0u8; 4096];
        r.read_exact(&mut b).unwrap(); // block 0
        server.state.stall_secs.store(60, Ordering::SeqCst);
        server
            .state
            .stall_after
            .store(10 * 4096 + 100, Ordering::SeqCst);
        r.read_exact(&mut b).unwrap(); // block 1: the stream starts at 2
        assert!(eventually(|| r.shared.lock().next >= 12));
        server.state.stall_after.store(0, Ordering::SeqCst);
        // Reading on through what is there is enough to notice.
        let before = r.http_requests();
        std::thread::sleep(Duration::from_millis(1100));
        r.read_exact(&mut b).unwrap(); // block 2, cached
        assert!(eventually(|| r.shared.lock().next > 12), "goes on");
        let t = Instant::now();
        let rest = read_all(&mut r, 4096);
        assert!(rest == data[3 * 4096..], "every byte once");
        assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
        assert!((1..=2).contains(&(r.http_requests() - before)));
        // The thread that still sits in the dead read holds nothing up.
        let t = Instant::now();
        drop(r);
        assert!(t.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_silent_server_is_asked_less_and_less_often() {
        let data = pattern(100 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cancel = CancelToken::new();
        let cfg = HttpConfig {
            cancel: Some(cancel.clone()),
            silent_after: Duration::from_millis(150),
            ..blocks(4096, 64)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        let mut b = vec![0u8; 4096];
        r.read_exact(&mut b).unwrap(); // block 0
                                       // Not a whole block from any connection.
        server.state.stall_secs.store(60, Ordering::SeqCst);
        server.state.stall_after.store(100, Ordering::SeqCst);
        let before = r.http_requests();
        let reader = std::thread::spawn(move || {
            let mut b = vec![0u8; 8 * 4096];
            let failed = r.read_exact(&mut b).is_err();
            (failed, r.http_requests())
        });
        // After 0.15, 0.45, 1.05 and 2.25 s.
        std::thread::sleep(Duration::from_millis(1600));
        cancel.cancel();
        let (failed, requests) = reader.join().unwrap();
        assert!(failed);
        assert!((2..=5).contains(&(requests - before)), "{requests}");
    }

    #[test]
    fn stream_resumes_after_a_cut_body() {
        let data = pattern(100 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        let mut b = vec![0u8; 4096];
        r.read_exact(&mut b).unwrap(); // block 0
        server
            .state
            .cut_after
            .store(3 * 4096 + 100, Ordering::SeqCst);
        server.state.cut_gets.store(1, Ordering::SeqCst);
        let rest = read_all(&mut r, 7000);
        assert!(rest == data[4096..], "data differs after the resume");
        let ranges = server.state.ranges();
        assert_eq!(
            ranges,
            vec![
                "bytes=0-8191".to_string(),
                "bytes=8192-".to_string(),
                // Blocks 2-4 arrived before the cut; the stream resumes at 5.
                format!("bytes={}-", 5 * 4096),
            ]
        );
    }

    #[test]
    fn long_stream_outlives_the_timeout() {
        let data = pattern(128 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = HttpConfig {
            timeout: Duration::from_millis(200),
            ..blocks(4096, 8)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        let mut out = Vec::new();
        let mut buf = vec![0u8; 4096];
        let t = Instant::now();
        while out.len() < data.len() {
            r.read_exact(&mut buf).unwrap();
            out.extend_from_slice(&buf);
            std::thread::sleep(Duration::from_millis(8));
        }
        assert!(t.elapsed() > Duration::from_millis(800));
        assert!(out == data);
        assert_eq!(server.state.gets.load(Ordering::SeqCst), 2, "no reconnects");
    }

    use crate::io::disk_cache::tests::TestDir;

    fn with_disk(dir: &TestDir, block: usize, cached: usize, disk_blocks: u64) -> HttpConfig {
        HttpConfig {
            disk_cache_bytes: disk_blocks * block as u64,
            disk_cache_dir: Some(dir.0.clone()),
            ..blocks(block, cached)
        }
    }

    #[test]
    fn backward_seek_is_served_from_the_disk_cache() {
        let dir = TestDir::new("http-back");
        let data = pattern(40 * 4096 + 123);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), with_disk(&dir, 4096, 8, 64)).unwrap();
        let out = read_all(&mut r, 3000);
        assert!(out == data, "first pass differs");
        assert!(r.cached_blocks() <= 8);
        // RAM evicted most of the file; seeking back reads from disk.
        let requests = r.http_requests();
        let gets = server.state.gets.load(Ordering::SeqCst);
        for at in [0usize, 5 * 4096 + 17, 30 * 4096 + 1, 4096] {
            r.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut got = vec![0u8; 6 * 4096];
            r.read_exact(&mut got).unwrap();
            assert!(got == data[at..at + got.len()], "data at {at}");
        }
        r.seek(SeekFrom::Start(0)).unwrap();
        let again = read_all(&mut r, 5000);
        assert!(again == data, "second pass differs");
        assert_eq!(
            r.http_requests(),
            requests,
            "no request after a backward seek"
        );
        assert_eq!(server.state.gets.load(Ordering::SeqCst), gets);
        let stats = r.stats();
        assert!(stats.disk_hits >= 30, "{stats:?}");
        #[cfg(unix)]
        assert_eq!(dir.entries(), 0, "cache file has no name");
        drop(r);
        assert_eq!(dir.entries(), 0);
    }

    #[test]
    fn stats_handle_reports_cache_and_network() {
        let dir = TestDir::new("http-stats");
        let data = pattern(40 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), with_disk(&dir, 4096, 8, 64)).unwrap();
        let handle = r.stats_handle();
        let empty = handle.stats();
        assert_eq!(empty.ram_capacity_bytes, 8 * 4096);
        assert_eq!(empty.disk_capacity_bytes, 64 * 4096);
        assert_eq!(empty.http_requests, 1, "the open probe");
        assert_eq!(empty.total_downloaded_bytes, 2 * 4096, "blocks 0-1");
        assert_eq!(empty.ram_cached_bytes, 2 * 4096);

        assert!(read_all(&mut r, 4096) == data);
        r.seek(SeekFrom::Start(0)).unwrap();
        let mut b = [0u8; 100];
        r.read_exact(&mut b).unwrap();
        let s = handle.stats();
        assert_eq!(s, r.stats());
        assert_eq!(s.ram_cached_bytes, 8 * 4096, "{s:?}");
        // Every block not in RAM went to disk (the disk look-ahead also
        // keeps copies of blocks since promoted into RAM).
        // (A write another thread has in flight lands a moment later.)
        assert!(
            eventually(|| handle.stats().disk_cached_bytes >= 40 * 4096 - s.ram_cached_bytes + 4096),
            "{:?}",
            handle.stats()
        );
        assert!(handle.stats().disk_cached_bytes <= 40 * 4096, "{s:?}");
        assert!(s.disk_hits >= 1, "{s:?}");
        assert!(s.total_downloaded_bytes >= data.len() as u64, "{s:?}");
        assert!(s.throughput_bps > 0, "{s:?}");
        assert_eq!(s.line_bps, 0, "too little to tell");
        assert_eq!(s.http_requests, r.http_requests());
        assert_eq!(
            s.http_requests as usize,
            server.state.gets.load(Ordering::SeqCst)
        );
        assert_eq!(server.state.heads.load(Ordering::SeqCst), 0);
        // A clean run: nothing retried, reset or given up on.
        assert_eq!(
            (s.retries, s.connection_resets, s.failed_requests),
            (0, 0, 0),
            "{s:?}"
        );
        assert!(s.read_stall_ms <= 60_000 * s.read_stalls.max(1), "{s:?}");
        // Dropping the reader frees the caches; the handle stays usable.
        drop(r);
        let after = handle.stats();
        assert_eq!((after.ram_cached_bytes, after.disk_cached_bytes), (0, 0));
        assert_eq!(after.total_downloaded_bytes, s.total_downloaded_bytes);
        assert_eq!(dir.entries(), 0);
    }

    #[test]
    fn parallel_connections_stream_exact_bytes_and_cancel_on_seek() {
        let data = pattern(300 * 4096 + 77);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = HttpConfig {
            parallel_connections: 2,
            ..blocks(4096, 64)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        assert_eq!(r.shared.helpers, 1);
        let out = read_all(&mut r, 5000);
        assert!(out == data, "data differs");
        assert_eq!(r.shared.threads().helpers.len(), 1);
        assert_eq!(r.shared.lock().helpers_alive, 1);

        // Seeks bump the generation: helpers drop their chunks, data stays exact.
        for at in [250 * 4096 + 5, 10 * 4096, 120 * 4096 + 999, 0] {
            r.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut got = vec![0u8; 40 * 4096];
            for c in got.chunks_mut(3000) {
                r.read_exact(c).unwrap();
            }
            assert!(got == data[at..at + got.len()], "data at {at}");
        }
        let s = r.stats();
        assert!(s.total_downloaded_bytes >= data.len() as u64);
        let shared = r.shared.clone();
        let t = Instant::now();
        drop(r);
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        let st = shared.lock();
        assert!(
            st.worker_exited && st.helpers_alive == 0,
            "all threads stopped"
        );
    }

    #[test]
    fn helper_fetches_ahead_of_a_lagging_stream() {
        let data = pattern(64 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = HttpConfig {
            parallel_connections: 3,
            ..blocks(4096, 32)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        let shared = r.shared.clone();
        // Hold the stream back by hand (a stalled primary): with no target
        // yet, set one up and let only the helpers deliver.
        {
            let mut st = shared.lock();
            st.generation += 1;
            st.target = Some(1);
            st.window_start = 1;
            st.next = 1;
            st.consumer = 1;
            st.boost = Boost {
                allowed: 2,
                settled: Some(Instant::now()),
                ..Boost::default()
            };
        }
        // Spawn helpers without the primary thread.
        let mut handles = Vec::new();
        for _ in 0..2 {
            shared.lock().helpers_alive += 1;
            let s = shared.clone();
            handles.push(std::thread::spawn(move || helper_main(s)));
        }
        shared.cond.notify_all();
        // Helpers start `helper_gap` blocks past the stream's next block.
        let gap = shared.helper_gap;
        assert!(eventually(|| {
            let st = shared.lock();
            (1 + gap..=1 + shared.ahead).all(|b| st.blocks.contains_key(&b))
        }));
        // Bounded chunk requests, not open-ended streams.
        let ranges = server.state.ranges();
        assert!(ranges.iter().all(|r| !r.ends_with('-')), "{ranges:?}");
        assert!(ranges.len() >= 2, "{ranges:?}");
        // Block 1 is cached from the open probe; 2.. stay the stream's.
        assert!((2..1 + gap).all(|b| !shared.lock().blocks.contains_key(&b)));
        for b in 1 + gap..=1 + shared.ahead {
            let st = shared.lock();
            let blk = st.blocks.get(&b).unwrap();
            let at = b as usize * 4096;
            assert!(blk[..] == data[at..at + blk.len()], "block {b}");
        }
        shared.lock().shutdown = true;
        shared.cond.notify_all();
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(shared.lock().helpers_alive, 0);
        let mut b = [0u8; 8];
        r.seek(SeekFrom::Start(0)).unwrap();
        r.read_exact(&mut b).unwrap();
    }

    #[test]
    fn prewarm_fetches_the_head() {
        let data = pattern(50_000);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let url = server.url("/b?token=SECRET");
        let came = |bytes| prewarm_head(&url, &HttpConfig::default(), bytes).unwrap();
        assert_eq!(came(10_000), 10_000);
        assert_eq!(
            came(1 << 20),
            data.len() as u64,
            "shorter resource: all of it"
        );
        assert_eq!(came(0), 0);
        assert_eq!(
            server.state.ranges(),
            vec!["bytes=0-9999".to_string(), "bytes=0-1048575".to_string()]
        );
    }

    #[test]
    fn open_caches_the_first_blocks_in_one_request() {
        let data = pattern(100 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        assert_eq!(r.content_length(), data.len() as u64);
        assert_eq!(r.http_requests(), 1);
        assert_eq!(server.state.heads.load(Ordering::SeqCst), 0, "no HEAD");
        assert_eq!(server.state.ranges(), vec!["bytes=0-8191".to_string()]);
        assert_eq!(r.cached_blocks(), 2);
        // The header (blocks 0-1) is read with no further request.
        let mut head = vec![0u8; 2 * 4096 - 10];
        r.read_exact(&mut head).unwrap();
        assert!(head[..] == data[..head.len()]);
        assert_eq!(server.state.gets.load(Ordering::SeqCst), 1);

        // Large blocks: one block (at most 512 KiB) per probe.
        let big = HttpRangeReader::open(&server.url("/b"), blocks(300 * 1024, 16)).unwrap();
        assert_eq!(big.cached_blocks(), 1);
        // (The first reader's stream may still be sending its own request.)
        assert!(server
            .state
            .ranges()
            .contains(&format!("bytes=0-{}", 300 * 1024 - 1)));
    }

    #[test]
    fn small_and_empty_resources_open_in_one_request() {
        let small = pattern(5000);
        let server = TestServer::start(
            vec![("/s", small.clone()), ("/e", Vec::new())],
            ServerOptions::default(),
        );
        let mut r = HttpRangeReader::open(&server.url("/s"), blocks(4096, 16)).unwrap();
        assert_eq!(r.content_length(), 5000);
        assert_eq!(r.cached_blocks(), 2, "the whole resource, short last block");
        assert!(read_all(&mut r, 999) == small);
        r.seek(SeekFrom::Start(4500)).unwrap();
        let mut b = [0u8; 10];
        r.read_exact(&mut b).unwrap();
        assert_eq!(&b[..], &small[4500..4510]);
        assert_eq!(server.state.gets.load(Ordering::SeqCst), 1);

        let mut e = HttpRangeReader::open(&server.url("/e"), blocks(4096, 16)).unwrap();
        assert_eq!(e.content_length(), 0);
        assert_eq!(e.read(&mut b).unwrap(), 0);
        assert_eq!(e.stats().prefetch_ahead_bytes, 0);
        assert_eq!(server.state.heads.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn rejects_server_without_range_support() {
        // Answers every request with the whole body (`200`), ignoring Range.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            use std::io::{BufRead, BufReader, Write};
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|n| n > 2) {
                    line.clear();
                }
                let body = [7u8; 20_000];
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 20000\r\nConnection: close\r\n\r\n",
                );
                let _ = stream.write_all(&body);
            }
        });
        let e = HttpRangeReader::open(&format!("http://{addr}/x"), small_blocks()).unwrap_err();
        assert!(e.to_string().contains("byte ranges"), "{e}");
    }

    #[test]
    fn stream_starts_while_reading_cached_startup_blocks() {
        let data = pattern(64 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        let mut b = vec![0u8; 4096 + 1];
        // Block 0 and the first byte of block 1: both from the probe.
        r.read_exact(&mut b).unwrap();
        assert!(b[..] == data[..4097]);
        // The stream is already on its way to block 2, before anything asked
        // for it.
        let shared = r.shared.clone();
        assert!(eventually(|| shared.lock().blocks.contains_key(&2)));
        assert_eq!(
            server.state.ranges(),
            vec!["bytes=0-8191".to_string(), "bytes=8192-".to_string()]
        );
        let hits = r.cache_hits();
        let mut rest = vec![0u8; 4095 + 4096];
        r.read_exact(&mut rest).unwrap();
        assert!(rest[..] == data[4097..4097 + rest.len()]);
        assert!(r.cache_hits() > hits, "block 2 waited for nothing");
        assert!(read_all(&mut r, 5000) == data[4097 + rest.len()..]);
        assert_eq!(server.state.gets.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn seek_during_playback_costs_a_probe_and_one_stream() {
        let data = pattern(200 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        // Play a while: the stream is running and playback has begun.
        let mut played = vec![0u8; 12 * 4096];
        for c in played.chunks_mut(1500) {
            r.read_exact(c).unwrap();
        }
        assert!(played[..] == data[..played.len()]);
        assert!(r.playing);
        for at in [150 * 4096 + 5, 60 * 4096 + 4000, 120 * 4096] {
            let before = server.state.ranges().len();
            r.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut got = vec![0u8; 6 * 4096];
            for c in got.chunks_mut(1500) {
                r.read_exact(c).unwrap();
            }
            assert!(got[..] == data[at..at + got.len()], "data at {at}");
            let ranges = server.state.ranges();
            // A far jump is first served by a bounded request (it may be a
            // container probe, which must not cost the playback connection);
            // once the reads prove sequential, ONE open-ended request serves
            // what follows.
            let new = &ranges[before..];
            assert_eq!(new.len(), 2, "{ranges:?}");
            let from = at / 4096 * 4096;
            assert!(
                new[0].starts_with(&format!("bytes={from}-")) && !new[0].ends_with('-'),
                "{ranges:?}"
            );
            assert!(
                new[1].ends_with('-') && new[1] > new[0],
                "open-ended after the probe: {ranges:?}"
            );
        }
    }

    /// Regression: a film whose first packets all came with the opening filled its queues with
    /// them, and then waited for a reserve that nobody loaded.
    #[test]
    fn a_reserve_comes_though_nobody_reads() {
        let data = pattern(100 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 64)).unwrap();
        let handle = r.stats_handle();
        let mut b = [0u8; 64];
        for at in [0, 96 * 4096, 40] {
            r.seek(SeekFrom::Start(at)).unwrap();
            r.read_exact(&mut b).unwrap();
        }
        let before = server.state.ranges().len();
        assert!(!handle.loading());
        assert!(handle.load_on() && handle.loading());
        assert!(handle.load_on(), "asked again while it comes");
        assert!(eventually(
            || handle.stats().prefetch_ahead_bytes >= 8 * 4096
        ));
        assert_eq!(server.state.ranges()[before..], ["bytes=8192-".to_owned()]);
        // The reads that come then go along with it.
        r.seek(SeekFrom::Start(0)).unwrap();
        assert!(read_all(&mut r, 3000) == data);
        assert_eq!(server.state.ranges()[before..], ["bytes=8192-".to_owned()]);
        // Behind the end there is nothing.
        assert!(eventually(|| !handle.loading()));
        assert!(!handle.load_on());
    }

    #[test]
    fn a_seek_that_reads_on_costs_one_stream() {
        let data = pattern(200 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        let handle = r.stats_handle();
        // The first jump comes before anything played (resuming a film), the others during it.
        for at in [150 * 4096 + 5, 60 * 4096 + 4000, 120 * 4096] {
            let before = server.state.ranges().len();
            handle.reads_on();
            r.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut got = vec![0u8; 6 * 4096];
            for c in got.chunks_mut(1500) {
                r.read_exact(c).unwrap();
            }
            assert!(got[..] == data[at..at + got.len()], "data at {at}");
            let new = &server.state.ranges()[before..];
            assert_eq!(new, [format!("bytes={}-", at / 4096 * 4096)]);
        }
        // The hint is spent: a far probe is a bounded request again.
        let before = server.state.ranges().len();
        r.seek(SeekFrom::Start(20 * 4096)).unwrap();
        r.read_exact(&mut [0u8; 16]).unwrap();
        assert!(!server.state.ranges()[before].ends_with('-'));
    }

    #[test]
    fn a_light_beginning_is_followed_by_the_stream_at_once() {
        // A film whose first seconds all lie in what came with the opening: its index is read at
        // the end of the file, then it plays from the start.
        let data = pattern(200 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 64)).unwrap();
        let handle = r.stats_handle();
        let mut b = [0u8; 64];
        for at in [0, 190 * 4096, 40, 4096 + 9] {
            r.seek(SeekFrom::Start(at)).unwrap();
            r.read_exact(&mut b).unwrap();
        }
        assert!(!handle.loading(), "nothing says that it goes on here");
        let before = server.state.ranges().len();
        handle.reads_on();
        r.read_exact(&mut b).unwrap();
        assert_eq!(b[..], data[4096 + 73..4096 + 137]);
        assert!(handle.loading());
        // Without another read: what follows the two blocks of the opening comes in.
        assert!(eventually(
            || handle.stats().prefetch_ahead_bytes >= 8 * 4096
        ));
        assert_eq!(server.state.ranges()[before..], ["bytes=8192-".to_owned()]);
        // Back in what the stream has brought, it goes on from where it is.
        handle.reads_on();
        r.seek(SeekFrom::Start(0)).unwrap();
        assert!(read_all(&mut r, 3000) == data);
        assert_eq!(server.state.ranges()[before..], ["bytes=8192-".to_owned()]);
    }

    #[test]
    fn a_jump_far_ahead_of_a_slow_stream_does_not_wait_for_it() {
        let server = TestServer::start(vec![("/b", pattern(200 * 4096))], ServerOptions::default());
        let r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        let mut st = r.shared.lock();
        (st.target, st.next) = (Some(10), 10);
        let speed = |blocks: u64| {
            let bps = blocks * 4096;
            r.shared.throughput_bps.store(bps, Ordering::Relaxed);
        };
        speed(20);
        assert!(!r.long_wait(&st, 5), "behind the stream");
        assert!(!r.long_wait(&st, 29), "here within a second");
        assert!(r.long_wait(&st, 31), "more than a second away");
        speed(2);
        assert!(!r.long_wait(&st, 18), "a handful of blocks is read through");
        st.insert(40, vec![0; 4096]);
        assert!(!r.long_wait(&st, 40), "already here");
    }

    #[test]
    fn far_probes_during_playback_keep_the_stream_connection() {
        let data = pattern(300 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        // Play a while: the stream runs near block 20.
        let mut played = vec![0u8; 14 * 4096];
        for c in played.chunks_mut(1500) {
            r.read_exact(c).unwrap();
        }
        assert!(r.playing);
        let shared = r.shared.clone();
        let generation = shared.lock().generation;
        let gets = server.state.gets.load(Ordering::SeqCst);
        // Container-style probes: a few bytes far away, then back.
        for at in [290 * 4096 + 100, 5 * 4096 + 10, 200 * 4096 + 7] {
            r.seek(SeekFrom::Start(at as u64)).unwrap();
            let mut b = [0u8; 64];
            r.read_exact(&mut b).unwrap();
            assert_eq!(&b[..], &data[at..at + 64], "probe at {at}");
            // Back to playing where it was.
            r.seek(SeekFrom::Start(played.len() as u64)).unwrap();
            let mut more = [0u8; 100];
            r.read_exact(&mut more).unwrap();
            assert_eq!(&more[..], &data[played.len()..played.len() + 100]);
            played.extend_from_slice(&more);
        }
        assert_eq!(
            shared.lock().generation,
            generation,
            "no stream restart for probes"
        );
        // One bounded request per probe (the stream's own GET is the one
        // already counted).
        assert_eq!(server.state.gets.load(Ordering::SeqCst), gets + 3);
        // A real seek (sequential blocks at the new place) moves the stream.
        r.seek(SeekFrom::Start(250 * 4096)).unwrap();
        let mut got = vec![0u8; 8 * 4096];
        for c in got.chunks_mut(1500) {
            r.read_exact(c).unwrap();
        }
        assert!(got[..] == data[250 * 4096..250 * 4096 + got.len()]);
        assert!(shared.lock().generation > generation);
    }

    /// A film from its beginning on costs one request, and its index at the
    /// end another, over a connection that was ready: what follows the first
    /// bytes is on its way all the while.
    #[test]
    fn a_film_goes_on_with_the_answer_it_was_opened_with() {
        let data = pattern(300 * 4096);
        let server = TestServer::start(vec![("/b.mkv", data.clone())], ServerOptions::default());
        let config = HttpConfig {
            goes_on: true,
            ..blocks(4096, 64)
        };
        let mut r = HttpRangeReader::open(&server.url("/b.mkv"), config.clone()).unwrap();
        let mut head = [0u8; 300];
        r.read_exact(&mut head).unwrap();
        assert_eq!(&head[..], &data[..300]);
        // The index, as a demuxer looks for it; some of it, and the rest.
        let at = 290 * 4096 + 100;
        r.seek(SeekFrom::Start(at as u64)).unwrap();
        let mut index = vec![0u8; 9 * 4096];
        for part in index.chunks_mut(5000) {
            r.read_exact(part).unwrap();
        }
        assert!(index[..] == data[at..at + index.len()]);
        // (Nobody asked the stream to go anywhere.)
        r.seek(SeekFrom::Start(300)).unwrap();
        r.stats_handle().reads_on();
        let mut film = vec![0u8; 280 * 4096];
        for part in film.chunks_mut(30_000) {
            r.read_exact(part).unwrap();
        }
        assert!(film[..] == data[300..300 + film.len()]);
        let (first, last) = (
            "bytes=0-",
            format!("bytes={}-{}", 290 * 4096, data.len() - 1),
        );
        assert_eq!(server.state.ranges(), [first, &last]);
        assert!(!r.opening);
        // A jump is one request, as ever.
        r.seek(SeekFrom::Start(3 * 4096)).unwrap();
        r.stats_handle().reads_on();
        r.read_exact(&mut head).unwrap();
        assert_eq!(&head[..], &data[3 * 4096..3 * 4096 + 300]);
        assert!(
            server.state.ranges().len() <= 3,
            "{:?}",
            server.state.ranges()
        );
        drop(r);
        // Small ones are there at once, and nothing follows.
        let small = TestServer::start(
            vec![("/s", data[..5000].to_vec())],
            ServerOptions::default(),
        );
        let mut r = HttpRangeReader::open(&small.url("/s"), config).unwrap();
        let mut all = Vec::new();
        r.read_to_end(&mut all).unwrap();
        assert!(all[..] == data[..5000]);
        assert_eq!(small.state.ranges(), ["bytes=0-"]);
    }

    /// A film that is gone on with in its middle: a glance at its beginning,
    /// its index, and the place itself, one after the other.
    #[test]
    fn a_film_that_is_gone_on_with_asks_for_little_on_the_way() {
        let data = pattern(3 << 20);
        let server = TestServer::start(vec![("/b.mkv", data.clone())], ServerOptions::default());
        let config = HttpConfig {
            stream: StreamHints {
                start_secs: 100.0,
                ..StreamHints::default()
            },
            ..blocks(256 << 10, 16)
        };
        let mut r = HttpRangeReader::open(&server.url("/b.mkv"), config).unwrap();
        let mut head = [0u8; 9000];
        r.read_exact(&mut head).unwrap();
        assert!(head[..] == data[..head.len()]);
        let index = data.len() - 1000;
        r.seek(SeekFrom::Start(index as u64)).unwrap();
        let mut b = [0u8; 900];
        r.read_exact(&mut b).unwrap();
        assert!(b[..] == data[index..index + 900]);
        r.seek(SeekFrom::Start(1 << 20)).unwrap();
        r.stats_handle().reads_on();
        let mut film = vec![0u8; 1 << 20];
        r.read_exact(&mut film).unwrap();
        assert!(film[..] == data[1 << 20..2 << 20]);
        let last = format!("bytes={}-{}", data.len() - (256 << 10), data.len() - 1);
        let asked = server.state.ranges();
        assert_eq!(asked, ["bytes=0-65535", &last, "bytes=1048576-"]);
        // What it did not see of the first block comes when it is read.
        r.seek(SeekFrom::Start(65_000)).unwrap();
        r.read_exact(&mut head).unwrap();
        assert!(head[..] == data[65_000..65_000 + head.len()]);
    }

    /// Servers that are particular: one that takes a range of everything for
    /// none, and one that answers one request at a time. Both were played
    /// before, with their index.
    #[test]
    fn particular_servers_are_opened_all_the_same() {
        let data = pattern(40 << 20);
        let (whole, single) = (ServerOptions::default(), ServerOptions::default());
        let whole = ServerOptions {
            whole_from_zero: true,
            ..whole
        };
        let single = ServerOptions {
            one_at_a_time: true,
            ..single
        };
        for options in [whole, single] {
            let server = TestServer::start(vec![("/b.mkv", data.clone())], options);
            let config = HttpConfig {
                goes_on: true,
                ..blocks(64 << 10, 32)
            };
            let HttpSource::Ranged(mut r) =
                open_http_source(&server.url("/b.mkv"), config).unwrap()
            else {
                panic!("it knows ranges");
            };
            let at = data.len() - 300_000;
            let mut index = vec![0u8; 200_000];
            r.seek(SeekFrom::Start(at as u64)).unwrap();
            r.read_exact(&mut index).unwrap();
            assert!(index[..] == data[at..at + index.len()]);
            r.seek(SeekFrom::Start(0)).unwrap();
            r.stats_handle().reads_on();
            let mut film = vec![0u8; 6 << 20];
            r.read_exact(&mut film).unwrap();
            assert!(film[..] == data[..film.len()]);
        }
    }

    /// Whoever opens a source with its index in the middle, or reads on there
    /// without a word, gets its stream there in the end.
    #[test]
    fn what_goes_on_elsewhere_while_it_opens_takes_the_stream_along() {
        let data = pattern(900 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let config = HttpConfig {
            goes_on: true,
            ..blocks(4096, 256)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), config).unwrap();
        r.seek(SeekFrom::Start(400 * 4096)).unwrap();
        let mut film = vec![0u8; 300 * 4096];
        for part in film.chunks_mut(4096) {
            r.read_exact(part).unwrap();
        }
        assert!(film[..] == data[400 * 4096..400 * 4096 + film.len()]);
        let asked = server.state.ranges();
        assert!(!r.opening && asked.len() < 12, "{asked:?}");
        assert!(
            asked[1..].iter().any(|range| range.ends_with('-')),
            "{asked:?}"
        );
    }

    #[test]
    fn disk_look_ahead_streams_past_the_ram_window() {
        let dir = TestDir::new("http-ahead");
        let data = pattern(80 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), with_disk(&dir, 4096, 8, 64)).unwrap();
        let shared = r.shared.clone();
        // 4 blocks ahead in RAM, plus half the 64-block disk ring.
        assert_eq!((shared.ahead, shared.stream_ahead), (4, 36));
        let mut b = vec![0u8; 2 * 4096];
        r.read_exact(&mut b).unwrap(); // blocks 0-1 from the probe
                                       // The reader rests on block 1: the stream fills 2..=37 and stops.
        assert!(eventually(|| shared.lock().next == 38));
        std::thread::sleep(Duration::from_millis(50));
        {
            let st = shared.lock();
            assert_eq!(st.next, 38, "backpressure at the disk look-ahead");
            // Hot RAM holds the probe and the RAM window, nothing evicted.
            let mut ram: Vec<u64> = st.blocks.keys().copied().collect();
            ram.sort_unstable();
            assert_eq!(ram, (0..=5).collect::<Vec<_>>());
        }
        {
            let disk = shared.disk();
            let disk = disk.as_ref().unwrap();
            assert!((6..=37).all(|b| disk.contains(b)));
            assert!((0..=5).all(|b| !disk.contains(b)));
        }
        let s = r.stats();
        assert_eq!(s.prefetch_ahead_bytes, 36 * 4096, "{s:?}");
        assert_eq!(s.ram_cached_bytes, 6 * 4096, "{s:?}");
        assert_eq!(s.disk_cached_bytes, 32 * 4096, "{s:?}");
        // Reading on is served from RAM and disk; the one stream continues.
        let rest = read_all(&mut r, 3000);
        assert!(rest[..] == data[2 * 4096..]);
        assert_eq!(
            server.state.ranges(),
            vec!["bytes=0-8191".to_string(), "bytes=8192-".to_string()]
        );
        assert!(r.stats().disk_hits >= 32, "{:?}", r.stats());
        assert!(r.cached_blocks() <= 8);
    }

    #[test]
    fn stream_reads_through_helper_claims_and_short_cached_runs() {
        let data = pattern(40 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = HttpConfig {
            parallel_connections: 2,
            ..blocks(4096, 64)
        };
        let r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        let shared = r.shared.clone();
        assert_eq!(shared.helpers, 1);
        let bs = 4096usize;
        let block_of = |b: u64| data[b as usize * bs..(b as usize + 1) * bs].to_vec();
        {
            let mut st = shared.lock();
            // A helper still waiting on its first byte for blocks 5..=12...
            st.generation += 1;
            let generation = st.generation;
            st.claims.push(Claim {
                generation,
                first: 5,
                last: 12,
            });
            // ...a short cached run (not worth a reconnect)...
            for b in 15..=17 {
                st.insert(b, block_of(b));
            }
            // ...and a long one (worth it).
            for b in 20..=29 {
                st.insert(b, block_of(b));
            }
            st.target = Some(2);
            st.window_start = 2;
            st.next = 2;
            st.consumer = 2;
        }
        // The primary stream alone (no helper threads).
        let s = shared.clone();
        let worker = std::thread::spawn(move || prefetch_main(s, 0));
        shared.cond.notify_all();
        assert!(eventually(|| shared.lock().target.is_none()), "reached EOF");
        assert_eq!(
            server.state.ranges(),
            vec![
                "bytes=0-8191".to_string(),
                // Straight through the claimed and the short cached blocks...
                "bytes=8192-".to_string(),
                // ...and past the long cached run only.
                format!("bytes={}-", 30 * 4096),
            ]
        );
        {
            let st = shared.lock();
            for b in 0..40 {
                let blk = st.blocks.get(&b).unwrap_or_else(|| panic!("block {b}"));
                assert!(blk[..] == data[b as usize * bs..][..blk.len()], "block {b}");
            }
        }
        shared.lock().shutdown = true;
        shared.cond.notify_all();
        worker.join().unwrap();
    }

    #[test]
    fn prewarmed_head_opens_without_a_request() {
        let data = pattern(100 * 4096);
        let server = TestServer::start(vec![("/pw", data.clone())], ServerOptions::default());
        let url = server.url("/pw?token=PREWARMSECRET");
        let came = prewarm_head(&url, &HttpConfig::default(), 3 * 4096 + 100).unwrap();
        assert_eq!(came, 3 * 4096 + 100);
        assert_eq!(server.state.gets.load(Ordering::SeqCst), 1);

        let mut r = HttpRangeReader::open(&url, blocks(4096, 16)).unwrap();
        assert_eq!(
            r.content_length(),
            data.len() as u64,
            "total from Content-Range"
        );
        assert_eq!(r.http_requests(), 0, "no probe");
        assert_eq!(r.cached_blocks(), 3, "whole blocks of the head");
        let mut b = vec![0u8; 3 * 4096];
        r.read_exact(&mut b).unwrap();
        assert!(b == data[..3 * 4096]);
        assert_eq!(
            server.state.gets.load(Ordering::SeqCst),
            1,
            "served from the head"
        );
        assert_eq!(r.stats().total_downloaded_bytes, 0);
        // The rest still streams correctly.
        assert!(read_all(&mut r, 5000) == data[3 * 4096..]);
        drop(r);

        // Consumed: a second open probes as usual.
        let gets = server.state.gets.load(Ordering::SeqCst);
        let r = HttpRangeReader::open(&url, blocks(4096, 16)).unwrap();
        assert_eq!(r.http_requests(), 1);
        assert_eq!(server.state.gets.load(Ordering::SeqCst), gets + 1);
        drop(r);

        // Other headers: not the same request, no hit.
        let with_key = HttpConfig {
            headers: vec![("X-Key".into(), "a".into())],
            ..blocks(4096, 16)
        };
        prewarm_head(&url, &with_key, 8192).unwrap();
        let r = HttpRangeReader::open(&url, blocks(4096, 16)).unwrap();
        assert_eq!(r.http_requests(), 1, "headers differ");
        // Same headers (case and spacing aside): hit.
        let same = HttpConfig {
            headers: vec![(" x-key ".into(), "a".into())],
            ..blocks(4096, 16)
        };
        let r = HttpRangeReader::open(&url, same).unwrap();
        assert_eq!(r.http_requests(), 0);
    }

    fn warm(len: usize, at: Instant) -> Prewarmed {
        Prewarmed {
            total_len: 1 << 20,
            blocks: vec![vec![7; len]],
            final_url: Url::parse("http://127.0.0.1/v").unwrap(),
            cookies: Cookies::default(),
            stored_at: at,
        }
    }

    #[test]
    fn prewarm_cache_expires_and_evicts() {
        let key = |n: u8| (format!("http://h/{n}"), 0u64);
        let t0 = Instant::now();
        let mut c = PrewarmCache::new(2, 100, Duration::from_secs(10));
        // TTL.
        c.insert(key(1), warm(10, t0), t0);
        assert!(
            c.take(&key(1), t0 + Duration::from_secs(11)).is_none(),
            "expired"
        );
        c.insert(key(1), warm(10, t0), t0);
        assert_eq!(
            c.take(&key(1), t0 + Duration::from_secs(9))
                .unwrap()
                .bytes(),
            10
        );
        assert!(c.take(&key(1), t0).is_none(), "consumed");
        // Entry count: the oldest goes.
        for n in 1..=3 {
            c.insert(key(n), warm(10, t0), t0);
        }
        assert!(c.take(&key(1), t0).is_none());
        assert!(c.take(&key(2), t0).is_some() && c.take(&key(3), t0).is_some());
        // Byte budget.
        c.insert(key(1), warm(60, t0), t0);
        c.insert(key(2), warm(60, t0), t0);
        assert!(c.take(&key(1), t0).is_none(), "over 100 bytes");
        assert!(c.take(&key(2), t0).is_some());
        // Too large or empty: not kept; re-inserting replaces.
        c.insert(key(1), warm(101, t0), t0);
        c.insert(key(2), warm(0, t0), t0);
        assert_eq!(c.bytes(), 0);
        c.insert(key(3), warm(5, t0), t0);
        c.insert(key(3), warm(6, t0), t0);
        assert_eq!((c.entries.len(), c.bytes()), (1, 6));
        // Keys separate headers.
        assert_ne!(
            prewarm_key("u", &[]),
            prewarm_key("u", &[("a".into(), "b".into())])
        );
        assert_eq!(
            prewarm_key("u", &[("A".into(), "b".into()), ("c".into(), "d".into())]),
            prewarm_key("u", &[("c".into(), "d ".into()), ("a".into(), "b".into())])
        );
    }

    #[test]
    fn stream_reconnects_through_repeated_drops() {
        let data = pattern(60 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        let mut b = vec![0u8; 4096];
        r.read_exact(&mut b).unwrap();
        // Four drops in a row before a single block arrives: more than
        // `max_retries` (3), within the connection budget (5).
        server.state.cut_after.store(100, Ordering::SeqCst);
        server.state.cut_gets.store(4, Ordering::SeqCst);
        let rest = read_all(&mut r, 7000);
        assert!(rest == data[4096..], "data differs after reconnecting");
        assert!(
            r.shared.fetcher.client_resets.load(Ordering::Relaxed) >= 1,
            "client rebuilt after repeated drops"
        );
    }

    #[test]
    fn reads_recover_after_a_failed_stream() {
        let data = pattern(40 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = HttpConfig {
            max_retries: 0,
            ..blocks(4096, 16)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        let mut b = vec![0u8; 4096];
        r.read_exact(&mut b).unwrap();
        server.state.cut_after.store(100, Ordering::SeqCst);
        server.state.cut_gets.store(1, Ordering::SeqCst);
        let mut out = b.clone();
        let mut failed = false;
        // Block-sized reads: each touches one block, so its error surfaces.
        let mut buf = vec![0u8; 4096];
        while out.len() < data.len() {
            match r.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(_) => {
                    // No retries: the drop surfaces, then reading resumes.
                    failed = true;
                    r.clear_failed();
                }
            }
        }
        assert!(failed, "the drop was reported");
        assert!(out == data);
        assert!(r.shared.fetcher.client_resets.load(Ordering::Relaxed) >= 1);
        let s = r.stats();
        assert!(s.connection_resets >= 1, "{s:?}");
        assert_eq!(s.retries, 0, "retries are off: {s:?}");
        assert!(s.failed_requests >= 1, "the reported drop: {s:?}");
    }

    #[test]
    fn config_defaults_keep_new_features_off() {
        let cfg = HttpConfig::default();
        assert_eq!(cfg.disk_cache_bytes, 0);
        assert_eq!(cfg.disk_cache_dir, None);
        assert_eq!(cfg.parallel_connections, 1);
        assert!(cfg.cancel.is_none());
    }

    fn auth_config() -> HttpConfig {
        HttpConfig {
            headers: vec![
                ("Authorization".into(), "Bearer SECRET".into()),
                ("Cookie".into(), "s=SECRET".into()),
                ("X-Api-Key".into(), "SECRET".into()),
                ("Referer".into(), "https://app.example/".into()),
            ],
            ..small_blocks()
        }
    }

    fn carries_secret(req: &crate::io::test_server::SeenRequest) -> bool {
        req.headers.values().any(|v| v.contains("SECRET"))
    }

    #[test]
    fn redirect_to_another_origin_drops_credentials() {
        let data = pattern(20_000);
        let cdn = TestServer::start(vec![("/file.bin", data.clone())], ServerOptions::default());
        let origin = TestServer::start(
            vec![],
            ServerOptions {
                redirects: vec![("/v.bin".into(), cdn.url("/file.bin?sig=1"))],
                ..ServerOptions::default()
            },
        );
        let mut r = HttpRangeReader::open(&origin.url("/v.bin"), auth_config()).unwrap();
        let mut out = vec![0u8; data.len()];
        r.read_exact(&mut out).unwrap();
        assert_eq!(out, data);
        // The origin got the credentials; the CDN, on another port, never.
        assert!(origin.state.seen().iter().all(carries_secret));
        let cdn_seen = cdn.state.seen();
        assert!(!cdn_seen.is_empty());
        assert!(cdn_seen.iter().all(|q| !carries_secret(q)), "{cdn_seen:?}");
        assert!(cdn_seen
            .iter()
            .all(|q| q.method == "GET" && q.headers.contains_key("referer")));
        // Later requests go straight to the remembered CDN URL.
        assert_eq!(origin.state.seen().len(), 1);
        let film = crate::io::FilmFile::new(Some(&r.stats_handle()), None).unwrap();
        let (at, bytes) = film.led_to().unwrap();
        assert_eq!((at.path(), bytes), ("/file.bin", 20_000));
        assert_eq!(
            crate::io::FilmFile::local("/film.mkv".into()).led_to(),
            None
        );
    }

    /// A service's addresses expire. The film goes on from the next one its
    /// link leads to, as often as that happens.
    #[test]
    fn a_film_outlives_the_addresses_its_link_leads_to() {
        use std::io::{BufRead, Write};
        let data = pattern(200_000);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::<String>::new()));
        let (log, film) = (asked.clone(), data.clone());
        std::thread::spawn(move || {
            let mut good_for = HashMap::<String, u32>::new();
            let mut address = 0;
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let lines = std::io::BufReader::new(stream.try_clone().unwrap()).lines();
                let head: Vec<String> = lines
                    .map_while(std::io::Result::ok)
                    .take_while(|l| !l.is_empty())
                    .collect();
                let path = head[0].split(' ').nth(1).unwrap().to_owned();
                log.lock().unwrap().push(path.clone());
                let uses = good_for.entry(path.clone()).or_default();
                *uses += 1;
                let (status, more, body) = if path == "/film" {
                    address += 1;
                    let to = format!("Location: /at/{address}\r\n");
                    ("302 Found", to, &[][..])
                } else if *uses > 3 {
                    ("403 Forbidden", String::new(), &[][..])
                } else {
                    let range = head.iter().find_map(|l| l.split_once("bytes="));
                    let (from, to) = range.unwrap().1.split_once('-').unwrap();
                    let from: usize = from.parse().unwrap();
                    let to = to
                        .parse()
                        .map_or(film.len(), |t: usize| t + 1)
                        .min(film.len());
                    // (Not all of it: the next part takes another request.)
                    let to = to.min(from + 40_000);
                    let range =
                        format!("Content-Range: bytes {from}-{}/{}\r\n", to - 1, film.len());
                    ("206 Partial Content", range, &film[from..to])
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\n{more}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&[head.as_bytes(), body].concat());
            }
        });
        let config = HttpConfig {
            start_at: Some(format!("{base}/at/0")),
            ..small_blocks()
        };
        let mut r = HttpRangeReader::open(&format!("{base}/film"), config).unwrap();
        // Forwards, back to the start, and forwards again.
        for _ in 0..3 {
            let mut out = vec![0u8; data.len()];
            r.seek(SeekFrom::Start(0)).unwrap();
            r.read_exact(&mut out).unwrap();
            assert!(out == data);
        }
        let asked = asked.lock().unwrap();
        assert_eq!(asked[0], "/at/0", "nobody asks the link where it leads");
        let links = asked.iter().filter(|p| *p == "/film").count();
        assert!(links >= 2, "{asked:?}");
    }

    #[test]
    fn redirect_on_the_same_origin_keeps_credentials() {
        let data = pattern(9_000);
        let server = TestServer::start(
            vec![("/real.bin", data.clone())],
            ServerOptions {
                required_header: Some(("authorization".into(), "Bearer SECRET".into())),
                redirects: vec![("/v.bin".into(), "/real.bin?sig=2".into())],
                ..ServerOptions::default()
            },
        );
        let mut r = HttpRangeReader::open(&server.url("/v.bin"), auth_config()).unwrap();
        let mut out = vec![0u8; data.len()];
        r.read_exact(&mut out).unwrap();
        assert_eq!(out, data);
        let seen = server.state.seen();
        assert!(seen.iter().any(|q| q.path == "/real.bin"));
        assert!(seen.iter().all(carries_secret));
    }

    /// Regression: after a reconnect whoever read beside the film asked the reader that was
    /// closed, which has nothing any more.
    #[test]
    fn a_handle_goes_with_the_film_to_its_new_connection() {
        let data = pattern(40_000);
        let server = TestServer::start(vec![("/v.bin", data.clone())], ServerOptions::default());
        let open = || {
            let mut r = HttpRangeReader::open(&server.url("/v.bin"), small_blocks()).unwrap();
            r.read_exact(&mut [0; 100]).unwrap();
            r
        };
        let first = open();
        let film = first.stats_handle();
        let beside = film.clone();
        let (mut side, _) = beside.side_reader(false);
        assert!(beside.at_hand(0..100));
        drop(first);
        assert!(!beside.at_hand(0..100));
        beside.hand_over(vec![(0, Arc::new(vec![0; 1000]))]);
        assert_eq!(beside.stats().ram_cached_bytes, 0, "nobody would read it");
        let second = open();
        film.follow(&second.stats_handle());
        assert!(beside.at_hand(0..100));
        let gets = server.state.gets.load(Ordering::SeqCst);
        let mut some = [0; 100];
        side.read_exact(&mut some).unwrap();
        assert_eq!(some, data[..100]);
        assert_eq!(
            server.state.gets.load(Ordering::SeqCst),
            gets,
            "it was here"
        );
        // What it loads itself comes over the same line, and is counted there.
        let before = film.stats().total_downloaded_bytes;
        side.seek(SeekFrom::Start(30_000)).unwrap();
        side.read_exact(&mut some).unwrap();
        assert_eq!(some, data[30_000..30_100]);
        assert!(film.stats().total_downloaded_bytes >= before + 100);
    }

    #[test]
    fn retry_after_is_honoured_and_redirect_errors_stay_private() {
        assert!(matches!(
            Failure::Throttled("x".into(), Duration::from_secs(1)),
            Failure::Throttled(..)
        ));
        let server = TestServer::start(
            vec![],
            ServerOptions {
                redirects: vec![(
                    "/loop".into(),
                    "ftp://elsewhere.example/x?token=SECRET".into(),
                )],
                ..ServerOptions::default()
            },
        );
        let e = HttpRangeReader::open(&server.url("/loop"), small_blocks()).unwrap_err();
        let msg = e.to_string();
        assert!(msg.contains("unsupported scheme"), "{msg}");
        assert!(!msg.contains("SECRET"), "{msg}");
    }

    #[test]
    fn cancel_interrupts_a_stalled_read_and_drop() {
        let data = pattern(64 * 4096);
        let server = TestServer::start(vec![("/v.bin", data.clone())], ServerOptions::default());
        let cancel = CancelToken::new();
        let cfg = HttpConfig {
            cancel: Some(cancel.clone()),
            ..blocks(4096, 64)
        };
        let mut r = HttpRangeReader::open(&server.url("/v.bin"), cfg).unwrap();
        let mut b = vec![0u8; 8192];
        r.read_exact(&mut b).unwrap();
        // Every later body stalls for 20 s after its first block.
        server.state.stall_secs.store(20, Ordering::SeqCst);
        server.state.stall_after.store(4096, Ordering::SeqCst);
        let worker = std::thread::spawn(move || {
            let mut buf = vec![0u8; 4096];
            let started = Instant::now();
            let mut result = Ok(0);
            for _ in 0..60 {
                result = r.read(&mut buf);
                if result.is_err() {
                    break;
                }
            }
            let read_for = started.elapsed();
            let dropped = Instant::now();
            drop(r);
            (result.is_err(), read_for, dropped.elapsed())
        });
        std::thread::sleep(Duration::from_millis(500));
        let cancelled_at = Instant::now();
        cancel.cancel();
        let (failed, _, drop_took) = worker.join().unwrap();
        assert!(failed, "the stalled read gives up");
        assert!(
            cancelled_at.elapsed() < Duration::from_secs(2),
            "{:?}",
            cancelled_at.elapsed()
        );
        assert!(drop_took < Duration::from_secs(1), "{drop_took:?}");
        server.state.stall_after.store(0, Ordering::SeqCst);
    }

    #[test]
    fn cancel_interrupts_an_open_to_a_hung_server() {
        let server = TestServer::start(vec![("/v.bin", pattern(10_000))], ServerOptions::default());
        server.state.hang.store(true, Ordering::SeqCst);
        let cancel = CancelToken::new();
        let cfg = HttpConfig {
            cancel: Some(cancel.clone()),
            ..small_blocks()
        };
        let url = server.url("/v.bin");
        let opener = std::thread::spawn(move || HttpRangeReader::open(&url, cfg).map(|_| ()));
        std::thread::sleep(Duration::from_millis(300));
        let at = Instant::now();
        cancel.cancel();
        let r = opener.join().unwrap();
        assert!(r.unwrap_err().to_string().contains("cancelled"));
        assert!(at.elapsed() < Duration::from_secs(1), "{:?}", at.elapsed());
        server.state.hang.store(false, Ordering::SeqCst);
    }

    /// Regression: a link that took the connection and never answered held
    /// the opening screen for a minute.
    #[test]
    fn an_open_gives_up_on_a_silent_server_but_not_on_a_slow_one() {
        let server = TestServer::start(vec![("/v.bin", pattern(10_000))], ServerOptions::default());
        let cancel = CancelToken::new();
        cancel.limit_answers(Some(Duration::from_millis(600)));
        let cfg = || HttpConfig {
            cancel: Some(cancel.clone()),
            ..small_blocks()
        };
        let state = &server.state;
        state.hang.store(true, Ordering::SeqCst);
        for path in ["/v.bin", "/v.m3u8", "/v.mpd"] {
            let started = Instant::now();
            let e = crate::demux::open_http(&server.url(path), cfg());
            let e = e.err().expect("silent");
            assert!(matches!(e, PlayerError::Network(_)), "{e}");
            assert!(e.to_string().contains("no answer"), "{e}");
            assert!(started.elapsed() < Duration::from_secs(2));
        }
        // Slow, but it answers within the limit.
        let late = Arc::clone(state);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            late.hang.store(false, Ordering::SeqCst);
        });
        assert!(HttpRangeReader::open(&server.url("/v.bin"), cfg()).is_ok());
        // Without a limit (once playback started) it is waited for.
        cancel.limit_answers(None);
        let late = Arc::clone(state);
        late.hang.store(true, Ordering::SeqCst);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1200));
            late.hang.store(false, Ordering::SeqCst);
        });
        assert!(HttpRangeReader::open(&server.url("/v.bin"), cfg()).is_ok());
    }

    /// Regression: after a short outage the read-ahead started again only
    /// once the reader had drained the buffer.
    #[test]
    fn a_failed_stream_starts_again_while_the_buffer_lasts() {
        let data = pattern(100 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = HttpConfig {
            max_retries: 0,
            ..blocks(4096, 64)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        // The stream breaks off after 20 blocks and every retry fails.
        let state = &server.state;
        state.cut_after.store(20 * 4096, Ordering::SeqCst);
        state.cut_gets.store(1, Ordering::SeqCst);
        state.fail_gets.store(0, Ordering::SeqCst);
        let mut b = vec![0u8; 4096];
        r.read_exact(&mut b).unwrap();
        r.read_exact(&mut b).unwrap();
        let shared = Arc::clone(&r.shared);
        assert!(eventually(|| shared.lock().next >= 20));
        state.fail_gets.store(1000, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !shared.lock().stream_failed() {
            assert!(Instant::now() < deadline, "the stream never failed");
            std::thread::sleep(Duration::from_millis(20));
        }
        // The server is back; the reader is still inside what it has.
        state.fail_gets.store(0, Ordering::SeqCst);
        let gets = state.gets.load(Ordering::SeqCst);
        let mut out = data[..2 * 4096].to_vec();
        while state.gets.load(Ordering::SeqCst) == gets {
            assert!(out.len() < 18 * 4096, "nothing asked for until it ran dry");
            r.read_exact(&mut b).unwrap();
            out.extend_from_slice(&b);
            std::thread::sleep(Duration::from_millis(200));
        }
        out.extend(read_all(&mut r, 5000));
        assert!(out == data, "data differs after the restart");
    }

    /// Regression: with the disk full, blocks sent there were lost and
    /// downloaded again and again.
    #[test]
    fn a_disk_cache_that_cannot_write_does_not_multiply_the_download() {
        let dir = TestDir::new("http-full");
        let data = pattern(600 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = with_disk(&dir, 4096, 16, 256);
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        let full = DiskCache::new(&dir.0, 4096, 256 * 4096).unwrap();
        let full = Arc::new(full.refusing_writes());
        r.shared.lock().disk = Some(Arc::clone(&full));
        *r.shared.disk.write().unwrap() = Some(full);
        let mut out = Vec::new();
        let mut buf = vec![0u8; 4096];
        loop {
            let n = r.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            out.extend_from_slice(&buf[..n]);
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(out == data);
        let sent = r.http_requests();
        assert!(sent <= 6, "{sent} requests for one pass");
    }

    #[test]
    fn unreachable_server_fails_after_one_open() {
        // A port nobody listens on: refused at once, retried within the
        // budget, then reported (no second open of the URL).
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            l.local_addr().unwrap().port()
        };
        let started = Instant::now();
        let cfg = HttpConfig {
            max_retries: 1,
            ..small_blocks()
        };
        let e = crate::demux::open_http(&format!("http://127.0.0.1:{port}/v.mkv"), cfg)
            .err()
            .expect("unreachable");
        assert!(matches!(e, PlayerError::Network(_)), "{e}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    /// Regression: after a jump into what the disk held, nothing more was
    /// loaded until all of that was used up.
    #[test]
    fn a_jump_into_the_disk_cache_loads_on() {
        let dir = TestDir::new("http-jump");
        let data = pattern(200 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), with_disk(&dir, 4096, 8, 64)).unwrap();
        let mut b = vec![0u8; 4 * 4096];
        r.read_exact(&mut b[..2 * 4096]).unwrap();
        r.read_exact(&mut b[..4096]).unwrap();
        assert!(eventually(|| r.shared.lock().next >= 38));
        let gets = server.state.gets.load(Ordering::SeqCst);
        r.stats_handle().reads_on();
        r.seek(SeekFrom::Start(20 * 4096)).unwrap();
        r.read_exact(&mut b).unwrap();
        assert!(b == data[20 * 4096..24 * 4096]);
        assert!(
            eventually(|| r.shared.lock().next >= 50),
            "{}",
            r.shared.lock().next
        );
        assert_eq!(
            server.state.gets.load(Ordering::SeqCst),
            gets,
            "the same connection"
        );
    }

    /// Regression: how far away a place is was told by how fast memory gave
    /// what the system had taken in, a hundred times the line.
    #[test]
    fn a_place_the_line_brings_late_is_asked_for() {
        let data = pattern(300 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 64)).unwrap();
        let mut b = vec![0u8; 4096];
        for _ in 0..8 {
            r.read_exact(&mut b).unwrap();
        }
        assert!(eventually(|| r.shared.lock().next >= 50));
        r.shared.throughput_bps.store(1 << 40, Ordering::Relaxed);
        r.shared.line_bps.store(10 * 4096, Ordering::Relaxed);
        let next = r.shared.lock().next;
        let at = next + 30;
        r.stats_handle().reads_on();
        r.seek(SeekFrom::Start(at * 4096)).unwrap();
        r.read_exact(&mut b).unwrap();
        assert!(b == data[at as usize * 4096..][..4096]);
        let asked = format!("bytes={}-", at * 4096);
        assert!(
            server.state.ranges().contains(&asked),
            "{:?}",
            server.state.ranges()
        );
        // Not only after a jump the engine tells of.
        r.shared.line_bps.store(10 * 4096, Ordering::Relaxed);
        let st = r.shared.lock();
        assert!(r.long_wait(&st, st.next + 11) && !r.long_wait(&st, st.next + 9));
    }

    /// Regression: with nothing played in memory the block used longest ago
    /// went: the one that is needed next.
    #[test]
    fn with_nothing_behind_the_furthest_block_goes() {
        let mut st = bare_state(4);
        st.consumer = 10;
        for idx in 10..14 {
            st.insert(idx, vec![1]);
        }
        st.insert(9, vec![1]);
        let mut left: Vec<u64> = st.blocks.keys().copied().collect();
        left.sort_unstable();
        assert_eq!(left, [9, 10, 11, 12]);
        st.insert(40, vec![1]);
        assert!(st.blocks.contains_key(&40) && !st.blocks.contains_key(&9));
    }

    /// Regression: the connection that took the place of a silent one was
    /// another dead one, and nobody noticed until its request ran out.
    #[test]
    fn a_dead_connection_is_not_replaced_by_another() {
        let data = pattern(100 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let cfg = HttpConfig {
            cancel: Some(CancelToken::new()),
            // (A client of its own: others reset theirs.)
            timeout: Duration::from_millis(20_017),
            silent_after: Duration::from_millis(700),
            ..blocks(4096, 64)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), cfg).unwrap();
        let mut b = vec![0u8; 4096];
        r.read_exact(&mut b).unwrap();
        // The stream's connection falls silent, and a second one is idle.
        server.state.stall_secs.store(60, Ordering::SeqCst);
        server
            .state
            .stall_after
            .store(10 * 4096 + 100, Ordering::SeqCst);
        r.read_exact(&mut b).unwrap();
        assert!(eventually(|| r.shared.lock().next >= 12));
        server.state.stall_after.store(0, Ordering::SeqCst);
        assert!(r
            .shared
            .fetcher
            .try_blocks(0, 4095, 4096, &|n| vec![0; n])
            .is_ok());
        let connections = server.state.connections.load(Ordering::SeqCst);
        assert!(connections >= 2);
        server
            .state
            .dead_before
            .store(connections, Ordering::SeqCst);
        let t = Instant::now();
        assert!(read_all(&mut r, 4096) == data[2 * 4096..]);
        assert!(t.elapsed() < Duration::from_secs(6), "{:?}", t.elapsed());
    }

    /// Regression: when the disk was full its file stayed as large as it was
    /// for the rest of the film.
    #[test]
    fn a_disk_that_takes_no_more_gets_its_room_back() {
        let dir = TestDir::new("http-full");
        let data = pattern(200 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), with_disk(&dir, 4096, 8, 64)).unwrap();
        let mut b = vec![0u8; 20 * 4096];
        r.read_exact(&mut b).unwrap();
        assert!(r.stats().disk_capacity_bytes > 0);
        let failing = DiskCache::new(&dir.0, 4096, 64 * 4096)
            .unwrap()
            .refusing_writes();
        *r.shared.disk.write().unwrap() = Some(Arc::new(failing));
        let rest = read_all(&mut r, 4096);
        assert!(rest == data[20 * 4096..], "played on from memory");
        assert_eq!(r.stats().disk_capacity_bytes, 0);
        assert!(r.shared.lock().disk.is_none());
    }

    /// Regression: helpers shared the line with the stream from its first
    /// byte on, so each start and each jump took four times as long.
    #[test]
    fn helpers_stay_only_where_they_bring_more() {
        const MB: u64 = 1 << 20;
        let film = |takes: u64, rate: &dyn Fn(usize) -> u64| {
            let start = Instant::now();
            let (mut boost, mut loaded, mut most) = (Boost::default(), 0, 0);
            let mut at_first = None;
            for tenth in 0..100u32 {
                let now = start + Duration::from_millis(100) * tenth;
                let helpers = boost.helpers(now, loaded, takes, 3);
                if helpers > 0 {
                    at_first.get_or_insert(loaded);
                }
                most = most.max(helpers);
                loaded += rate(helpers) / 10;
            }
            (
                boost.helpers(start + Duration::from_secs(10), loaded, takes, 3),
                most,
                at_first,
            )
        };
        let run = |rate: &dyn Fn(usize) -> u64| film(0, rate);
        // The line is what holds it up: one is tried, and stops.
        assert_eq!(
            run(&|_| 4 * MB),
            (0, 1, Some(2 * MB + (4 * MB / 10 * 6 - 2 * MB)))
        );
        // The server gives each connection so much.
        assert_eq!(run(&|n| (n as u64 + 1) * 2 * MB).0, 3);
        // Two of them fill the line.
        assert_eq!(run(&|n| ((n as u64 + 1) * 2 * MB).min(6 * MB)).0, 2);
        assert_eq!(Boost::default().helpers(Instant::now(), 0, 0, 0), 0);
        // The stream alone brings twice what the film takes, or not quite.
        let each = |n: usize| (n as u64 + 1) * 2 * MB;
        assert_eq!(film(MB - MB / 10, &each).1, 0);
        assert_eq!(film(MB + MB / 4, &each).0, 3);
    }

    /// What was found out about the line outlives a jump: one that holds the
    /// film up by itself is not shared out again each time.
    #[test]
    fn helpers_that_brought_nothing_stay_away_after_a_jump() {
        let now = Instant::now();
        let found = Boost {
            allowed: 1,
            settled: Some(now),
            since: Some((now, 7)),
            before: 3.,
        };
        let soon = found.again(now + Duration::from_secs(5));
        assert_eq!(
            (soon.allowed, soon.settled, soon.since),
            (1, Some(now), None)
        );
        let late = found.again(now + HELP_KNOWN);
        assert_eq!((late.allowed, late.settled), (0, None));
        let untold = Boost {
            settled: None,
            ..found
        };
        assert_eq!(untold.again(now).allowed, 0);
    }

    /// Regression: a link that led to a notice after a while gave its bytes
    /// for those of the film.
    #[test]
    fn another_file_in_its_place_is_an_error() {
        let data = pattern(100 * 4096);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let mut r = HttpRangeReader::open(&server.url("/b"), blocks(4096, 16)).unwrap();
        let mut b = vec![0u8; 3 * 4096];
        r.read_exact(&mut b).unwrap();
        server.put("/b", Some(vec![7; 80 * 4096]));
        r.seek(SeekFrom::Start(60 * 4096)).unwrap();
        let e = r.read_exact(&mut b).unwrap_err();
        assert!(e.to_string().contains("another file"), "{e}");
        // The film's own, once it is there again.
        server.put("/b", Some(data.clone()));
        r.seek(SeekFrom::Start(70 * 4096)).unwrap();
        r.read_exact(&mut b).unwrap();
        assert!(b == data[70 * 4096..73 * 4096]);
    }

    /// With a disk cache memory is but the way there; without one it is all.
    #[test]
    fn memory_beside_a_disk_cache_is_small() {
        let dir = TestDir::new("http-small");
        let data = pattern(700 * 1024);
        let server = TestServer::start(vec![("/b", data.clone())], ServerOptions::default());
        let config = |disk: u64| HttpConfig {
            disk_cache_bytes: disk,
            disk_cache_dir: Some(dir.0.clone()),
            ..blocks(1024, 256)
        };
        let mut r = HttpRangeReader::open(&server.url("/b"), config(1024 * 1024)).unwrap();
        assert_eq!(r.stats().ram_capacity_bytes, 64 * 1024);
        assert_eq!(
            r.stats_handle().stream_lead_capacity_bytes(),
            (192 + 256) * 1024
        );
        assert!(read_all(&mut r, 5000) == data);
        assert!(r.cached_blocks() <= 64);
        let r = HttpRangeReader::open(&server.url("/b"), config(0)).unwrap();
        assert_eq!(r.stats().ram_capacity_bytes, 256 * 1024);
        assert_eq!(r.stats_handle().stream_lead_capacity_bytes(), 192 * 1024);
    }
}
