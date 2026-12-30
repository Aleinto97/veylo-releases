//! Playback-quality diagnostics: allocation-free telemetry the engine keeps
//! on its worker thread and publishes as one `Copy` snapshot
//! ([`PlaybackDiagnostics`], read with
//! [`PlayerHandle::diagnostics`](crate::engine::PlayerHandle::diagnostics)),
//! a one-line `key=value` summary for logs ([`format_diag_line`]) and an
//! opt-in per-frame JSONL trace ([`TraceSink`], `VEYLO_PLAYER_TRACE`).
//!
//! Nothing here ever carries a URL, host name, header, token, file path,
//! title or free-text error: only numbers, enums and static decoder labels
//! ([`decoder_label`]).

use std::fmt::Write as _;
use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use veylo_base::log;

use veylo_base::channel::{self, RecvTimeoutError, Sender, TrySendError};

use crate::{ColorSpace, TransferFunction};

/// Samples kept by a [`Ring`] (two seconds at 60 fps).
pub const DIAG_WINDOW: usize = 120;

/// Fixed-size ring of the newest [`DIAG_WINDOW`] samples. `Copy` and
/// allocation-free; non-finite samples are ignored.
#[derive(Clone, Copy, Debug)]
pub struct Ring {
    buf: [f32; DIAG_WINDOW],
    /// Index the next sample is written to.
    head: u16,
    /// Valid samples (`..=DIAG_WINDOW`).
    len: u16,
    /// Samples pushed since creation (keeps counting past the window).
    seq: u64,
}

impl Default for Ring {
    fn default() -> Self {
        Self::new()
    }
}

/// Two rings are equal when they hold the same samples in the same order
/// and have seen the same number of pushes (stale slots are ignored).
impl PartialEq for Ring {
    fn eq(&self, other: &Self) -> bool {
        if self.len != other.len || self.seq != other.seq {
            return false;
        }
        let (a, n, _) = self.tail();
        let (b, _, _) = other.tail();
        a[..usize::from(n)] == b[..usize::from(n)]
    }
}

impl Ring {
    pub const fn new() -> Self {
        Self {
            buf: [0.0; DIAG_WINDOW],
            head: 0,
            len: 0,
            seq: 0,
        }
    }

    /// Adds a sample, overwriting the oldest once full. NaN and infinities
    /// are dropped.
    pub fn push(&mut self, v: f32) {
        if !v.is_finite() {
            return;
        }
        self.buf[usize::from(self.head)] = v;
        self.head = ((usize::from(self.head) + 1) % DIAG_WINDOW) as u16;
        if usize::from(self.len) < DIAG_WINDOW {
            self.len += 1;
        }
        self.seq = self.seq.wrapping_add(1);
    }

    /// Valid samples in the window.
    pub fn len(&self) -> usize {
        usize::from(self.len)
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Samples pushed so far (a reader compares it with an earlier value to
    /// see how many of [`Ring::tail`]'s values are new).
    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// The valid samples oldest first in `[..len]` of the array (the rest
    /// is zero), their count and [`Ring::seq`].
    pub fn tail(&self) -> ([f32; DIAG_WINDOW], u16, u64) {
        let mut out = [0.0f32; DIAG_WINDOW];
        let len = usize::from(self.len);
        let start = (usize::from(self.head) + DIAG_WINDOW - len) % DIAG_WINDOW;
        for (i, slot) in out.iter_mut().take(len).enumerate() {
            *slot = self.buf[(start + i) % DIAG_WINDOW];
        }
        (out, self.len, self.seq)
    }

    /// Percentiles, maximum and mean of the window (all zero when empty).
    pub fn stats(&self) -> WindowStats {
        let (mut values, len, _) = self.tail();
        window_stats(&mut values[..usize::from(len)])
    }
}

/// Percentiles of `values` (reordered in place). Non-finite values never
/// reach a [`Ring`], and `total_cmp` keeps the selection well-defined anyway.
fn window_stats(values: &mut [f32]) -> WindowStats {
    let n = values.len();
    if n == 0 {
        return WindowStats::default();
    }
    let mut sum = 0.0f64;
    let mut max = f32::NEG_INFINITY;
    for &v in values.iter() {
        sum += f64::from(v);
        if v.total_cmp(&max).is_gt() {
            max = v;
        }
    }
    let p50 = nth(values, rank(n, 0.50));
    let p95 = nth(values, rank(n, 0.95));
    WindowStats {
        p50,
        p95,
        max,
        mean: (sum / n as f64) as f32,
        n: n as u16,
    }
}

/// Nearest-rank index of percentile `p` among `n` sorted values.
fn rank(n: usize, p: f64) -> usize {
    ((p * n as f64).ceil() as usize).clamp(1, n) - 1
}

fn nth(values: &mut [f32], k: usize) -> f32 {
    let (_, v, _) = values.select_nth_unstable_by(k, f32::total_cmp);
    *v
}

/// Summary of one [`Ring`] window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowStats {
    pub p50: f32,
    pub p95: f32,
    pub max: f32,
    pub mean: f32,
    /// Samples the figures are over.
    pub n: u16,
}

/// Why video frames were thrown away, by cause, since the engine started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DropCounters {
    /// Too late on the playback clock to be worth showing.
    pub late_sync: u64,
    /// Delivered, but the host had not taken the older frames (the frame
    /// channel was full and the oldest one was discarded).
    pub host_overflow: u64,
    /// Packets the decoder failed on.
    pub decode_error: u64,
    /// Queued pictures and packets flushed by a hardware-to-software switch.
    pub fallback_flush: u64,
    /// Pictures decoded before a seek target only to rebuild references.
    pub preroll_discarded: u64,
}

/// Which stream ran dry when playback re-buffered mid-stream.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RebufferCause {
    #[default]
    None,
    VideoStarved,
    AudioStarved,
    /// A dropped connection (the engine reconnects).
    Network,
}

impl RebufferCause {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::VideoStarved => "video",
            Self::AudioStarved => "audio",
            Self::Network => "network",
        }
    }
}

/// Start-up, seek and mid-stream re-buffering figures.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RebufferStats {
    /// Mid-stream re-buffers (start-up and seeks are not counted).
    pub count: u32,
    /// Time spent in finished re-buffers.
    pub total_ms: u64,
    /// Length of the re-buffer under way (0 when playing).
    pub current_ms: u32,
    pub last_cause: RebufferCause,
    /// Opening the engine to the first picture handed to the host.
    pub startup_ms: Option<u32>,
    /// The last seek to its first picture.
    pub last_seek_ms: Option<u32>,
    pub reconnect_attempts: u32,
    pub reconnect_successes: u32,
}

/// Why the engine left the hardware decoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FallbackReason {
    #[default]
    None,
    /// The VA-API session died (internal decoding error).
    SessionDead,
    /// Hardware errors in a row before the first picture.
    InitialFailures,
    /// The hardware decoder failed and no software decoder opened.
    NoSoftwareDecoder,
    /// Hardware decoding with CPU copy-out kept missing its frame time
    /// during normal playback (slow decodes and late drops in a row).
    HwReadbackTooSlow,
}

impl FallbackReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::SessionDead => "session_dead",
            Self::InitialFailures => "initial_failures",
            Self::NoSoftwareDecoder => "no_software_decoder",
            Self::HwReadbackTooSlow => "hw_readback_too_slow",
        }
    }
}

/// Video decoder health.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct DecoderDiag {
    /// The VA-API decoder is in use.
    pub hw_active: bool,
    /// Hardware decode errors.
    pub hw_faults: u32,
    /// Hardware errors in a row before the first picture (the newest run).
    pub initial_hw_failures: u32,
    pub fallback_reason: FallbackReason,
    /// Playback position of the switch to software.
    pub fallback_at_secs: f64,
    /// Pictures decoded before the switch to software.
    pub fallback_after_frames: u64,
    /// Surface memory ran out: the zero-copy queue holds one picture.
    pub zc_allocation_tight: bool,
}

/// Audio output health. Underrun figures only count while playing
/// mid-stream (not at the end of the stream, buffering or paused).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AudioDiag {
    /// Device callbacks that got no audio at all.
    pub underruns: u64,
    /// Device callbacks that got less audio than they asked for.
    pub short_callbacks: u64,
    /// Silence those callbacks played instead.
    pub underrun_ms: f32,
    /// Times the clock stepped to the audio instead of slewing.
    pub clock_snaps: u64,
    /// Timestamp gaps in the audio filled with silence.
    pub gap_fills: u64,
    pub gap_fill_ms: f32,
    /// Device / server latency of the last callback.
    pub device_latency_ms: f32,
    /// Write position to audible sample (device latency plus what the
    /// resampler and time-stretcher hold).
    pub output_latency_ms: f32,
    /// Audio queued and not yet handed to the device.
    pub buffered_ms: f32,
    /// Wall time between device callbacks.
    pub callback_interval: WindowStats,
    /// PulseAudio / PipeWire writes that found the server buffer nearly
    /// empty (a proxy for xruns).
    pub server_near_underruns: u64,
}

/// Queue depths now (and their limits).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct QueueDiag {
    /// Decoded pictures waiting for their time.
    pub video: u8,
    /// The most the picture queue may hold now.
    pub video_max: u8,
    /// Compressed video packets read ahead of a full picture queue.
    pub pending_packets: u16,
    pub pending_max: u16,
    /// Frames handed to the host and not taken yet.
    pub frame_channel: u8,
    pub audio_ms: f32,
    /// Audio the engine stops reading ahead at.
    pub audio_high_water_ms: f32,
    /// HTTP read-ahead cache in media seconds at the measured byte rate.
    pub http_ahead_secs: f32,
}

/// Picture format and HDR metadata of the newest decoded picture.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SourceColor {
    pub bit_depth: u8,
    pub full_range: bool,
    pub primaries: ColorSpace,
    pub transfer: TransferFunction,
    pub max_cll: u32,
    pub max_fall: u32,
    pub mastering_max_nits: u32,
    pub dolby_vision: bool,
}

/// One published diagnostics snapshot (about 4 per second while playing).
#[derive(Clone, Copy, Debug, Default)]
pub struct PlaybackDiagnostics {
    /// Bumped by every publish.
    pub seq: u64,
    /// Since the engine started.
    pub uptime_ms: u64,
    /// Median video packet duration: the per-picture time budget.
    pub content_frame_ms: f32,
    /// Wall time of each video decode call.
    pub decode_ms: WindowStats,
    /// How late each picture was handed to the host against the clock
    /// (negative: a little early).
    pub late_ms: WindowStats,
    /// Wall time between pictures handed to the host.
    pub deliver_interval_ms: WindowStats,
    /// The samples behind `decode_ms`, `deliver_interval_ms` and `late_ms`
    /// (for sparklines and whole-run statistics via [`Ring::seq`]).
    pub spark_decode: Ring,
    pub spark_deliver: Ring,
    pub spark_late: Ring,
    pub drops: DropCounters,
    pub rebuffer: RebufferStats,
    pub decoder: DecoderDiag,
    pub audio: AudioDiag,
    pub queues: QueueDiag,
    pub source: SourceColor,
}

/// Median of the last 16 samples, allocation-free.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Median16 {
    buf: [f32; 16],
    head: u8,
    len: u8,
}

impl Median16 {
    /// Adds a positive, finite sample (others are ignored).
    pub(crate) fn push(&mut self, v: f32) {
        if !(v.is_finite() && v > 0.0) {
            return;
        }
        self.buf[usize::from(self.head)] = v;
        self.head = (self.head + 1) % 16;
        self.len = (self.len + 1).min(16);
    }

    /// The median (upper median for an even count); 0 when empty.
    pub(crate) fn median(&self) -> f32 {
        let n = usize::from(self.len);
        if n == 0 {
            return 0.0;
        }
        let mut v = self.buf;
        let s = &mut v[..n];
        nth(s, n / 2)
    }
}

// ---------------------------------------------------------------------------
// Log line
// ---------------------------------------------------------------------------

/// Decoder labels that may appear in logs and traces.
const DECODER_LABELS: [&str; 8] = [
    "vaapi-h264",
    "vaapi-hevc",
    "vaapi-av1",
    "vaapi-vp9",
    "sw-h264",
    "sw-hevc",
    "sw-av1",
    "sw-vp9",
];

/// A static label for a decoder name (`vaapi-hevc (/dev/dri/..., vendor)`
/// becomes `vaapi-hevc`): one of the known labels, `none` for an empty
/// name, `other` for anything else. Nothing of `name` itself is returned.
pub fn decoder_label(name: &str) -> &'static str {
    let first = name.split_whitespace().next().unwrap_or("");
    if first.is_empty() {
        return "none";
    }
    DECODER_LABELS
        .iter()
        .find(|label| first.eq_ignore_ascii_case(label))
        .copied()
        .unwrap_or("other")
}

fn color_space_label(cs: ColorSpace) -> &'static str {
    match cs {
        ColorSpace::Bt709 => "bt709",
        ColorSpace::Bt601 => "bt601",
        ColorSpace::Bt2020 => "bt2020",
        ColorSpace::DolbyVisionIpt => "dv-ipt",
    }
}

fn transfer_label(t: TransferFunction) -> &'static str {
    match t {
        TransferFunction::Sdr => "sdr",
        TransferFunction::Pq => "pq",
        TransferFunction::Hlg => "hlg",
    }
}

/// Finite or 0, so the line never shows `NaN` / `inf`.
fn fin(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

/// One `key=value` line summarising `diag`: numbers, enum names and the
/// static [`decoder_label`] of `hwdec_name` only (never URLs, paths, titles
/// or error text).
pub fn format_diag_line(
    diag: &PlaybackDiagnostics,
    state_pos_secs: f64,
    fps_in: f32,
    hwdec_name: &str,
    http_stalls: u64,
) -> String {
    let mut s = String::with_capacity(512);
    let d = diag;
    let _ = write!(
        s,
        "pos={:.2} fps={:.2} budget={:.2} dec={} hw={} fb={} \
         decode_p50={:.2} decode_p95={:.2} decode_max={:.2} \
         late_p50={:.2} late_p95={:.2} late_max={:.2} \
         deliver_p50={:.2} deliver_p95={:.2} \
         drop_late={} drop_host={} drop_err={} drop_fb={} drop_preroll={} \
         rebuf={} rebuf_ms={} rebuf_now_ms={} rebuf_cause={} \
         startup_ms={} seek_ms={} reconnect={}/{} \
         hw_faults={} au_under={} au_short={} au_under_ms={:.1} au_snaps={} \
         au_gaps={} au_lat_ms={:.1} au_out_ms={:.1} au_buf_ms={:.0} au_cb_p95={:.1} \
         au_srv_near={} q_video={}/{} q_pend={}/{} q_chan={} http_ahead={:.1} http_stalls={} \
         src={}bit/{}/{}/{} cll={} fall={} dv={}",
        fin(state_pos_secs),
        fin(f64::from(fps_in)),
        fin(f64::from(d.content_frame_ms)),
        decoder_label(hwdec_name),
        u8::from(d.decoder.hw_active),
        d.decoder.fallback_reason.as_str(),
        fin(f64::from(d.decode_ms.p50)),
        fin(f64::from(d.decode_ms.p95)),
        fin(f64::from(d.decode_ms.max)),
        fin(f64::from(d.late_ms.p50)),
        fin(f64::from(d.late_ms.p95)),
        fin(f64::from(d.late_ms.max)),
        fin(f64::from(d.deliver_interval_ms.p50)),
        fin(f64::from(d.deliver_interval_ms.p95)),
        d.drops.late_sync,
        d.drops.host_overflow,
        d.drops.decode_error,
        d.drops.fallback_flush,
        d.drops.preroll_discarded,
        d.rebuffer.count,
        d.rebuffer.total_ms,
        d.rebuffer.current_ms,
        d.rebuffer.last_cause.as_str(),
        d.rebuffer.startup_ms.map_or(-1, i64::from),
        d.rebuffer.last_seek_ms.map_or(-1, i64::from),
        d.rebuffer.reconnect_successes,
        d.rebuffer.reconnect_attempts,
        d.decoder.hw_faults,
        d.audio.underruns,
        d.audio.short_callbacks,
        fin(f64::from(d.audio.underrun_ms)),
        d.audio.clock_snaps,
        d.audio.gap_fills,
        fin(f64::from(d.audio.device_latency_ms)),
        fin(f64::from(d.audio.output_latency_ms)),
        fin(f64::from(d.audio.buffered_ms)),
        fin(f64::from(d.audio.callback_interval.p95)),
        d.audio.server_near_underruns,
        d.queues.video,
        d.queues.video_max,
        d.queues.pending_packets,
        d.queues.pending_max,
        d.queues.frame_channel,
        fin(f64::from(d.queues.http_ahead_secs)),
        http_stalls,
        d.source.bit_depth,
        if d.source.full_range {
            "full"
        } else {
            "limited"
        },
        color_space_label(d.source.primaries),
        transfer_label(d.source.transfer),
        d.source.max_cll,
        d.source.max_fall,
        u8::from(d.source.dolby_vision),
    );
    s
}

// ---------------------------------------------------------------------------
// Frame trace
// ---------------------------------------------------------------------------

/// Environment variable naming the trace file (an absolute path that must
/// not exist yet).
pub const TRACE_ENV: &str = "VEYLO_PLAYER_TRACE";
/// Events buffered between the engine and the trace writer thread.
const TRACE_CHANNEL_DEPTH: usize = 4096;
/// The trace stops growing at this size.
pub const TRACE_MAX_BYTES: u64 = 64 << 20;
/// Idle time after which buffered trace lines are flushed to the file.
const TRACE_FLUSH_IDLE: Duration = Duration::from_millis(500);

/// What a [`TraceEvent`] records. `a` / `b` per kind:
/// `Decode` decode ms / frames out, `Deliver` interval ms / late ms,
/// `DropLate` late ms, `DropOverflow` frames discarded, `RebufferStart`
/// cause code (1 video, 2 audio, 3 network), `RebufferEnd` duration ms,
/// `Underrun` short callbacks / underrun ms, `ClockSnap` snaps,
/// `HwFallback` reason code / frames flushed, `Seek` target seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceKind {
    Decode,
    Deliver,
    DropLate,
    DropOverflow,
    RebufferStart,
    RebufferEnd,
    Underrun,
    ClockSnap,
    HwFallback,
    Seek,
}

impl TraceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Decode => "decode",
            Self::Deliver => "deliver",
            Self::DropLate => "drop_late",
            Self::DropOverflow => "drop_overflow",
            Self::RebufferStart => "rebuffer_start",
            Self::RebufferEnd => "rebuffer_end",
            Self::Underrun => "underrun",
            Self::ClockSnap => "clock_snap",
            Self::HwFallback => "hw_fallback",
            Self::Seek => "seek",
        }
    }
}

/// One trace record: numbers only.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TraceEvent {
    /// Nanoseconds since the sink opened.
    pub t_ns: u64,
    pub kind: TraceKind,
    /// Media time of the picture (or position) concerned.
    pub pts: f64,
    pub a: f32,
    pub b: f32,
    /// Decoded pictures queued.
    pub q: u8,
    /// Video packets read ahead.
    pub pend: u16,
}

/// Opt-in JSONL trace of per-frame events. [`TraceSink::record`] never
/// blocks or allocates: a full channel counts the event as dropped. A
/// `veylo-trace` thread formats the lines into one reused buffer. The file
/// is created fresh (never an existing file or a symlink), mode `0600`,
/// and capped at [`TRACE_MAX_BYTES`]. Its first line names the crate
/// version and the static decoder label, nothing about the source.
pub struct TraceSink {
    tx: Option<Sender<TraceEvent>>,
    dropped: Arc<AtomicU64>,
    origin: Instant,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for TraceSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TraceSink")
            .field("dropped", &self.dropped())
            .finish_non_exhaustive()
    }
}

impl TraceSink {
    /// The sink [`TRACE_ENV`] asks for, if any. Failures are logged without
    /// the path and leave tracing off.
    pub fn from_env(decoder_name: &str) -> Option<Self> {
        let path = std::env::var_os(TRACE_ENV)?;
        if path.is_empty() {
            return None;
        }
        match Self::open(Path::new(&path), decoder_name) {
            Ok(sink) => {
                log::info!("frame trace on");
                Some(sink)
            }
            Err(e) => {
                log::warn!("frame trace not started ({:?})", e.kind());
                None
            }
        }
    }

    /// Creates the trace file at the absolute `path` (which must not exist)
    /// and starts the writer thread.
    pub fn open(path: &Path, decoder_name: &str) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "trace path must be absolute",
            ));
        }
        let file = create_private(path)?;
        let mut out = BufWriter::with_capacity(64 << 10, file);
        let mut line = String::with_capacity(256);
        let _ = writeln!(
            line,
            "{{\"veylo_trace\":1,\"crate_version\":\"{}\",\"decoder\":\"{}\"}}",
            env!("CARGO_PKG_VERSION"),
            decoder_label(decoder_name),
        );
        out.write_all(line.as_bytes())?;
        let written = line.len() as u64;
        let (tx, rx) = channel::bounded::<TraceEvent>(TRACE_CHANNEL_DEPTH);
        let dropped = Arc::new(AtomicU64::new(0));
        let thread_dropped = Arc::clone(&dropped);
        let thread = std::thread::Builder::new()
            .name("veylo-trace".into())
            .spawn(move || {
                let mut written = written;
                let mut capped = false;
                loop {
                    let ev = match rx.recv_timeout(TRACE_FLUSH_IDLE) {
                        Ok(ev) => ev,
                        Err(RecvTimeoutError::Timeout) => {
                            let _ = out.flush();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    };
                    if capped {
                        thread_dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    line.clear();
                    format_event(&mut line, &ev);
                    if written + line.len() as u64 > TRACE_MAX_BYTES {
                        capped = true;
                        thread_dropped.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    if out.write_all(line.as_bytes()).is_err() {
                        capped = true;
                        continue;
                    }
                    written += line.len() as u64;
                }
                let _ = out.flush();
            })?;
        Ok(Self {
            tx: Some(tx),
            dropped,
            origin: Instant::now(),
            thread: Some(thread),
        })
    }

    /// Nanoseconds since the sink opened (for [`TraceEvent::t_ns`]).
    pub fn now_ns(&self) -> u64 {
        u64::try_from(self.origin.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    /// Queues `ev` without blocking; a full channel drops it.
    pub fn record(&self, ev: TraceEvent) {
        let Some(tx) = &self.tx else {
            return;
        };
        match tx.try_send(ev) {
            Ok(()) => {}
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Records an event stamped now.
    pub fn emit(&self, kind: TraceKind, pts: f64, a: f32, b: f32, q: u8, pend: u16) {
        self.record(TraceEvent {
            t_ns: self.now_ns(),
            kind,
            pts,
            a,
            b,
            q,
            pend,
        });
    }

    /// Events lost to a full channel or the size cap.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

impl Drop for TraceSink {
    fn drop(&mut self) {
        // Closing the channel ends the writer after it drained the rest.
        self.tx = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Creates `path` for writing: never an existing file, never through a
/// symlink, readable by the owner only.
fn create_private(path: &Path) -> io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC);
    }
    opts.open(path)
}

/// Appends `v` as a JSON number in its shortest form (`null` when not
/// finite).
fn json_num<T: std::fmt::Display>(out: &mut String, v: T, finite: bool) {
    if finite {
        let _ = write!(out, "{v}");
    } else {
        out.push_str("null");
    }
}

/// One JSONL line for `ev`.
fn format_event(out: &mut String, ev: &TraceEvent) {
    let _ = write!(
        out,
        "{{\"t\":{},\"k\":\"{}\",\"pts\":",
        ev.t_ns,
        ev.kind.as_str()
    );
    json_num(out, ev.pts, ev.pts.is_finite());
    out.push_str(",\"a\":");
    json_num(out, ev.a, ev.a.is_finite());
    out.push_str(",\"b\":");
    json_num(out, ev.b, ev.b.is_finite());
    let _ = writeln!(out, ",\"q\":{},\"p\":{}}}", ev.q, ev.pend);
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn ring_of(values: &[f32]) -> Ring {
        let mut r = Ring::new();
        for &v in values {
            r.push(v);
        }
        r
    }

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn empty_ring_has_zero_stats() {
        let r = Ring::new();
        assert!(r.is_empty());
        assert_eq!(r.len(), 0);
        assert_eq!(r.seq(), 0);
        assert_eq!(r.stats(), WindowStats::default());
        let (_, len, seq) = r.tail();
        assert_eq!((len, seq), (0, 0));
        assert_eq!(Ring::default(), r);
    }

    #[test]
    fn single_sample_is_every_statistic() {
        let s = ring_of(&[7.5]).stats();
        assert_eq!(
            s,
            WindowStats {
                p50: 7.5,
                p95: 7.5,
                max: 7.5,
                mean: 7.5,
                n: 1
            }
        );
    }

    #[test]
    fn percentiles_use_nearest_rank() {
        // 1..=100 shuffled: p50 = 50, p95 = 95, max = 100, mean = 50.5.
        let mut values: Vec<f32> = (1..=100).map(|v| v as f32).collect();
        values.reverse();
        values.swap(3, 77);
        let s = ring_of(&values).stats();
        assert_eq!(s.n, 100);
        assert!(close(s.p50, 50.0), "{s:?}");
        assert!(close(s.p95, 95.0), "{s:?}");
        assert!(close(s.max, 100.0), "{s:?}");
        assert!(close(s.mean, 50.5), "{s:?}");
        // Small windows: p95 of four values is the largest.
        let s = ring_of(&[4.0, 1.0, 3.0, 2.0]).stats();
        assert!(close(s.p50, 2.0) && close(s.p95, 4.0), "{s:?}");
    }

    #[test]
    fn ring_wraps_and_keeps_the_newest_window() {
        let mut r = Ring::new();
        for i in 0..(DIAG_WINDOW + 30) {
            r.push(i as f32);
        }
        assert_eq!(r.len(), DIAG_WINDOW);
        assert_eq!(r.seq(), (DIAG_WINDOW + 30) as u64);
        let (values, len, seq) = r.tail();
        assert_eq!(usize::from(len), DIAG_WINDOW);
        assert_eq!(seq, r.seq());
        // Oldest first: 30, 31, ..., 149.
        for (i, v) in values.iter().enumerate() {
            assert_eq!(*v, (i + 30) as f32);
        }
        let s = r.stats();
        assert_eq!(s.max, (DIAG_WINDOW + 29) as f32);
        assert!(close(s.mean, (30.0 + 149.0) / 2.0), "{s:?}");
        // Equality ignores stale slots but not order or history.
        let mut other = Ring::new();
        for i in 0..(DIAG_WINDOW + 30) {
            other.push(i as f32);
        }
        assert_eq!(r, other);
        other.push(1.0);
        assert_ne!(r, other);
    }

    #[test]
    fn non_finite_samples_are_ignored() {
        let mut r = ring_of(&[1.0, f32::NAN, 3.0, f32::INFINITY, f32::NEG_INFINITY, 2.0]);
        assert_eq!(r.len(), 3);
        assert_eq!(r.seq(), 3);
        let s = r.stats();
        assert!(s.p50.is_finite() && s.p95.is_finite() && s.mean.is_finite());
        assert!(close(s.p50, 2.0) && close(s.max, 3.0), "{s:?}");
        r.push(f32::NAN);
        assert_eq!(r.stats(), s);
        // The selection itself survives NaN too.
        let mut raw = [f32::NAN, 1.0, f32::NAN, 0.5];
        let st = window_stats(&mut raw);
        assert_eq!(st.n, 4);
    }

    #[test]
    fn median16_tracks_the_frame_budget() {
        let mut m = Median16::default();
        assert_eq!(m.median(), 0.0);
        m.push(-1.0);
        m.push(f32::NAN);
        m.push(0.0);
        assert_eq!(m.median(), 0.0);
        for _ in 0..20 {
            m.push(41.708);
        }
        m.push(83.4); // one long frame does not move it
        assert!(close(m.median(), 41.708));
    }

    #[test]
    fn decoder_labels_are_static() {
        assert_eq!(
            decoder_label("vaapi-hevc (/dev/dri/renderD128, Intel)"),
            "vaapi-hevc"
        );
        assert_eq!(decoder_label("sw-av1 (veylo)"), "sw-av1");
        assert_eq!(decoder_label(""), "none");
        assert_eq!(decoder_label("https://example.com/x"), "other");
    }

    #[test]
    fn enum_labels() {
        assert_eq!(RebufferCause::Network.as_str(), "network");
        assert_eq!(RebufferCause::default().as_str(), "none");
        assert_eq!(
            FallbackReason::NoSoftwareDecoder.as_str(),
            "no_software_decoder"
        );
        assert_eq!(FallbackReason::SessionDead.as_str(), "session_dead");
        assert_eq!(
            FallbackReason::HwReadbackTooSlow.as_str(),
            "hw_readback_too_slow"
        );
    }

    const SECRET_URL: &str = "https://user:secret_tok@secret.example.com/v?token=abc";

    fn assert_redacted(text: &str) {
        for needle in ["secret", "tok", "example.com", "://", "user", "Bearer"] {
            assert!(!text.contains(needle), "{needle:?} leaked into {text:?}");
        }
    }

    #[test]
    fn diag_line_carries_numbers_only() {
        let mut d = PlaybackDiagnostics {
            decode_ms: ring_of(&[3.0, 4.0, 5.0]).stats(),
            ..PlaybackDiagnostics::default()
        };
        d.drops.late_sync = 2;
        d.rebuffer.last_cause = RebufferCause::AudioStarved;
        d.rebuffer.startup_ms = Some(420);
        d.audio.underrun_ms = f32::NAN;
        let line = format_diag_line(&d, f64::INFINITY, 23.976, SECRET_URL, 1);
        assert_redacted(&line);
        assert!(line.contains("dec=other"), "{line}");
        assert!(line.contains("drop_late=2"), "{line}");
        assert!(line.contains("rebuf_cause=audio"), "{line}");
        assert!(line.contains("startup_ms=420"), "{line}");
        assert!(line.contains("seek_ms=-1"), "{line}");
        assert!(!line.contains("NaN") && !line.contains("inf"), "{line}");
        let hw = format_diag_line(&d, 1.0, 24.0, "vaapi-h264 (/dev/dri/renderD128, Mesa)", 0);
        assert!(hw.contains("dec=vaapi-h264 "), "{hw}");
        assert!(!hw.contains("/dev/dri"), "{hw}");
    }

    fn temp_trace(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("veylo-diag-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        let _ = std::fs::remove_file(&path);
        path
    }

    #[test]
    fn trace_sink_writes_numbers_only_jsonl() {
        let path = temp_trace("trace.jsonl");
        {
            let sink = TraceSink::open(&path, SECRET_URL).expect("open");
            sink.emit(TraceKind::Decode, 1.25, 3.5, 1.0, 2, 7);
            sink.emit(TraceKind::DropLate, f64::NAN, 120.0, 0.0, 0, 0);
            sink.emit(TraceKind::RebufferEnd, 2.0, 900.0, 0.0, 0, 0);
            assert_eq!(sink.dropped(), 0);
        }
        let text = std::fs::read_to_string(&path).expect("read");
        assert_redacted(&text);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 4, "{text}");
        assert!(lines[0].contains("\"decoder\":\"other\""), "{}", lines[0]);
        assert!(lines[0].contains(env!("CARGO_PKG_VERSION")));
        assert!(lines[1].starts_with("{\"t\":"), "{}", lines[1]);
        assert!(
            lines[1].contains("\"k\":\"decode\",\"pts\":1.25,\"a\":3.5,\"b\":1,\"q\":2,\"p\":7")
        );
        assert!(lines[2].contains("\"pts\":null"), "{}", lines[2]);
        assert!(lines[3].contains("rebuffer_end"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn trace_sink_refuses_relative_existing_and_symlinked_paths() {
        assert!(TraceSink::open(Path::new("relative.jsonl"), "").is_err());
        let path = temp_trace("exists.jsonl");
        std::fs::write(&path, b"keep").unwrap();
        assert!(TraceSink::open(&path, "").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
        #[cfg(unix)]
        {
            let link = temp_trace("link.jsonl");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(TraceSink::open(&link, "").is_err());
            assert_eq!(std::fs::read(&path).unwrap(), b"keep");
            let _ = std::fs::remove_file(&link);
        }
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn full_trace_channel_counts_drops_without_blocking() {
        let path = temp_trace("burst.jsonl");
        let sink = TraceSink::open(&path, "sw-h264 (veylo)").expect("open");
        let start = Instant::now();
        for i in 0..50_000u32 {
            sink.emit(TraceKind::Deliver, f64::from(i), 1.0, 0.0, 0, 0);
        }
        assert!(start.elapsed() < Duration::from_secs(5));
        drop(sink);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.lines().count() > 1);
        assert!(text.starts_with("{\"veylo_trace\":1,"));
        assert!(text
            .lines()
            .next()
            .unwrap()
            .contains("\"decoder\":\"sw-h264\""));
        let _ = std::fs::remove_file(&path);
    }
}
