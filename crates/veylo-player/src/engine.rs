//! Embeddable playback engine.
//!
//! [`PlayerEngine::start`] opens a source, runs the demux -> decode ->
//! A/V sync pipeline on its own worker thread and hands the host:
//!
//! - a [`PlayerHandle`] to send [`EngineCommand`]s and read the latest
//!   [`EngineState`] snapshot,
//! - a channel of [`EngineFrame`]s, each delivered when it is due on the
//!   playback clock (the host only has to show the newest one),
//! - a channel of [`EngineState`] updates, sent on every change and about
//!   4 times a second while playing.
//!
//! Audio plays on the default output device (unless
//! [`EngineConfig::enable_audio_output`] is off) and drives the shared
//! [`MasterClock`]; without audio the clock follows the wall clock.
//! Zero-copy video uses [`crate::VideoDecoder::decode_dmabuf`] and
//! [`crate::ZeroCopyFrame`] when [`EngineConfig::prefer_dmabuf`] is set,
//! falling back to [`crate::VideoDecoder::decode`] whenever the backend
//! returns `Ok(None)`.
//!
//! Both bounded channels keep the newest items: when the host falls behind,
//! the oldest queued frame (counted in [`EngineState::dropped_frames`]) or
//! state update is discarded instead of stalling playback.
//!
//! Source URLs and request headers never appear in logs, errors or the
//! `Debug` output of [`EngineConfig`].

use std::collections::VecDeque;
use std::fmt;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::task::Poll;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use veylo_base::log;

use veylo_base::channel::{self, Receiver, RecvTimeoutError, Sender, TryRecvError, TrySendError};

use crate::audio::{
    clamp_audio_delay, clamp_volume, AudioCounters, AudioDecoder, AudioDspSettings, AudioOutput,
    AudioOutputConfig,
};
use crate::demux::ahead::{Most, ReadAhead};
use crate::demux::{Reserve, StreamHints};
use crate::diag::{
    format_diag_line, FallbackReason, Median16, PlaybackDiagnostics, RebufferCause, TraceKind,
    TraceSink,
};
use crate::io::{CancelToken, DiskCache, FilmFile, HttpConfig, HttpStats, HttpStatsHandle};
use crate::render::deinterlace::{
    deinterlace_in_place, interlace_hint, interlace_hint_in_band, tells_fields, CombMeter,
    DeinterlaceMode, FieldOrder,
};
use crate::stills::StillSource;
use crate::subs::{pace::Pace, SubtitleEngine};
use crate::sync::{AvSync, MasterClock, SyncAction};
use crate::{
    AudioTrackInfo, ChapterInfo, ColorSpace, Demuxer, LineIndex, MediaInfo, Packet, PixelFormat,
    PlayerError, Result, Spoken, StyledSubtitle, SubtitleBitmap, SubtitleTrackInfo, TrackKind,
    TransferFunction, VideoCodec, VideoDecoder, VideoFrame, VideoTrackInfo, ZeroCopyFrame,
};

mod again;
mod index;
mod lines;
use again::Saying;
pub use again::{Again, Lines};
use index::FilmIndex;

/// Stop reading ahead once this much audio is queued for the device. The
/// worker reads the demuxer on its own thread, so this is how long a slow
/// read (network jitter, a big 4K cluster) may take before the audio
/// output drains and playback re-buffers. The queue is a plain growable
/// buffer (~1 MiB per second of 7.1 f32 audio), so depth costs no stalls.
const AUDIO_HIGH_WATER_SECS: f64 = 1.5;
/// Audio needed after a start or seek before the clock starts.
const AUDIO_PREROLL_SECS: f64 = 0.06;
/// Below this much queued audio the stream counts as fully played.
const AUDIO_DRAINED_SECS: f64 = 0.02;
/// Decoded CPU frames held ahead of the clock (at most; big pictures get
/// fewer, see [`cpu_queue_limit`]).
const MAX_QUEUED_VIDEO_FRAMES: usize = 4;
/// System memory the CPU picture queue may hold ahead of the clock: 4K
/// P010 (~25 MB a picture) queues [`MIN_CPU_QUEUE`], 4K NV12 (~12 MB)
/// three and 1080p the full [`MAX_QUEUED_VIDEO_FRAMES`].
const CPU_VIDEO_QUEUE_BUDGET_BYTES: usize = 48 << 20;
/// CPU pictures queued however big they are: one decoded while the other
/// waits for its time, so a slow decode does not make the next one late.
const MIN_CPU_QUEUE: usize = 2;
/// Surface memory the zero-copy queue may hold ahead of the clock. Each
/// queued frame leases a VA surface until dropped, and on V4L2 request
/// drivers (Apple AVD) every surface is a contiguous CMA buffer (~36 MiB for
/// 4K P010) that runs out after a handful. Small surfaces get a deeper queue
/// (1080p NV12: 4), big ones [`MIN_ZERO_COPY_QUEUE`] (4K NV12 and P010: 2);
/// see [`zero_copy_queue_limit`]. The queue (plus the frame channel and the
/// host's pending/latest frames) must stay within the decoders' spare
/// surfaces (`hwdec::zerocopy::OUTPUT_HOLD`).
const ZERO_COPY_QUEUE_BUDGET_BYTES: usize = 40 << 20;
/// Zero-copy frames queued once the surface size is known (unless an
/// allocation failed): with one, the decoder cannot start frame N+1 until
/// frame N is shown, so one slow 4K picture lands late and stutters. Two
/// queued + one in the frame channel + the host's pending and latest = 5,
/// within `OUTPUT_HOLD` (6) spare surfaces.
const MIN_ZERO_COPY_QUEUE: usize = 2;
/// Longest sleep while playing (commands still wake the worker at once).
/// The worker sleeps until its earliest real deadline (the head picture,
/// the audio refill, the next state publish or diagnostics sample, a
/// reconnect), and this caps it.
const IDLE_SLICE: Duration = Duration::from_millis(50);
/// A head frame due within this long is waited for before any decode work,
/// so a slow decode never delays it past its time.
const PRESENT_SPIN: Duration = Duration::from_millis(2);
/// With two or more pictures queued (any number with a hardware decoder),
/// a head picture due within the predicted decode time (p95 of recent
/// decodes plus [`PRESENT_SPIN`]) is waited for before decoding, up to
/// this long.
const MAX_DECODE_GUARD: Duration = Duration::from_millis(25);
/// A packet the video decoder turned away (no free input buffer, see
/// [`is_would_block`]) is offered again after this long.
const VIDEO_INPUT_RETRY: Duration = Duration::from_millis(2);
/// Android `THREAD_PRIORITY_URGENT_DISPLAY`: the nice value the worker runs
/// at, so presentation deadlines win over background work.
#[cfg(target_os = "android")]
const ENGINE_THREAD_NICE: i32 = -8;
/// Shortest sleep while waiting for the audio buffer to drain to its
/// refill point.
const MIN_AUDIO_REFILL_WAIT: Duration = Duration::from_millis(4);
/// Audio buffered above this far below [`AUDIO_HIGH_WATER_SECS`] needs no
/// refill soon: the worker may sleep until it drains.
const AUDIO_REFILL_SLACK_SECS: f64 = 0.5;
/// While playing with subtitles on, cues are checked at least this often
/// (and on every picture shown) instead of on every loop turn.
const SUBTITLE_REFRESH_INTERVAL: Duration = Duration::from_millis(40);
/// Late pictures dropped in a row before the decoder is told to skip work
/// on pictures that would be late too (a catch-up skip floor).
const CATCH_UP_DROP_STREAK: u32 = 2;
/// The catch-up skip floor sits this far ahead of the clock.
const CATCH_UP_FLOOR_LEAD_SECS: f64 = 0.015;
/// While catching up, pictures later than this are not worth taking out of
/// the decoder: less than the lateness from which on they are dropped
/// ([`crate::sync::LATE_THRESHOLD_SECS`]), or it would never catch up.
const CATCH_UP_SHOWN_LATE_SECS: f64 = 0.060;
/// Audio packets this far before a seek floor are skipped undecoded; the
/// margin warms the decoder up (MDCT overlap, priming) for the floor.
const PRE_FLOOR_AUDIO_SKIP_SECS: f64 = 0.1;
/// Longest sleep while paused or ended (commands wake the worker at once).
const PAUSED_IDLE_SLICE: Duration = Duration::from_millis(250);
/// Frames waiting for the host. Two keeps 60 fps streams from overflowing
/// across vsync boundaries while halving the old depth (4) and staying
/// within the zero-copy `OUTPUT_HOLD` (6) surface budget.
const FRAME_CHANNEL_DEPTH: usize = 2;
/// State updates waiting for the host (it only needs the newest; see
/// also [`PlayerHandle::state_rev`]).
const STATE_CHANNEL_DEPTH: usize = 2;
/// Periodic state update interval while playing.
const STATE_INTERVAL: Duration = Duration::from_millis(250);
/// A host that has read nothing from a full state channel for this long is
/// not listening (hosts that poll [`PlayerHandle::state_arc`] drop the
/// receiver): stop deep-copying the state into the channel until it reads
/// again. The final state is always sent.
const STATE_HOST_IDLE_AFTER: Duration = Duration::from_secs(2);
/// Frames this close before a seek target still count as "at" the target.
const SEEK_FLOOR_TOLERANCE_SECS: f64 = 0.001;
/// Shorter jumps go straight to their picture: no preview on the way.
const SEEK_PREVIEW_MIN_JUMP_SECS: f64 = 20.0;
/// A picture this close before the target is not worth a preview: the
/// target's own is there about as soon.
const SEEK_PREVIEW_MIN_GAP_SECS: f64 = 1.0;
/// How often a subtitle file read in the background is looked for.
const EXTERNAL_LOAD_POLL: Duration = Duration::from_millis(10);
/// A frame step backward lets the decoder skip only pictures more than
/// this many nominal frame durations before the one on screen.
const BACK_STEP_DECODE_FRAMES: f64 = 4.0;
/// An end-of-stream flush that yields nothing for this long while the
/// decoder still says it holds pictures is given up on (the stream ends).
const EOS_FLUSH_GIVE_UP: Duration = Duration::from_secs(2);
/// A video-only stream whose next picture is this far from both the clock
/// and the picture before it jumped (a TS wrap, an HLS discontinuity): the
/// clock is moved to it instead of dropping every picture as late.
const PTS_JUMP_SECS: f64 = 5.0;
/// A forward jump of a stream without a known duration (live): this far
/// ahead of the clock.
const PTS_FORWARD_JUMP_LIVE_SECS: f64 = 60.0;
/// Compressed video packets read ahead of a full picture queue so the
/// demuxer can keep feeding audio up to [`AUDIO_HIGH_WATER_SECS`] (3 s of
/// video at 24 fps, 1.2 s at 60 fps; tens of MiB of ordinary memory for a
/// 4K remux and no surface/CMA memory).
const MAX_PENDING_VIDEO_PACKETS: usize = 72;
/// Compressed bytes of those read-ahead packets at most, so a high-bitrate
/// 4K remux cannot pile up tens of MiB of packets.
const MAX_PENDING_VIDEO_BYTES: usize = 24 << 20;
/// Wall time the master clock must run (unfrozen, with an audio output
/// driving it) before it is checked for an audio stall.
const AUDIO_CLOCK_STALL_WINDOW: Duration = Duration::from_millis(1500);
/// Below this share of the wall time elapsed (at the playback speed) the
/// audio-driven clock counts as stalled: the device takes no audio, or
/// keeps reporting a latency that pins the clock (headless VMs, emulators).
const AUDIO_CLOCK_STALL_RATIO: f64 = 0.1;
/// Audio outputs dropped for a stalled clock that a seek reopens. Past
/// this the device is taken to be broken (a headless VM, an emulator) and
/// playback stays silent until another track is chosen.
const MAX_AUDIO_STALL_REOPENS: u32 = 3;
/// Window over which [`EngineState::fps`] is measured.
const FPS_WINDOW: Duration = Duration::from_secs(1);
/// Mid-stream: the picture queue ran dry and the clock is this far past the
/// last picture shown, so playback is waiting on data (re-buffer).
const REBUFFER_VIDEO_GRACE_SECS: f64 = 0.25;
/// The same where the source is known to have nothing ready: no picture is
/// only late then, and the sound should not run on without them.
const DRY_VIDEO_GRACE_SECS: f64 = 0.06;
/// A decoder that shows the pictures itself is stopped with this much left
/// when nothing more is ready: past its last picture its sound would run on,
/// and the pictures that come then would be hurried after it.
const DRY_AHEAD_SECS: f64 = 0.3;
/// Mid-stream re-buffering ends once this much audio is queued again...
const REBUFFER_AUDIO_WATERMARK_SECS: f64 = 0.25;
/// ... and this many pictures (or a full queue).
const REBUFFER_VIDEO_WATERMARK_FRAMES: usize = 2;
/// Audio counts as starving only while its packets keep up with the
/// video's: an audio track that simply ends early is not a stall.
const AUDIO_TRACK_GAP_SECS: f64 = 1.0;
/// Sound that begins this much after the picture (or later) has silence before
/// it.
const LATE_SOUND_SECS: f64 = 0.02;
/// How often a sound output is looked for while there is none (a television
/// that comes up, headphones that connect), for how many times, and then.
const OUTPUT_RETRY: Duration = Duration::from_secs(2);
const OUTPUT_RETRIES: u32 = 30;
const OUTPUT_RETRY_SLOWLY: Duration = Duration::from_secs(10);
/// Reconnect attempts after a network error mid-stream, and the wait
/// before each.
const RECONNECT_BACKOFF: [Duration; 3] = [
    Duration::from_millis(250),
    Duration::from_millis(750),
    Duration::from_millis(1500),
];
/// With no server to be reached at all (the network is down, or coming back
/// after a sleep) reconnecting goes on for this long ...
const OFFLINE_PATIENCE: Duration = Duration::from_secs(120);
/// ... with this much between two tries.
const OFFLINE_RETRY: Duration = Duration::from_secs(2);
/// Media seconds read past the point where the connection was lost before a
/// new loss counts as another one, with its own attempts.
const RECONNECT_PROGRESS_SECS: f64 = 1.0;
/// An attempt whose answer is there within this is not worth a turn of the loop.
const AT_ONCE: Duration = Duration::from_millis(if cfg!(test) { 400 } else { 2 });
/// Nobody answered an attempt for this long: the network is gone.
const NO_ANSWER: Duration = Duration::from_secs(5);
/// A live stream is joined, and stepped on in, no nearer than this to its newest second.
const LIVE_EDGE_SECS: f64 = 2.0;
/// A saved place with no more than this (seconds) left to play is from a longer cut of the film.
const NOTHING_LEFT_SECS: f64 = 0.25;
/// A file that has so much less than it says (seconds, and a share of all) breaks off.
const BREAKS_OFF_SECS: f64 = 60.0;
const BREAKS_OFF_SHARE: f64 = 0.05;
/// A sound track that gives nothing for so long (of film) is played without.
const MUTE_SOUND_SECS: f64 = 0.5;
/// The sound read is this much past the last picture read: the pictures are over, or one stands.
const PICTURE_GAP_SECS: f64 = 5.0;
/// Sound that comes this much after its picture in the file (at most) is read on for, when it is
/// about to run out, with so many bytes of pictures held meanwhile.
const MAX_SOUND_LAG_SECS: f64 = 4.0;
const MAX_LAGGING_VIDEO_BYTES: usize = if cfg!(target_pointer_width = "32") {
    32 << 20
} else {
    64 << 20
};
/// However late the pictures come, one is shown this often.
const LATE_PICTURE_EVERY: Duration = Duration::from_millis(200);
/// The most the end waits for what the sound device still has to play.
const MAX_LAST_SOUND: Duration = Duration::from_millis(1500);
/// Longest a server may leave a request unanswered until playback starts:
/// slow debrid links take 5 to 8 s, a dead one must not hold the screen.
const OPEN_ANSWER_LIMIT: Duration = Duration::from_secs(10);
/// Audio decode errors in a row that mean the track cannot be played.
const MAX_AUDIO_DECODE_ERRORS: u32 = 8;
/// A track of which nothing decoded (muted, not failed) for this long is
/// reported as well.
const DEAD_AUDIO_SECS: f64 = 4.0;
/// Media seconds of packets needed before the stream's byte rate is
/// trusted for the HTTP read-ahead estimate.
const MIN_BYTE_RATE_SPAN_SECS: f64 = 1.0;
/// Longest extra wait for [`EngineConfig::start_lead_secs`] once playback
/// could otherwise start: a network slower than the bitrate plays (and
/// re-buffers) instead of holding the first picture indefinitely.
pub const START_LEAD_MAX_WAIT: Duration = Duration::from_millis(2500);
/// A film the network stopped goes on with this much loaded ahead (seconds of
/// media), waited for this long at most: more each time it stops again within
/// [`STALL_MEMORY`], so a line slower than the film gives a few longer waits
/// rather than one every few seconds. A fast one is there in no time.
const STALL_REFILL: [(f64, Duration); 3] = [
    (4.0, Duration::from_secs(8)),
    (10.0, Duration::from_secs(15)),
    (20.0, Duration::from_secs(25)),
];
/// A wait for that is told ([`EngineState::refill`]) from here on.
const REFILL_SHOWN_AFTER: Duration = Duration::from_secs(1);
/// Playing on for this long, the network counts as recovered.
const STALL_MEMORY: Duration = Duration::from_secs(300);
/// Share of the stream's look-ahead capacity the start lead may ask for
/// (the stream parks at its cap, so the full capacity is never reached).
const START_LEAD_CAPACITY_SHARE: f64 = 0.75;
/// How often audio output counters are folded into the diagnostics.
const AUDIO_DIAG_INTERVAL: Duration = Duration::from_millis(50);
/// Interval of the `VEYLO_PLAYER_DEBUG=1` diagnostics log line.
const DIAG_LOG_INTERVAL: Duration = Duration::from_secs(1);

/// `VEYLO_PLAYER_DEBUG=1`: log a diagnostics line every second.
fn diag_debug_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VEYLO_PLAYER_DEBUG").is_ok_and(|v| v.trim() == "1"))
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// What to play and how. Its `Debug` output is safe to log: URLs are reduced
/// to scheme, host and file name, and header values are redacted.
#[derive(Clone)]
pub struct EngineConfig {
    /// Local path, `file://` URL or `http(s)://` URL.
    pub source: String,
    /// Request headers for HTTP sources (e.g. `Authorization`).
    pub headers: Vec<(String, String)>,
    /// Where `source` led when it was last asked. See [`HttpConfig::start_at`].
    pub start_at: Option<String>,
    /// External `.srt` / `.vtt` / `.ass` file, selected at start.
    pub external_sub: Option<PathBuf>,
    /// Show the first subtitle track from the start on. Not for a host that
    /// chooses by language once the tracks are known: whatever comes first
    /// would be on the picture until then.
    pub first_subtitles: bool,
    /// Start position in seconds (`0.0`: from the beginning).
    pub start_secs: f64,
    /// Ask the decoder for zero-copy DMA-BUF frames first, falling back to
    /// CPU frames whenever the backend cannot export them.
    pub prefer_dmabuf: bool,
    /// Open the default audio device. `false` plays video only on the wall
    /// clock (headless tests, hosts that mute).
    pub enable_audio_output: bool,
    /// On-disk ring cache behind the RAM cache of HTTP sources, in bytes
    /// (`0`: off). See [`HttpConfig::disk_cache_bytes`].
    pub disk_cache_bytes: u64,
    /// RAM for an HTTP source, three quarters of it ahead of the reader (`0`:
    /// the usual 64 MiB). See [`HttpConfig::max_cached_blocks`].
    pub memory_cache_bytes: u64,
    /// Connections used while streaming an HTTP source (`1`: one persistent
    /// stream). See [`HttpConfig::parallel_connections`].
    pub parallel_connections: usize,
    /// Play sources with more than two channels as discrete 5.1 / 7.1 PCM
    /// instead of a stereo downmix. See [`AudioOutputConfig::prefer_multichannel`].
    pub prefer_multichannel: bool,
    /// The sound's settings from its first sample on
    /// ([`EngineCommand::SetAudioDsp`] changes them later). A television that
    /// plays Dolby as it is in the file has to know before it loads.
    pub audio_dsp: AudioDspSettings,
    /// Separate audio source (local path or URL) played with `source`'s
    /// picture through a [`crate::demux::DualSourceDemuxer`]. Never logged
    /// whole: `Debug` redacts it like `source`.
    pub audio_url: Option<String>,
    /// Try the hardware decoder (VA-API, VideoToolbox, Media Foundation,
    /// MediaCodec) first, falling back to the software decoders when it
    /// cannot open or dies mid-stream. `false`: software only.
    pub prefer_hwdec: bool,
    /// The application's cache home for the HTTP disk cache, which then
    /// lives in `<cache_dir>/veylo/stream-cache` (see
    /// [`crate::io::DiskCache::dir_in`]). `None`: the first usable of
    /// [`crate::io::DiskCache::default_dirs`], which honours
    /// [`crate::io::set_cache_root`]. Needed on Android, where neither
    /// `HOME` nor the system temp dir is usable.
    pub cache_dir: Option<PathBuf>,
    /// Media seconds of HTTP read-ahead to have before the clock starts (at
    /// open, after a seek and when a re-buffer ends), so a high-bitrate
    /// source does not start with an empty lead and starve at once. The
    /// wait is bounded by [`START_LEAD_MAX_WAIT`] past the moment playback
    /// could otherwise have started, and capped at what the stream can hold
    /// ahead. `0.0`: start as soon as the first picture is ready (default).
    pub start_lead_secs: f64,
    /// What is known of the device, its screen and the line, for the choice of
    /// a quality when the source is a stream with several.
    pub stream: StreamHints,
    /// Begin at rest (see [`EngineCommand::Rest`]): the source opens and what
    /// it holds is known, but nothing is decoded, shown or heard yet. For a
    /// host that still shows another film, and where a decoder takes the
    /// display, or the only decoder there is, from that one.
    pub at_rest: bool,
    /// Stops the source's network waits; [`PlayerEngine::start`] gives
    /// every playback a fresh token, which [`PlayerHandle::stop`] cancels
    /// (it is the engine's stop flag), so a stop or drop never waits out a
    /// stalled connection. Internal: hosts leave it at its default.
    #[doc(hidden)]
    pub cancel: CancelToken,
}

impl EngineConfig {
    /// The audio output this config asks for.
    fn audio_output_config(&self) -> AudioOutputConfig {
        AudioOutputConfig {
            prefer_multichannel: self.prefer_multichannel,
        }
    }
}

impl Default for EngineConfig {
    fn default() -> Self {
        Self {
            source: String::new(),
            headers: Vec::new(),
            start_at: None,
            external_sub: None,
            first_subtitles: true,
            start_secs: 0.0,
            prefer_dmabuf: false,
            enable_audio_output: true,
            disk_cache_bytes: 0,
            memory_cache_bytes: 0,
            parallel_connections: 1,
            prefer_multichannel: false,
            audio_dsp: AudioDspSettings::default(),
            audio_url: None,
            prefer_hwdec: true,
            cache_dir: None,
            start_lead_secs: 0.0,
            stream: StreamHints::default(),
            at_rest: false,
            cancel: CancelToken::new(),
        }
    }
}

impl EngineConfig {
    /// The separate audio source, when one is set and not blank.
    fn audio_url(&self) -> Option<&str> {
        self.audio_url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
    }

    /// Defaults for `source`.
    pub fn new(source: impl Into<String>) -> Self {
        Self {
            source: source.into(),
            ..Self::default()
        }
    }
}

impl fmt::Debug for EngineConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineConfig")
            .field("source", &redact_source(&self.source))
            .field("headers", &RedactedHeaders(&self.headers))
            .field("start_at", &self.start_at.as_deref().map(redact_source))
            .field(
                "external_sub",
                &self.external_sub.as_deref().map(redact_path),
            )
            .field("start_secs", &self.start_secs)
            .field("prefer_dmabuf", &self.prefer_dmabuf)
            .field("enable_audio_output", &self.enable_audio_output)
            .field("disk_cache_bytes", &self.disk_cache_bytes)
            .field("memory_cache_bytes", &self.memory_cache_bytes)
            .field("parallel_connections", &self.parallel_connections)
            .field("prefer_multichannel", &self.prefer_multichannel)
            .field("audio_dsp", &self.audio_dsp)
            .field("audio_url", &self.audio_url().map(redact_source))
            .field("prefer_hwdec", &self.prefer_hwdec)
            .field("cache_dir", &self.cache_dir.as_deref().map(redact_path))
            .field("start_lead_secs", &self.start_lead_secs)
            .field("stream", &self.stream)
            .finish()
    }
}

/// Bytes of HTTP read-ahead that cover `lead_secs` of media, or `None` when
/// no wait applies (lead off, byte rate unknown, no stream look-ahead).
///
/// For the byte rate see [`source_byte_rate`]. The result is capped at
/// [`START_LEAD_CAPACITY_SHARE`] of what the stream can hold ahead.
fn start_lead_bytes(
    lead_secs: f64,
    measured: Option<f64>,
    content_length: u64,
    duration: f64,
    capacity: u64,
) -> Option<u64> {
    if !(lead_secs.is_finite() && lead_secs > 0.0) || capacity == 0 {
        return None;
    }
    let rate = source_byte_rate(measured, content_length, duration)?;
    let need = (lead_secs * rate).min(capacity as f64 * START_LEAD_CAPACITY_SHARE);
    (need.is_finite() && need >= 1.0).then_some(need as u64)
}

/// What the line brings, as far as it is known where a start is waited for.
#[derive(Debug, Clone, Copy, Default)]
struct LeadLine {
    /// Bytes a second of it before (0: not known).
    known: f64,
    /// Since when this start is waited for, and what had come by then.
    since: Option<(Instant, u64)>,
}
/// So long is listened before what comes meanwhile says how fast the line is.
const LEAD_LISTENS: Duration = Duration::from_millis(150);
impl LeadLine {
    /// Bytes a second, or 0. `loaded`: all that has come by now; `line`: what was measured while
    /// the film ran.
    fn speed(&mut self, now: Instant, loaded: u64, line: u64) -> f64 {
        let (since, before) = *self.since.get_or_insert((now, loaded));
        let time = now.saturating_duration_since(since);
        if time >= LEAD_LISTENS {
            self.known = loaded.saturating_sub(before) as f64 / time.as_secs_f64();
        } else if line > 0 {
            self.known = line as f64;
        }
        self.known
    }
}
/// How much of the lead is worth waiting for, on a line that brings `speed` bytes a second (0: not
/// known) for a film that takes `rate`: one that brings three times as much grows its reserve by
/// two seconds with each that passes, and one that brings hardly more than the film takes needs
/// something to live on when a server pauses for a moment.
fn lead_share(speed: f64, rate: f64) -> f64 {
    let times = speed / rate;
    if times.is_finite() && times > 0.0 {
        (3.0 / times).clamp(0.8, 2.5)
    } else {
        1.0
    }
}

/// Bytes of the source for each second of film: as the packets read say (`measured`), but no less
/// than the whole file's average, for tracks that are not played come over the line as well.
fn source_byte_rate(measured: Option<f64>, content_length: u64, duration: f64) -> Option<f64> {
    let measured = measured.filter(|r| r.is_finite() && *r > 0.0);
    let whole = content_length > 0 && duration.is_finite() && duration > 0.0;
    let average = whole.then_some(content_length as f64 / duration);
    match (measured, average) {
        (Some(m), Some(a)) => Some(m.max(a)),
        (m, a) => m.or(a),
    }
}

/// Header names with their values replaced.
struct RedactedHeaders<'a>(&'a [(String, String)]);

impl fmt::Debug for RedactedHeaders<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(name, _)| format!("{name}: <redacted>")))
            .finish()
    }
}

/// A loggable form of a source: `scheme://host[:port]/…/file` for URLs
/// (no credentials, query or fragment), the file name for local paths.
fn redact_source(source: &str) -> String {
    if source.contains("://") {
        return match veylo_base::url::Url::parse(source) {
            Ok(url) => redact_url(&url),
            Err(_) => "<unparsable url>".into(),
        };
    }
    redact_path(Path::new(source))
}

fn redact_url(url: &veylo_base::url::Url) -> String {
    let mut out = format!("{}://", url.scheme());
    if let Some(host) = url.host_str() {
        out.push_str(host);
        if let Some(port) = url.port() {
            out.push_str(&format!(":{port}"));
        }
    }
    let segments: Vec<&str> = url
        .path_segments()
        .map(|s| s.filter(|seg| !seg.is_empty()).collect())
        .unwrap_or_default();
    match segments.as_slice() {
        [] => out.push('/'),
        [only] => {
            out.push('/');
            out.push_str(only);
        }
        [.., last] => {
            out.push_str("/…/");
            out.push_str(last);
        }
    }
    if url.query().is_some() || url.fragment().is_some() {
        out.push_str("?<redacted>");
    }
    out
}

/// A subtitle file beside the film.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SubtitleFile {
    pub path: PathBuf,
    /// How its times become the film's ([`crate::subs::pace`]).
    pub pace: Pace,
}

impl From<PathBuf> for SubtitleFile {
    /// One whose times are the film's.
    fn from(path: PathBuf) -> Self {
        let pace = Pace::default();
        Self { path, pace }
    }
}

/// Reads and parses an external subtitle file; the error is the
/// `warning` text (the path shortened to its file name).
fn load_subtitle_file(file: &SubtitleFile) -> std::result::Result<SubtitleEngine, String> {
    let path = &file.path;
    let mut subs = SubtitleEngine::load_file(path)
        .map_err(|e| format!("loading subtitles {}: {e}", redact_path(path)))?;
    subs.keep_pace(file.pace);
    Ok(subs)
}

fn redact_path(path: &Path) -> String {
    let Some(name) = path.file_name() else {
        return if path.as_os_str().is_empty() {
            "<empty>".into()
        } else {
            "<path>".into()
        };
    };
    let name = name.to_string_lossy();
    let has_dir = path.parent().is_some_and(|p| !p.as_os_str().is_empty());
    if has_dir {
        format!("…/{name}")
    } else {
        name.into_owned()
    }
}

// ---------------------------------------------------------------------------
// Public state, commands and frames
// ---------------------------------------------------------------------------

/// Snapshot of the player, published after every change.
#[derive(Debug, Clone, PartialEq)]
pub struct EngineState {
    /// A source is open and the worker is running.
    pub loaded: bool,
    pub position_secs: f64,
    /// Container duration (0 when unknown).
    pub duration_secs: f64,
    /// Paused by the host (buffering after a seek is not a pause).
    pub paused: bool,
    /// Everything was played; the worker waits for a seek or `Stop`. Never
    /// set when an `error` cut the stream short: the position stays there.
    pub ended: bool,
    pub speed: f64,
    /// Linear audio volume: `1.0` is 100%, up to
    /// [`MAX_VOLUME`](crate::audio::MAX_VOLUME) (150%).
    pub volume: f64,
    /// Audio is muted (the volume is kept for unmuting).
    pub muted: bool,
    /// Video codec (`h264`, `hevc`, ...), empty without video.
    pub codec: String,
    /// Video decoder name, empty without video.
    pub hwdec: String,
    /// Visible size of the newest decoded picture (the track's size before).
    pub width: u32,
    pub height: u32,
    /// Width by height of the picture as it is to be shown: the shape of its
    /// pixels and its turn are minded. 0 until it is known.
    pub display_aspect: f32,
    /// `nv12`, `p010` or `rgba8` once a picture is decoded.
    pub pixel_format: String,
    pub transfer: TransferFunction,
    pub color_space: ColorSpace,
    pub audio_tracks: Vec<AudioTrackInfo>,
    pub selected_audio_id: Option<u32>,
    pub subtitle_tracks: Vec<SubtitleTrackInfo>,
    /// Container chapters, sorted by start time.
    pub chapters: Vec<ChapterInfo>,
    /// Embedded subtitle track shown, if any.
    pub selected_subtitle_id: Option<u32>,
    pub has_external_subtitle: bool,
    /// The external file is the subtitle source.
    pub using_external_subtitle: bool,
    pub subtitle_enabled: bool,
    /// Lines are shown for a while, whatever the fields above say ([`EngineCommand::Again`]).
    pub saying_again: bool,
    pub subtitle_delay_secs: f64,
    /// Subtitle text on screen now (`None` when hidden or between cues).
    pub subtitle_text: Option<String>,
    /// The cues on screen now grouped by vertical region (top, middle,
    /// bottom, in that order; empty regions left out), so ASS signs at the
    /// top and dialogue at the bottom can be drawn at the same time. Empty
    /// when hidden or between cues. `subtitle_text` still carries everything
    /// merged into one block.
    pub subtitle_regions: Vec<StyledSubtitle>,
    /// [`SubtitleBitmap::id`] of the PGS picture on screen, `0` when none.
    /// Fetch the pixels with [`PlayerHandle::subtitle_bitmap`].
    pub subtitle_bitmap_id: u64,
    /// Audio delay in seconds (positive: audio later than video).
    pub audio_delay_secs: f64,
    /// Dialogue Boost, Night Mode and Spatial Audio settings.
    pub audio_dsp: AudioDspSettings,
    /// Master clock minus the media time being heard, in ms (0 without audio).
    pub audio_sync_offset_ms: f64,
    /// Decoded frames per second of playing time, over about one second.
    pub fps: f64,
    /// The video track's nominal frame rate from the container (0 when it
    /// does not say), for matching the display refresh rate to it.
    pub video_fps: f64,
    /// Network and cache figures of an HTTP source.
    pub http_stats: Option<HttpStats>,
    pub decoded_frames: u64,
    /// The seeks whose own picture (not one before it) was handed over so
    /// far; one that came too late for it counts with the next. While paused
    /// too: the picture stands there then, though more is still loading.
    pub seeks_shown: u64,
    /// Late frames plus frames the host did not take in time.
    pub dropped_frames: u64,
    /// The newest frame handed to the host was a DMA-BUF export.
    pub zero_copy_active: bool,
    /// Waiting for data with the clock stopped: after a start or seek, or
    /// mid-stream when the network falls behind (also while reconnecting).
    pub buffering: bool,
    /// The network is gone (no server answers): playback waits for it and
    /// goes on by itself.
    pub offline: bool,
    /// A line slower than the film stopped it: how much (0 to 1) of what it
    /// goes on with is loaded, once that takes a while.
    pub refill: Option<f64>,
    /// Seconds of media ready ahead of the position: decoded pictures,
    /// queued audio and read-ahead packets, plus the HTTP read-ahead cache
    /// converted with the stream's measured byte rate.
    pub buffered_ahead_secs: f64,
    /// Why audio is not playing (no decoder for the track, no output
    /// device, decoding keeps failing); `None` while audio is fine.
    pub audio_error: Option<String>,
    /// Active A-B loop range `(start_secs, end_secs)`, or `None` when disabled.
    pub ab_loop: Option<(f64, f64)>,
    /// Active CPU spatial deinterlacing mode.
    pub deinterlace: DeinterlaceMode,
    /// Why playback cannot go on: set only when the source is unplayable
    /// (nothing can be decoded or read any more; `loaded` goes `false` or
    /// the stream stops early, with the position kept). Hosts treat it as
    /// fatal; a seek that gets away from the bad place clears it.
    pub error: Option<String>,
    /// The most recent recoverable problem (a failed seek or track switch,
    /// a decode error mid-stream, an unreadable subtitle file): playback
    /// carries on, so hosts show it briefly at most.
    pub warning: Option<String>,
}

impl Default for EngineState {
    fn default() -> Self {
        Self {
            loaded: false,
            position_secs: 0.0,
            duration_secs: 0.0,
            paused: false,
            ended: false,
            speed: 1.0,
            volume: 1.0,
            muted: false,
            codec: String::new(),
            hwdec: String::new(),
            width: 0,
            height: 0,
            display_aspect: 0.0,
            pixel_format: String::new(),
            transfer: TransferFunction::default(),
            color_space: ColorSpace::default(),
            audio_tracks: Vec::new(),
            selected_audio_id: None,
            subtitle_tracks: Vec::new(),
            chapters: Vec::new(),
            selected_subtitle_id: None,
            has_external_subtitle: false,
            using_external_subtitle: false,
            subtitle_enabled: true,
            saying_again: false,
            subtitle_delay_secs: 0.0,
            subtitle_text: None,
            subtitle_regions: Vec::new(),
            subtitle_bitmap_id: 0,
            audio_delay_secs: 0.0,
            audio_dsp: AudioDspSettings::default(),
            audio_sync_offset_ms: 0.0,
            fps: 0.0,
            video_fps: 0.0,
            http_stats: None,
            decoded_frames: 0,
            seeks_shown: 0,
            dropped_frames: 0,
            zero_copy_active: false,
            buffering: false,
            offline: false,
            refill: None,
            buffered_ahead_secs: 0.0,
            audio_error: None,
            ab_loop: None,
            deinterlace: DeinterlaceMode::Auto,
            error: None,
            warning: None,
        }
    }
}

/// Requests handled by the worker in the order sent.
#[derive(Debug, Clone, PartialEq)]
pub enum EngineCommand {
    Play,
    Pause,
    TogglePause,
    /// Seek to this many seconds (clamped to the duration).
    SeekAbsolute(f64),
    /// Seek this many seconds from the current position.
    SeekRelative(f64),
    /// Playback speed, clamped to 0.25..=4.0.
    SetSpeed(f64),
    /// Linear audio volume (`1.0` = 100%), clamped to
    /// `0.0..=`[`MAX_VOLUME`](crate::audio::MAX_VOLUME); NaN is ignored.
    SetVolume(f64),
    SetMuted(bool),
    ToggleMute,
    /// The sound comes up from silence over this many seconds, from where it is heard next; the
    /// volume stays what it is. What the device plays undecoded starts as it is in the file.
    FadeIn(f64),
    /// Audio track by [`AudioTrackInfo::track_id`].
    SelectAudio(u32),
    NextAudioTrack,
    /// Embedded subtitle track by [`SubtitleTrackInfo::track_id`], or off.
    SelectSubtitle(Option<u32>),
    /// Subtitles are off, but for the pictures of this track that are marked
    /// as forced: what is said in a foreign language, as a disc player shows
    /// it.
    SelectForcedPictures(u32),
    /// Cycle external file -> embedded tracks -> off.
    NextSubtitleTrack,
    SetSubtitleEnabled(bool),
    ToggleSubtitles,
    /// Show subtitles this many seconds later (negative: earlier).
    SetSubtitleDelay(f64),
    /// Load an external subtitle file and show it.
    LoadExternalSubtitle(SubtitleFile),
    /// Go back a little and show the lines from there though subtitles are off, to where the film
    /// was. The chosen subtitles stay chosen; choosing others, or a seek elsewhere, ends it.
    Again(Again),
    /// Play audio this many seconds later than the video (negative:
    /// earlier), clamped to +-[`MAX_AUDIO_DELAY_SECS`](crate::audio::MAX_AUDIO_DELAY_SECS);
    /// NaN is ignored.
    SetAudioDelay(f64),
    /// Dialogue Boost, Night Mode and Spatial Audio.
    SetAudioDsp(AudioDspSettings),
    /// Pause (if playing) and show the next decoded picture, moving the
    /// position to it. Playing again resumes from there.
    StepFrame,
    /// Pause (if playing) and step back by one nominal frame duration,
    /// showing the picture at that position.
    StepFrameBackward,
    /// Reply with a copy of the newest picture handed to the host when it
    /// is a CPU frame (`None` before the first picture or when it was a
    /// zero-copy DMA-BUF one; draw that with
    /// `dmabuf_egl::EglDmaBufRenderer::render_engine_frame_to_rgba`).
    /// While playing, the first capture may answer with the next picture
    /// shown. See [`PlayerHandle::capture_cpu_frame`].
    CaptureCpuFrame(FrameReply),
    /// Set or clear the A-B loop range `(start_secs, end_secs)`.
    /// Non-finite, negative, or inverted (`end_secs <= start_secs`) ranges are
    /// ignored; when duration is known, endpoints are clamped to `0.0..=duration_secs`.
    /// Passing `None` clears the loop.
    SetAbLoop(Option<(f64, f64)>),
    /// Set the CPU spatial deinterlacing mode (`Off` has zero cost; zero-copy
    /// frames are left untouched).
    SetDeinterlace(DeinterlaceMode),
    /// `true`: nobody sees the film for a while (the app is behind another
    /// one). It pauses, and the hardware decoder and all pictures go back to
    /// the system, for whatever is on the screen now; `Play` waits for it to
    /// be over. `false`: it is on the screen, and shows its picture from
    /// where it is, still paused.
    Rest(bool),
    /// Stop playback and end the worker thread.
    Stop,
}

/// Where [`EngineCommand::CaptureCpuFrame`] sends its answer. Two replies
/// are equal when they feed the same channel.
#[derive(Debug, Clone)]
pub struct FrameReply(pub Sender<Option<VideoFrame>>);

impl PartialEq for FrameReply {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0)
    }
}

/// How long [`PlayerHandle::capture_cpu_frame`] waits for the worker.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(2);

/// A decoded picture, due for presentation when received.
#[derive(Debug)]
pub enum EngineFrame {
    /// Pixels in system memory.
    Cpu(VideoFrame),
    /// A hardware surface exported as a DMA-BUF.
    ZeroCopy(ZeroCopyFrame),
}

impl EngineFrame {
    pub fn pts_secs(&self) -> f64 {
        match self {
            Self::Cpu(f) => f.pts_secs,
            Self::ZeroCopy(f) => f.pts_secs,
        }
    }

    /// Visible width in pixels.
    pub fn width(&self) -> u32 {
        match self {
            Self::Cpu(f) => f.width,
            Self::ZeroCopy(f) => f.display_width,
        }
    }

    /// Visible height in pixels.
    pub fn height(&self) -> u32 {
        match self {
            Self::Cpu(f) => f.height,
            Self::ZeroCopy(f) => f.display_height,
        }
    }

    pub fn format(&self) -> PixelFormat {
        match self {
            Self::Cpu(f) => f.format,
            Self::ZeroCopy(f) => f.format,
        }
    }

    pub fn transfer(&self) -> TransferFunction {
        match self {
            Self::Cpu(f) => f.transfer,
            Self::ZeroCopy(f) => f.transfer,
        }
    }

    pub fn color_space(&self) -> ColorSpace {
        match self {
            Self::Cpu(f) => f.color_space,
            Self::ZeroCopy(f) => f.color_space,
        }
    }

    pub fn is_zero_copy(&self) -> bool {
        matches!(self, Self::ZeroCopy(_))
    }

    /// The Dolby Vision reshaping of the picture, from its RPU.
    pub fn dovi(&self) -> Option<&Arc<crate::DoviReshape>> {
        match self {
            Self::Cpu(f) => f.dovi.as_ref(),
            Self::ZeroCopy(f) => f.dovi.as_ref(),
        }
    }
}

// ---------------------------------------------------------------------------
// Handle and entry point
// ---------------------------------------------------------------------------

/// Validate and optionally clamp an A-B loop range `(start_secs, end_secs)`.
/// Returns `None` for non-finite, negative, or inverted (`end <= start`) ranges,
/// and when clamping to a known positive `duration` leaves no positive span.
fn normalize_ab_loop(start: f64, end: f64, duration: f64) -> Option<(f64, f64)> {
    if !start.is_finite() || !end.is_finite() || start < 0.0 || end <= start {
        return None;
    }
    let (start, end) = if duration.is_finite() && duration > 0.0 {
        (start.min(duration), end.min(duration))
    } else {
        (start, end)
    };
    if end <= start {
        return None;
    }
    Some((start, end))
}

fn lock_state<T>(state: &Mutex<T>) -> MutexGuard<'_, T> {
    // Plain data: a panic elsewhere cannot leave it torn.
    state.lock().unwrap_or_else(|p| p.into_inner())
}

/// The PGS picture on screen, shared with [`PlayerHandle`] (an `Arc`, so
/// handing it out never copies the pixels).
type SharedBitmap = Arc<Mutex<Option<Arc<SubtitleBitmap>>>>;

/// The newest published [`EngineState`], shared with [`PlayerHandle`] as an
/// immutable snapshot: readers clone the `Arc`, never the state, under the
/// lock.
type SharedState = Arc<Mutex<Arc<EngineState>>>;

fn stopped_error() -> PlayerError {
    PlayerError::Io(std::io::Error::new(
        std::io::ErrorKind::BrokenPipe,
        "player engine stopped",
    ))
}

/// Controls a running engine. Dropping it stops and joins the worker.
pub struct PlayerHandle {
    cmd_tx: Sender<EngineCommand>,
    /// The worker's master clock, frozen right away on a pause so it does
    /// not run on behind a decode iteration that is still busy.
    clock: Arc<MasterClock>,
    state: SharedState,
    diagnostics: Arc<Mutex<PlaybackDiagnostics>>,
    subtitle_bitmap: SharedBitmap,
    /// Bumped on every state publish.
    state_rev: Arc<AtomicU64>,
    /// Bumped when the static media description changes.
    meta_rev: Arc<AtomicU64>,
    stopped: Arc<AtomicBool>,
    /// The source's cancel token: knows of a read that keeps the worker.
    cancel: CancelToken,
    index: Arc<FilmIndex>,
    file: Option<FilmFile>,
    worker: Option<JoinHandle<()>>,
}

impl fmt::Debug for PlayerHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlayerHandle")
            .field("stopped", &self.stopped.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl PlayerHandle {
    /// Queue a command. Fails once the engine was stopped.
    pub fn send(&self, cmd: EngineCommand) -> Result<()> {
        if self.stopped.load(Ordering::Acquire) {
            return Err(stopped_error());
        }
        if cmd == EngineCommand::Stop {
            self.stop();
            return Ok(());
        }
        let pausing = match cmd {
            EngineCommand::Pause
            | EngineCommand::StepFrame
            | EngineCommand::StepFrameBackward
            | EngineCommand::Rest(true) => true,
            // Toggling from playing is the pause.
            EngineCommand::TogglePause => !self.state_arc().paused,
            _ => false,
        };
        if pausing {
            // Freeze the clock (and with it the audio device callback) on
            // this thread: the worker may sit in a slow decode or network
            // read before it gets to the command. Every command the worker
            // handles re-applies its own clock state, so an early freeze
            // is never stuck (a stale `TogglePause` that resumes just
            // unfreezes it again).
            self.clock.set_paused(true);
        }
        let urgent = matches!(
            cmd,
            EngineCommand::Play
                | EngineCommand::Pause
                | EngineCommand::TogglePause
                | EngineCommand::SeekAbsolute(_)
                | EngineCommand::SeekRelative(_)
                | EngineCommand::SelectAudio(_)
                | EngineCommand::NextAudioTrack
                | EngineCommand::SelectSubtitle(_)
                | EngineCommand::SelectForcedPictures(_)
                | EngineCommand::NextSubtitleTrack
                | EngineCommand::Again(Again { from: Some(_), .. })
                | EngineCommand::StepFrame
                | EngineCommand::StepFrameBackward
                | EngineCommand::Rest(_)
        );
        self.cmd_tx.send(cmd).map_err(|_| stopped_error())?;
        if urgent {
            // A read stuck on a silent server gives way to it.
            self.cancel.interrupt();
        }
        Ok(())
    }

    /// Pause or resume. A pause freezes the clock at once on the calling
    /// thread; resuming goes through the worker (it may still be buffering).
    pub fn set_paused(&self, paused: bool) -> Result<()> {
        self.send(if paused {
            EngineCommand::Pause
        } else {
            EngineCommand::Play
        })
    }

    /// Set or clear the A-B loop range `(start_secs, end_secs)`.
    pub fn set_ab_loop(&self, range: Option<(f64, f64)>) -> Result<()> {
        self.send(EngineCommand::SetAbLoop(range))
    }

    /// Clear any active A-B loop.
    pub fn clear_ab_loop(&self) -> Result<()> {
        self.send(EngineCommand::SetAbLoop(None))
    }

    /// Set the CPU spatial deinterlacing mode.
    pub fn set_deinterlace(&self, mode: DeinterlaceMode) -> Result<()> {
        self.send(EngineCommand::SetDeinterlace(mode))
    }

    /// The latest published state (a deep copy, made outside the lock).
    pub fn state(&self) -> EngineState {
        EngineState::clone(&self.state_arc())
    }

    /// The playback clock the worker presents against: hosts read due
    /// times from it ([`MasterClock::due_in`]) and set a present lead
    /// ([`MasterClock::set_present_lead`]).
    pub fn clock(&self) -> Arc<MasterClock> {
        Arc::clone(&self.clock)
    }

    /// The latest published state without copying it: the engine publishes
    /// an immutable snapshot, so this is one lock and a reference count.
    /// Except while the engine thread hangs in a network read and cannot
    /// publish: then a copy that says `buffering`.
    pub fn state_arc(&self) -> Arc<EngineState> {
        read_state(&self.state, &self.cancel)
    }

    /// The latest playback-quality diagnostics, published with the state
    /// (a plain copy: no allocation, no source strings).
    pub fn diagnostics(&self) -> PlaybackDiagnostics {
        *lock_state(&self.diagnostics)
    }

    /// What it takes to make stills of the film's key pictures beside it
    /// ([`crate::stills::Stills`]). `None` where that cannot be done: the
    /// container does not say where they are, or no decoder of ours makes them.
    pub fn still_source(&self) -> Option<&StillSource> {
        self.index.stills()
    }

    /// Whether it plays already while nobody knows yet whether there is any of the two: the
    /// film's index is still on its way.
    pub fn index_on_its_way(&self) -> bool {
        self.index.is_on_its_way()
    }

    /// When the lines of its subtitle tracks are shown, where the container says so.
    pub fn spoken(&self) -> Option<&Spoken> {
        self.index.spoken()
    }

    /// The file it plays; none of a playlist, or of a server that does not say how long it is.
    pub fn file(&self) -> Option<&FilmFile> {
        self.file.as_ref()
    }

    /// A cheap, cloneable reader of the published state for another thread
    /// (a host's frame pump): no channel, no copies.
    pub fn state_watch(&self) -> StateWatch {
        StateWatch {
            state: Arc::clone(&self.state),
            rev: Arc::clone(&self.state_rev),
            cancel: self.cancel.clone(),
            cmd_tx: self.cmd_tx.clone(),
            clock: Arc::clone(&self.clock),
        }
    }

    /// [`PlaybackDiagnostics::content_frame_ms`] alone, for hosts that need
    /// the frame duration on every poll but not the whole diagnostics copy.
    pub fn content_frame_ms(&self) -> f32 {
        lock_state(&self.diagnostics).content_frame_ms
    }

    /// The PGS picture on screen now, with its pixels (`None` when none is
    /// shown). Its `id` matches [`EngineState::subtitle_bitmap_id`]; hosts
    /// fetch it only when that id changes.
    pub fn subtitle_bitmap(&self) -> Option<SubtitleBitmap> {
        self.subtitle_bitmap_arc().map(Arc::unwrap_or_clone)
    }

    /// [`subtitle_bitmap`](Self::subtitle_bitmap) without copying the
    /// pixels: a shared reference to the picture on screen.
    pub fn subtitle_bitmap_arc(&self) -> Option<Arc<SubtitleBitmap>> {
        lock_state(&self.subtitle_bitmap).clone()
    }

    /// Revision of the published state: bumped on every publish (every
    /// change, and about 4 times a second while playing). A host polling
    /// [`state`](Self::state) can skip the copy while it is unchanged.
    pub fn state_rev(&self) -> u64 {
        self.state_rev.load(Ordering::Acquire)
    }

    /// Revision of the static media description in the state
    /// (`audio_tracks`, `subtitle_tracks`, `chapters`, `width`, `height`,
    /// `codec`, `hwdec`, `duration_secs`): bumped, before
    /// [`state_rev`](Self::state_rev), whenever one of them changes, so a
    /// host can leave those lists out of its updates while it is unchanged.
    pub fn meta_rev(&self) -> u64 {
        self.meta_rev.load(Ordering::Acquire)
    }

    /// A copy of the newest picture handed to the host, when it is a CPU
    /// frame: the screenshot source for software-decoded video. `Ok(None)`
    /// before the first picture and while pictures arrive as zero-copy
    /// DMA-BUFs (the host holds those; read them back with
    /// `dmabuf_egl::EglDmaBufRenderer::render_engine_frame_to_rgba`).
    /// Works while paused. The engine copies pictures for this only once a
    /// capture was asked for (and while the clock is frozen), so the first
    /// capture during playback answers with the next picture shown, and a
    /// first capture right after pausing playback with the next queued one.
    /// Fails once the engine stopped or when the worker does not answer
    /// within two seconds.
    pub fn capture_cpu_frame(&self) -> Result<Option<VideoFrame>> {
        let (tx, rx) = channel::bounded(1);
        self.send(EngineCommand::CaptureCpuFrame(FrameReply(tx)))?;
        rx.recv_timeout(CAPTURE_TIMEOUT).map_err(|e| match e {
            RecvTimeoutError::Timeout => PlayerError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "frame capture timed out",
            )),
            RecvTimeoutError::Disconnected => stopped_error(),
        })
    }

    /// Frame capture for screenshots; the same as
    /// [`capture_cpu_frame`](Self::capture_cpu_frame).
    pub fn capture_frame(&self) -> Result<Option<VideoFrame>> {
        self.capture_cpu_frame()
    }

    /// Ask the worker to stop. Idempotent; does not wait. The stop flag is
    /// also the source's network cancel token ([`EngineConfig::cancel`]):
    /// reads, retries and reconnects blocked on the network give up at once,
    /// so [`Self::join`] and drop return promptly even on a stalled network.
    pub fn stop(&self) {
        if !self.stopped.swap(true, Ordering::AcqRel) {
            let _ = self.cmd_tx.send(EngineCommand::Stop);
        }
    }

    /// Stop and wait for the worker thread to finish.
    pub fn join(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop();
        if let Some(worker) = self.worker.take() {
            // Never join ourselves (a handle dropped on the worker thread).
            if worker.thread().id() != thread::current().id() {
                let _ = worker.join();
            }
        }
    }
}

impl Drop for PlayerHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Reads the engine's published state from any thread (see
/// [`PlayerHandle::state_watch`]); outlives neither more nor less than the
/// shared snapshot it points at, and never keeps the engine running.
#[derive(Clone)]
pub struct StateWatch {
    state: SharedState,
    rev: Arc<AtomicU64>,
    cancel: CancelToken,
    cmd_tx: Sender<EngineCommand>,
    clock: Arc<MasterClock>,
}

impl fmt::Debug for StateWatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StateWatch")
            .field("rev", &self.rev())
            .finish_non_exhaustive()
    }
}

impl StateWatch {
    /// The same as [`PlayerHandle::state_rev`].
    pub fn rev(&self) -> u64 {
        self.rev.load(Ordering::Acquire)
    }

    /// The same as [`PlayerHandle::state_arc`].
    pub fn state_arc(&self) -> Arc<EngineState> {
        read_state(&self.state, &self.cancel)
    }

    /// The same as [`PlayerHandle::set_paused`], for when the system asks and
    /// the interface may not be there. (Nothing happens once it was stopped.)
    pub fn set_paused(&self, paused: bool) {
        let command = if paused {
            self.clock.set_paused(true);
            EngineCommand::Pause
        } else {
            EngineCommand::Play
        };
        if self.cmd_tx.send(command).is_ok() {
            self.cancel.interrupt();
        }
    }

    /// [`EngineCommand::Rest`], for when the interface is not there.
    pub fn rest(&self, on: bool) {
        if on {
            self.clock.set_paused(true);
        }
        if self.cmd_tx.send(EngineCommand::Rest(on)).is_ok() {
            self.cancel.interrupt();
        }
    }
}

/// The published state; says `buffering` while the engine thread hangs in a
/// read.
fn read_state(state: &SharedState, cancel: &CancelToken) -> Arc<EngineState> {
    let mut st = Arc::clone(&lock_state(state));
    if st.loaded && !st.buffering && !st.ended && st.error.is_none() && cancel.read_stalled() {
        Arc::make_mut(&mut st).buffering = true;
    }
    st
}

/// Copies `src` into `dst`, reusing `dst`'s plane buffers when it holds a
/// frame already (no allocation while the picture size stays the same).
fn copy_frame_into(dst: &mut Option<VideoFrame>, src: &VideoFrame) {
    let Some(d) = dst else {
        *dst = Some(src.clone());
        return;
    };
    // Exhaustive on purpose: a new field must be copied here too.
    let VideoFrame {
        width,
        height,
        pts_secs,
        format,
        color_space,
        transfer,
        color_range,
        hdr_metadata,
        sar,
        rotation_deg,
        y_plane,
        y_stride,
        uv_plane,
        uv_stride,
        chroma_location,
        dovi,
    } = src;
    d.width = *width;
    d.height = *height;
    d.pts_secs = *pts_secs;
    d.format = *format;
    d.color_space = *color_space;
    d.transfer = *transfer;
    d.color_range = *color_range;
    d.hdr_metadata = *hdr_metadata;
    d.sar = *sar;
    d.rotation_deg = *rotation_deg;
    d.y_plane.clone_from(y_plane);
    d.y_stride = *y_stride;
    d.uv_plane.clone_from(uv_plane);
    d.uv_stride = *uv_stride;
    d.chroma_location = *chroma_location;
    d.dovi.clone_from(dovi);
}

/// Everything [`PlayerEngine::start`] hands the host.
pub(crate) type EngineParts = (PlayerHandle, Receiver<EngineFrame>, Receiver<EngineState>);

/// Entry point of the embeddable engine.
#[derive(Debug, Clone, Copy, Default)]
pub struct PlayerEngine;

impl PlayerEngine {
    /// Open `config.source` and start playing on a worker thread.
    ///
    /// Fails when the source cannot be opened, has nothing playable, its
    /// video codec has no decoder, or audio output is on and none of its
    /// audio tracks can be decoded (so the host can fall back to another
    /// player instead of playing muted). A missing audio device only
    /// mutes playback; a bad external subtitle file is reported in
    /// [`EngineState::error`].
    pub fn start(config: EngineConfig) -> Result<EngineParts> {
        // Its own token: a config reused for another start must not come
        // with the previous playback's (cancelled) one.
        Self::start_cancellable(config, CancelToken::new())
    }

    /// [`Self::start`] that the host can give up on while the source is still
    /// being opened: once `cancel` is cancelled the network waits end and no
    /// decoder (nor its output window) is opened any more. The token then
    /// belongs to the playback: cancelling it later stops that.
    pub fn start_cancellable(mut config: EngineConfig, cancel: CancelToken) -> Result<EngineParts> {
        config.cancel = cancel;
        config.cancel.limit_answers(Some(OPEN_ANSWER_LIMIT));
        let began = Instant::now();
        let (demuxer, http_stats) = open_source(&config)?;
        log::debug!(
            "the source is open after {} ms",
            began.elapsed().as_millis()
        );
        if config.cancel.is_cancelled() {
            return Err(PlayerError::Network("open: cancelled".into()));
        }
        // An HEVC stream may say it is Dolby Vision only in its RPUs: the
        // profile must be known before the decoder and output are chosen.
        let reads_on = || {
            if let Some(http) = &http_stats {
                http.reads_on();
            }
        };
        let demuxer =
            crate::demux::dovi_probe::DoviProbe::wrap_at(demuxer, config.start_secs, reads_on);
        log::debug!(
            "its first picture came after {} ms",
            began.elapsed().as_millis()
        );
        let (video_dec, using_hwdec) = match demuxer.info().video.clone() {
            Some(mut track) => {
                // Its frame rate too, where only the bitstream says it.
                crate::framerate::complete_track(&mut track);
                let track = &track;
                let (dec, hw) = open_video(track, config.prefer_hwdec)?;
                let (dec, hw) = prefer_software_start(
                    track,
                    dec,
                    hw,
                    config.prefer_dmabuf,
                    crate::swdec::open_software,
                );
                (Some(dec), hw)
            }
            None => (None, false),
        };
        log::debug!(
            "its decoder is there after {} ms",
            began.elapsed().as_millis()
        );
        if !using_hwdec {
            // Software pictures live in system memory.
            config.prefer_dmabuf = false;
        }
        launch_with(config, demuxer, video_dec, using_hwdec, http_stats)
    }
}

/// Opens a decoder for `track`: the OS's hardware decoder first when
/// `prefer_hwdec`, else ours on the processor; whichever it is, the other kind
/// when it cannot open. Also says whether the decoder is the hardware one.
fn open_video(track: &VideoTrackInfo, prefer_hwdec: bool) -> Result<(Box<dyn VideoDecoder>, bool)> {
    let hopeless = software_decode_hopeless(crate::decoders::WEAK_PROCESSOR, track);
    if !prefer_hwdec && !hopeless {
        match crate::swdec::open_software(track) {
            Ok(dec) => return Ok((dec, false)),
            Err(e) => log::info!("no software decoder ({e}); using the hardware one"),
        }
    }
    match crate::hwdec::create_video_decoder(track) {
        Ok(dec) => Ok((dec, true)),
        Err(hw_err) if hopeless => {
            log::warn!(
                "no hardware decoder for {}x{} ({hw_err}), and this processor is far too slow",
                track.width,
                track.height
            );
            Err(hw_err)
        }
        Err(hw_err) => {
            log::info!("hardware decoder unavailable ({hw_err}); trying the software decoder");
            match crate::swdec::open_software(track) {
                Ok(dec) => {
                    log::info!("using the {} software decoder", dec.name());
                    Ok((dec, false))
                }
                Err(sw_err) => {
                    log::warn!("software decoder unavailable too ({sw_err})");
                    Err(match hw_err {
                        PlayerError::UnsupportedCodec(msg) => PlayerError::UnsupportedCodec(
                            format!("{msg}; software decoder: {sw_err}"),
                        ),
                        PlayerError::HwDec(msg) => {
                            PlayerError::HwDec(format!("{msg}; software decoder: {sw_err}"))
                        }
                        other => other,
                    })
                }
            }
        }
    }
}

/// Swaps a freshly opened hardware decoder for software when CPU pictures
/// are wanted (`prefer_dmabuf` off) and the hardware decoder says copying
/// its pictures out costs more than decoding them on the CPU (Apple AVD 4K
/// Main10). Keeps the hardware decoder when software cannot open; a
/// software-only start or zero-copy output is left as it is.
fn prefer_software_start(
    track: &VideoTrackInfo,
    dec: Box<dyn VideoDecoder>,
    using_hwdec: bool,
    prefer_dmabuf: bool,
    sw_open: SoftwareOpener,
) -> (Box<dyn VideoDecoder>, bool) {
    if !using_hwdec || prefer_dmabuf || !dec.prefer_software_for_cpu_frames() {
        return (dec, using_hwdec);
    }
    match sw_open(track) {
        Ok(sw) => {
            log::info!(
                "{} pictures are slow to copy out; using the {} software decoder",
                dec.name(),
                sw.name()
            );
            (sw, false)
        }
        Err(e) => {
            log::info!("software decoder unavailable ({e}); keeping {}", dec.name());
            (dec, true)
        }
    }
}

/// Whether software decoding of `track` could never keep up on a `weak`
/// processor ([`crate::decoders::WEAK_PROCESSOR`]): 4K-class pictures, or
/// 10-bit HEVC above 1080p, run at a few pictures a second there. MediaCodec
/// already moves from zero-copy to system-memory output by itself, so
/// hardware errors that still reach the engine end playback (the host may try
/// another source) instead of starting a software decoder.
fn software_decode_hopeless(weak: bool, track: &VideoTrackInfo) -> bool {
    if !weak {
        return false;
    }
    let pixels = u64::from(track.width) * u64::from(track.height);
    let ten_bit = track.dolby_vision_profile.is_some()
        || matches!(
            track.transfer,
            Some(TransferFunction::Pq | TransferFunction::Hlg)
        );
    pixels > 2560 * 1440 || (track.codec == VideoCodec::Hevc && ten_bit && pixels > 1920 * 1088)
}

/// Opens a software decoder for a hardware-to-software switch mid-stream.
type SoftwareOpener = fn(&VideoTrackInfo) -> Result<Box<dyn VideoDecoder>>;

fn is_http(source: &str) -> bool {
    ["http://", "https://"].iter().any(|scheme| {
        source
            .get(..scheme.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(scheme))
    })
}

/// Opens the source (and its separate audio source, side by side) with
/// [`open_one`]; the video's [`HttpStatsHandle`] comes back when it streams
/// through a range reader.
fn open_source(config: &EngineConfig) -> Result<(Box<dyn Demuxer>, Option<HttpStatsHandle>)> {
    let Some(audio_url) = config.audio_url() else {
        return open_one(&config.source, config, false);
    };
    // Both are network round trips (connect, probe, index): open them side
    // by side instead of one after the other.
    let (video, audio) = thread::scope(|s| {
        let audio = thread::Builder::new()
            .name("veylo-open-audio".into())
            .spawn_scoped(s, || open_one(audio_url, config, true));
        let video = open_one(&config.source, config, false);
        let audio = match audio {
            Ok(handle) => handle
                .join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic)),
            // No thread to spare: open it here.
            Err(_) => open_one(audio_url, config, true),
        };
        (video, audio)
    });
    let (video, stats) = video?;
    let (audio, _) = audio?;
    Ok((
        Box::new(crate::demux::DualSourceDemuxer::new(video, audio)),
        stats,
    ))
}

/// Separate audio tracks carry a tiny fraction of video's bitrate, so a 4 MiB
/// HTTP RAM cache (16 x 256 KiB blocks = minutes of audio) avoids holding a
/// second 64 MiB cache alongside the video stream.
const DUAL_AUDIO_HTTP_BLOCKS: usize = 16;

/// Opens one source for [`open_source`]. HTTP(S) sources are requested
/// once ([`crate::demux::open_http`]): progressive files stream through an
/// [`crate::io::HttpRangeReader`] (with the configured disk cache and
/// connections), servers without byte ranges are read front to back, and
/// playlists open as HLS / DASH; an unreachable server fails at once. All
/// of it is cancelled by the engine's stop.
fn open_one(
    source: &str,
    config: &EngineConfig,
    audio_only: bool,
) -> Result<(Box<dyn Demuxer>, Option<HttpStatsHandle>)> {
    if !is_http(source) {
        return Ok((crate::demux::open_source(source, &config.headers)?, None));
    }
    let mut http = HttpConfig {
        headers: config.headers.clone(),
        start_at: config.start_at.clone().filter(|_| !audio_only),
        disk_cache_bytes: if audio_only {
            0
        } else {
            config.disk_cache_bytes
        },
        disk_cache_dir: config.cache_dir.clone().map(DiskCache::dir_in),
        parallel_connections: if audio_only {
            1
        } else {
            config.parallel_connections.max(1)
        },
        goes_on: config.start_secs <= 0.0,
        stream: StreamHints {
            start_secs: config.start_secs,
            ..config.stream.clone()
        },
        cancel: Some(config.cancel.clone()),
        ..HttpConfig::default()
    };
    if audio_only {
        http.max_cached_blocks = DUAL_AUDIO_HTTP_BLOCKS;
    } else if config.memory_cache_bytes > 0 {
        let blocks = config.memory_cache_bytes / http.block_size as u64;
        http.max_cached_blocks = usize::try_from(blocks).unwrap_or(usize::MAX);
    }
    let (demuxer, stats) = crate::demux::open_http(source, http)?;
    if let Some(stats) = &stats {
        let rate = source_byte_rate(None, stats.content_length(), demuxer.info().duration_secs);
        stats.film_takes(rate.unwrap_or(0.0));
    }
    Ok((demuxer, stats))
}

/// Starts the worker on an opened demuxer and a non-hardware video decoder.
#[cfg(test)]
fn launch(
    config: EngineConfig,
    demuxer: Box<dyn Demuxer>,
    video_dec: Option<Box<dyn VideoDecoder>>,
    http_stats: Option<HttpStatsHandle>,
) -> Result<EngineParts> {
    launch_with(config, demuxer, video_dec, false, http_stats)
}

/// Starts the worker on an opened demuxer and video decoder; `using_hwdec`
/// says the decoder is VA-API (and may be swapped for software).
pub(crate) fn launch_with(
    config: EngineConfig,
    demuxer: Box<dyn Demuxer>,
    video_dec: Option<Box<dyn VideoDecoder>>,
    using_hwdec: bool,
    http_stats: Option<HttpStatsHandle>,
) -> Result<EngineParts> {
    let built = build_worker_with(config, demuxer, video_dec, using_hwdec, http_stats)?;
    let worker = built.worker;
    let shared = built.shared;
    let panic_out = PanicOutlet {
        shared: Arc::clone(&shared),
        state_rev: Arc::clone(&built.state_rev),
        clock: Arc::clone(&built.clock),
        tx: worker.state_out.tx.clone(),
        drain: worker.state_out.drain.clone(),
    };
    let thread = thread::Builder::new()
        .name("veylo-engine".into())
        .spawn(move || {
            #[cfg(target_os = "android")]
            {
                raise_engine_priority();
                // A codec without a free input buffer hands the packet back
                // instead of blocking presentation.
                crate::hwdec::mediacodec::set_nonblocking_input(true);
            }
            if std::panic::catch_unwind(AssertUnwindSafe(move || worker.run())).is_err() {
                panic_out.report();
            }
        })?;

    let handle = PlayerHandle {
        cmd_tx: built.cmd_tx,
        clock: built.clock,
        state: shared,
        diagnostics: built.diagnostics,
        subtitle_bitmap: built.bitmap,
        state_rev: built.state_rev,
        meta_rev: built.meta_rev,
        stopped: built.stopped,
        cancel: built.cancel,
        index: built.index,
        file: built.file,
        worker: Some(thread),
    };
    Ok((handle, built.frame_rx, built.state_rx))
}

/// What the engine thread keeps aside to report a worker that panicked
/// (the worker itself is gone with the unwind).
struct PanicOutlet {
    shared: SharedState,
    state_rev: Arc<AtomicU64>,
    clock: Arc<MasterClock>,
    tx: Sender<EngineState>,
    drain: Receiver<EngineState>,
}

impl PanicOutlet {
    /// Publishes the final state like a normal finish: unloaded with the
    /// fatal `error`, on the shared snapshot (with a new revision) and on
    /// the state channel, with the clock stopped.
    fn report(self) {
        self.clock.set_paused(true);
        let snapshot = {
            let mut guard = lock_state(&self.shared);
            let st = Arc::make_mut(&mut guard);
            st.loaded = false;
            st.buffering = false;
            st.error = Some("playback thread panicked".into());
            EngineState::clone(st)
        };
        self.state_rev.fetch_add(1, Ordering::AcqRel);
        if let Err(TrySendError::Full(state)) = self.tx.try_send(snapshot) {
            // The newest state wins over a stale one the host has not read.
            let _ = self.drain.try_recv();
            let _ = self.tx.try_send(state);
        }
    }
}

/// A prepared worker and the host ends of its channels.
struct BuiltWorker {
    worker: Worker,
    cmd_tx: Sender<EngineCommand>,
    clock: Arc<MasterClock>,
    shared: SharedState,
    diagnostics: Arc<Mutex<PlaybackDiagnostics>>,
    bitmap: SharedBitmap,
    state_rev: Arc<AtomicU64>,
    meta_rev: Arc<AtomicU64>,
    stopped: Arc<AtomicBool>,
    cancel: CancelToken,
    index: Arc<FilmIndex>,
    file: Option<FilmFile>,
    frame_rx: Receiver<EngineFrame>,
    state_rx: Receiver<EngineState>,
}

/// Builds and prepares the worker (non-hardware decoder) without starting
/// its thread.
#[cfg(test)]
fn build_worker(
    config: EngineConfig,
    demuxer: Box<dyn Demuxer>,
    video_dec: Option<Box<dyn VideoDecoder>>,
    http_stats: Option<HttpStatsHandle>,
) -> Result<BuiltWorker> {
    build_worker_with(config, demuxer, video_dec, false, http_stats)
}

/// Builds and prepares the worker without starting its thread.
fn build_worker_with(
    config: EngineConfig,
    mut demuxer: Box<dyn Demuxer>,
    video_dec: Option<Box<dyn VideoDecoder>>,
    using_hwdec: bool,
    http_stats: Option<HttpStatsHandle>,
) -> Result<BuiltWorker> {
    let info = demuxer.info().clone();
    let mut audio_tracks = all_audio_tracks(&info);
    if video_dec.is_none() && audio_tracks.is_empty() {
        return Err(PlayerError::Demux(
            "no playable video or audio track".into(),
        ));
    }
    let clock = Arc::new(MasterClock::new());
    let default_audio = info
        .audio
        .as_ref()
        .and_then(|a| audio_tracks.iter().position(|t| t.track_id == a.track_id))
        .or(if audio_tracks.is_empty() {
            None
        } else {
            Some(0)
        });
    let opened = if config.enable_audio_output {
        open_audio(
            &mut audio_tracks,
            default_audio,
            demuxer.as_mut(),
            &clock,
            config.audio_output_config(),
            config.audio_dsp.sanitized(),
        )?
    } else {
        OpenedAudio {
            dec: None,
            out: None,
            index: default_audio,
            error: None,
        }
    };
    let (audio_dec, audio_out, audio_index) = (opened.dec, opened.out, opened.index);
    let output_wanted = (audio_dec.is_some() && audio_out.is_none()).then(|| (Instant::now(), 0));
    let index = FilmIndex::of(&config, demuxer.as_ref(), http_stats.as_ref());
    let index = Arc::new(index);
    let file = FilmFile::new(http_stats.as_ref(), local_source(&config));
    // Remote sources reconnect after a network error mid-stream.
    let remote = is_http(&config.source) || config.audio_url().is_some_and(is_http);
    let most = if remote { Most::NETWORK } else { Most::FILE };
    let open_again: Reopen = {
        let config = config.clone();
        Arc::new(move |at: f64, quality: Option<u64>| {
            // (A stream loads what is there first, in the quality it had.)
            let mut config = config.clone();
            (config.start_secs, config.stream.quality) = (at, quality);
            let (demuxer, stats) = open_source(&config)?;
            Ok((
                ReadAhead::around(demuxer, config.cancel.clone(), most),
                stats,
            ))
        })
    };
    let reopen = remote.then(|| Arc::clone(&open_again));
    let on_disk = local_source(&config).filter(|path| !remote && path.is_file());
    let growing = on_disk.map(|path| Growing {
        len: file_len(&path),
        path,
        reopen: open_again,
    });
    let reserves = demuxer.reserves();
    // What the network or a drive keeps waiting must not keep the pictures
    // waiting.
    let demuxer = if remote || growing.is_some() {
        ReadAhead::around(demuxer, config.cancel.clone(), most)
    } else {
        demuxer
    };

    let (frame_tx, frame_rx) = channel::bounded(FRAME_CHANNEL_DEPTH);
    let (state_tx, state_rx) = channel::bounded(STATE_CHANNEL_DEPTH);
    let (cmd_tx, cmd_rx) = channel::unbounded();
    let shared: SharedState = Arc::new(Mutex::new(Arc::new(EngineState::default())));
    let diagnostics = Arc::new(Mutex::new(PlaybackDiagnostics::default()));
    let bitmap: SharedBitmap = Arc::new(Mutex::new(None));
    let state_rev = Arc::new(AtomicU64::new(0));
    let meta_rev = Arc::new(AtomicU64::new(0));
    // Shared with the source's network cancel token (see `EngineConfig::cancel`).
    let stopped = config.cancel.flag();
    let trace = TraceSink::from_env(video_dec.as_ref().map_or("", |d| d.name()));

    let mut worker = Worker {
        duration: if info.duration_secs.is_finite() && info.duration_secs > 0.0 {
            info.duration_secs
        } else {
            0.0
        },
        audio_index,
        audio_tracks,
        subtitle_tracks: info.subtitle_tracks.clone(),
        demuxer,
        video_dec,
        using_hwdec,
        sw_open: crate::swdec::open_software,
        prefer_dmabuf: config.prefer_dmabuf,
        audio_dec,
        audio_out,
        audio_output_enabled: config.enable_audio_output,
        audio_output_config: config.audio_output_config(),
        volume: 1.0,
        muted: false,
        audio_delay: 0.0,
        audio_dsp: config.audio_dsp.sanitized(),
        reserves,
        http_stats,
        bitmap_shared: Arc::clone(&bitmap),
        last_bitmap_id: 0,
        fps_window: None,
        sync: AvSync::new(Arc::clone(&clock)),
        clock,
        cmd_rx,
        stopped: Arc::clone(&stopped),
        cancel: config.cancel.clone(),
        frame_tx,
        frame_drain: frame_rx.clone(),
        state_out: StateOutlet::new(state_tx, state_rx.clone()),
        shared: Arc::clone(&shared),
        state: EngineState::default(),
        queue: VecDeque::new(),
        pending_video: PendingVideo::default(),
        video_input_retry_at: None,
        paused: false,
        buffering: true,
        demux_eos: false,
        packet_awaited: false,
        eos: false,
        ended: false,
        seek_floor: None,
        seek_preview: None,
        on_screen_pts: None,
        seeks: 0,
        floor_holdback: None,
        back_step: false,
        eos_flush_stalled_since: None,
        eos_flush_given_up: false,
        preview_pending: false,
        resting: false,
        let_go: false,
        streamed_subs: SubtitleEngine::new(),
        index: Arc::clone(&index),
        film: file.clone(),
        coming: None,
        scout: None,
        external_subs: None,
        external_load: None,
        subtitle_source: SubtitleSource::Off,
        subtitle_enabled: true,
        subtitle_delay: 0.0,
        again: None,
        beside: false,
        subtitle_text_window: None,
        dirty: true,
        next_publish: Instant::now(),
        state_rev: Arc::clone(&state_rev),
        meta_rev: Arc::clone(&meta_rev),
        published_meta: None,
        next_subtitle_check: Instant::now(),
        subtitle_tick: false,
        last_cpu_frame_bytes: 0,
        late_drop_streak: 0,
        catch_up_floor: false,
        initial_hwdec_failures: 0,
        // (Android's and LG's own decoders watch themselves.)
        silent_hw: SilentHwWatch::new(
            !(using_hwdec && cfg!(any(target_os = "android", feature = "webos"))),
        ),
        unsupported_hw_kept: false,
        video_held: false,
        mid_stream_hwdec_failures: 0,
        slow_hw: SlowHwWatch::new(using_hwdec && !cfg!(target_os = "android")),
        fatal: false,
        last_zc_format: None,
        zc_allocation_tight: false,
        video_track: info.video.clone().map(|mut t| {
            crate::framerate::complete_track(&mut t);
            t
        }),
        dovi: info
            .video
            .as_ref()
            .and_then(crate::bitstream::dovi_rpu::RpuTracker::for_track),
        fps_estimator: crate::framerate::PtsEstimator::default(),
        rebuffering: false,
        last_delivered_pts: None,
        last_video_read_pts: None,
        last_audio_read_pts: None,
        stream_bytes: 0,
        stream_span_secs: 0.0,
        start_lead_secs: config.start_lead_secs,
        lead_wait_since: None,
        lead_line: LeadLine {
            known: config.stream.line_bps.map_or(0.0, |bits| bits / 8.0),
            since: None,
        },
        stalls: 0,
        last_stall: None,
        reopen,
        growing,
        reopening: None,
        reconnect: None,
        outage: None,
        cut_short: false,
        halted: false,
        resume_seek: None,
        resume_track: None,
        audio_decode_errors: 0,
        mute_since: None,
        sound_floor: None,
        rebase: Rebase::default(),
        shown_at: None,
        drained_since: None,
        to_the_end: None,
        clock_watch: None,
        audio_stall_drops: 0,
        output_wanted,
        #[cfg(all(test, not(target_os = "android")))]
        test_deviceless_audio: false,
        #[cfg(all(test, not(target_os = "android")))]
        test_missing_outputs: 0,
        step_pending: false,
        stepped: false,
        last_cpu_frame: None,
        last_cpu_missed: false,
        last_clock_frozen: None,
        capture_armed: false,
        pending_captures: Vec::new(),
        capture_stamps: VecDeque::new(),
        ab_loop: None,
        deinterlace: DeinterlaceMode::Auto,
        interlace: None,
        comb: CombMeter::default(),
        diag: EngineDiag::new(),
        diag_shared: Arc::clone(&diagnostics),
        trace,
    };
    if let Some(error) = opened.error {
        // Audio-only trouble: playback goes on video-only, so it must not
        // read as a fatal `error` (hosts fall back to another player on it).
        log::warn!("{error}");
        worker.state.audio_error = Some(error);
    }
    worker.prepare(&info, &config);
    let clock = Arc::clone(&worker.clock);
    Ok(BuiltWorker {
        worker,
        cmd_tx,
        clock,
        shared,
        diagnostics,
        bitmap,
        state_rev,
        meta_rev,
        stopped,
        cancel: config.cancel,
        index,
        file,
        frame_rx,
        state_rx,
    })
}

/// Where the source is on this device, if it is.
fn local_source(config: &EngineConfig) -> Option<PathBuf> {
    let here = (!is_http(&config.source)).then(|| crate::demux::local_path(&config.source));
    here?.ok()
}

/// Opens a decoder and the device for the first decodable audio track,
/// trying `preferred` first, and selects it in the demuxer. Returns the
/// chosen track index.
///
/// Fails with [`PlayerError::UnsupportedCodec`] when the file has audio
/// but no track's codec is supported, so the host can switch players
/// rather than play muted. Any other failure (a decoder that will not open
/// for another reason) mutes audio; without a device the decoder stays, for
/// when there is one.
/// What [`open_audio`] opened, and why audio is off when it is.
struct OpenedAudio {
    dec: Option<AudioDecoder>,
    out: Option<AudioOutput>,
    index: Option<usize>,
    /// Set when the file has audio but none will be heard.
    error: Option<String>,
}

fn open_audio(
    tracks: &mut [AudioTrackInfo],
    preferred: Option<usize>,
    demuxer: &mut dyn Demuxer,
    clock: &Arc<MasterClock>,
    output: AudioOutputConfig,
    dsp: AudioDspSettings,
) -> Result<OpenedAudio> {
    let muted = |index, error: String| OpenedAudio {
        dec: None,
        out: None,
        index,
        error: Some(error),
    };
    let Some((index, mut dec)) = pick_audio_decoder(tracks, preferred)? else {
        if tracks.is_empty() {
            return Ok(OpenedAudio {
                dec: None,
                out: None,
                index: preferred,
                error: None,
            });
        }
        return Ok(muted(preferred, "no audio decoder could be opened".into()));
    };
    if Some(index) != preferred {
        let id = tracks[index].track_id;
        match select_demuxer_audio(demuxer, &mut tracks[index]) {
            Ok(false) => {}
            Ok(true) => match AudioDecoder::new(&tracks[index]) {
                Ok(fresh) => dec = fresh,
                Err(e) => {
                    log::warn!("audio track {id} not decoded ({e}); video only");
                    let error = format!("audio track {id} cannot be decoded: {e}");
                    return Ok(muted(Some(index), error));
                }
            },
            Err(e) => {
                log::warn!("selecting audio track {id} failed ({e}); video only");
                let error = format!("selecting audio track {id} failed: {e}");
                return Ok(muted(preferred, error));
            }
        }
    }
    let track = &tracks[index];
    let (rate, channels) = output_format(track);
    match AudioOutput::new_with_config(rate, channels, Arc::clone(clock), output) {
        Ok(out) => {
            // Before the track: they decide what it is played as.
            out.set_dsp(dsp);
            out.set_track(track);
            Ok(OpenedAudio {
                dec: Some(dec),
                out: Some(out),
                index: Some(index),
                error: None,
            })
        }
        Err(e) => {
            log::warn!("no audio output ({e}); video only");
            Ok(OpenedAudio {
                dec: Some(dec),
                ..muted(Some(index), format!("no audio output: {e}"))
            })
        }
    }
}

/// The rate and the channels a track's output is opened with. What the
/// container does not say its first frame does, and the output follows.
fn output_format(track: &AudioTrackInfo) -> (u32, u16) {
    match (track.sample_rate, track.channels) {
        (0, _) | (_, 0) => (48_000, 2),
        said => said,
    }
}

/// The first track, `preferred` first, whose decoder opens. `Ok(None)`
/// when there is no audio or decoders failed for reasons other than an
/// unsupported codec; an error when every track's codec is unsupported.
fn pick_audio_decoder(
    tracks: &[AudioTrackInfo],
    preferred: Option<usize>,
) -> Result<Option<(usize, AudioDecoder)>> {
    let order = preferred
        .filter(|&i| i < tracks.len())
        .into_iter()
        .chain((0..tracks.len()).filter(|&i| Some(i) != preferred));
    let mut unsupported = Vec::new();
    let mut other_failure = false;
    for i in order {
        let track = &tracks[i];
        match AudioDecoder::new(track) {
            Ok(dec) => {
                if Some(i) != preferred {
                    log::info!(
                        "audio track {} decoded instead of the default",
                        track.track_id
                    );
                }
                return Ok(Some((i, dec)));
            }
            Err(PlayerError::UnsupportedCodec(what)) => {
                log::warn!("audio track {} not decodable ({what})", track.track_id);
                unsupported.push(what);
            }
            Err(e) => {
                log::warn!("audio track {} not decoded ({e})", track.track_id);
                other_failure = true;
            }
        }
    }
    if unsupported.is_empty() || other_failure {
        return Ok(None);
    }
    Err(PlayerError::UnsupportedCodec(format!(
        "no decodable audio track ({})",
        unsupported.join(", ")
    )))
}

/// Has `demuxer` deliver `track`. HLS and DASH learn a track's real codec,
/// rate and channels only then: `track` takes them over (`true` when that
/// changed it), or its decoder would be built for another format.
fn select_demuxer_audio(demuxer: &mut dyn Demuxer, track: &mut AudioTrackInfo) -> Result<bool> {
    let id = track.track_id;
    let listed = |d: &dyn Demuxer| {
        let mut tracks = all_audio_tracks(d.info()).into_iter();
        tracks.find(|t| t.track_id == id)
    };
    let before = listed(demuxer);
    demuxer.select_audio_track(id)?;
    let after = listed(demuxer);
    match after {
        Some(learned) if Some(&learned) != before.as_ref() && learned != *track => {
            *track = learned;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// Every audio track, falling back to the selected one for demuxers that
/// do not list them.
fn all_audio_tracks(info: &MediaInfo) -> Vec<AudioTrackInfo> {
    if info.audio_tracks.is_empty() {
        info.audio.iter().cloned().collect()
    } else {
        info.audio_tracks.clone()
    }
}

fn codec_label(codec: &VideoCodec) -> String {
    match codec {
        VideoCodec::H264 => "h264".into(),
        VideoCodec::Hevc => "hevc".into(),
        VideoCodec::Av1 => "av1".into(),
        VideoCodec::Vp9 => "vp9".into(),
        VideoCodec::Unknown(name) => name.clone(),
    }
}

fn pixel_format_label(format: PixelFormat) -> &'static str {
    match format {
        PixelFormat::Nv12 => "nv12",
        PixelFormat::P010 => "p010",
        PixelFormat::Rgba8 => "rgba8",
    }
}

/// Hardware decode errors in a row before the first picture that end playback.
const MAX_INITIAL_HWDEC_FAILURES: u32 = 3;

/// Hardware decode errors in a row after pictures were decoded (no picture
/// in between) that replace the hardware decoder with software.
const MAX_MID_STREAM_HWDEC_FAILURES: u32 = 5;

/// Packets a hardware decoder may take after a keyframe (and past a seek's
/// target) without a single picture before it counts as stuck: well over
/// the deepest reordering (16 pictures) and any decoder's own delay.
const HWDEC_SILENT_PACKETS: u32 = 48;

/// How long that must have gone on as well. VA-API decodes as it is fed;
/// VideoToolbox and Media Foundation work behind the feeding thread, which
/// can hand over a burst before the first picture is due.
const HWDEC_SILENT_FOR: Duration = if cfg!(target_os = "linux") {
    Duration::ZERO
} else {
    Duration::from_secs(3)
};

/// The VA-API HEVC decoder refused a picture Apple AVD cannot take (over
/// its 4 MiB bitstream window) without submitting it.
const AVD_BITSTREAM_LIMIT: &str = "avd-bitstream-limit";

/// CPU pictures from a hardware decoder that [`SlowHwWatch`] leaves out at
/// the start: VA-API's readback trial times both copy paths on the first
/// eight pictures (four each), some of them on the slow one.
const SLOW_HW_WARMUP_PICTURES: u32 = 8;

/// A decode that hands out hardware CPU pictures is slow from this many
/// frame times per picture.
const SLOW_HW_DECODE_FACTOR: f32 = 2.0;

/// Slow decodes (each with a picture of its own) in one run before the
/// switch to software.
const SLOW_HW_DECODES_TO_SWITCH: u32 = 12;

/// Late pictures dropped in the same run before the switch.
const SLOW_HW_LATE_DROPS_TO_SWITCH: u32 = 12;

/// Decodes in time in a row that end a run: the hardware caught up.
const SLOW_HW_RECOVERED_AFTER: u32 = 8;

/// Watches a hardware decoder that hands out CPU pictures (copied out of
/// video memory, not zero-copy) for sustained, severe deadline misses: a
/// 4K 10-bit HEVC remux whose P010 copy-out takes about three frame times
/// per picture drops nearly every picture while software or DMA-BUF output
/// keep up.
///
/// A run counts decodes that handed out pictures during normal playback
/// (see [`Worker::slow_hw_watching`]) and the late pictures dropped then.
/// It asks for the switch once at least [`SLOW_HW_DECODES_TO_SWITCH`]
/// decodes took over [`SLOW_HW_DECODE_FACTOR`] frame times per picture, at
/// least half of the run's decodes were that slow and
/// [`SLOW_HW_LATE_DROPS_TO_SWITCH`] pictures were dropped late. Decodes
/// without a picture (reference-only or catch-up skips, near 0 ms) are no
/// samples, so they never dilute the run. A seek, re-buffer, pause, other
/// speed or preroll ends the run, and so do [`SLOW_HW_RECOVERED_AFTER`]
/// decodes in time in a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SlowHwWatch {
    /// Off on Android (no software decoding there), and for good once it
    /// asked for the switch.
    enabled: bool,
    /// Pictures still to leave out (see [`SLOW_HW_WARMUP_PICTURES`]).
    warmup_left: u32,
    /// Decodes with pictures in this run.
    decodes: u32,
    /// Of them, the slow ones.
    slow: u32,
    /// Late pictures dropped in this run.
    late_drops: u32,
    /// Decodes in time in a row.
    in_time: u32,
}

impl SlowHwWatch {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            warmup_left: SLOW_HW_WARMUP_PICTURES,
            decodes: 0,
            slow: 0,
            late_drops: 0,
            in_time: 0,
        }
    }

    /// Start a new run (the warm-up stays done).
    fn interrupt(&mut self) {
        self.decodes = 0;
        self.slow = 0;
        self.late_drops = 0;
        self.in_time = 0;
    }

    /// Stop watching for good.
    fn disable(&mut self) {
        self.enabled = false;
        self.interrupt();
    }

    /// A hardware decode handed out `pictures` CPU pictures in `decode_ms`;
    /// `budget_ms` is the frame time and `watching` says playback is normal.
    /// `true` when the decoder cannot keep up and should be replaced.
    fn on_decode(&mut self, decode_ms: f32, pictures: u32, budget_ms: f32, watching: bool) -> bool {
        if !self.enabled || pictures == 0 {
            return false;
        }
        if self.warmup_left > 0 {
            self.warmup_left = self.warmup_left.saturating_sub(pictures);
            return false;
        }
        if !watching || !(budget_ms.is_finite() && budget_ms > 0.0) || !decode_ms.is_finite() {
            self.interrupt();
            return false;
        }
        self.decodes = self.decodes.saturating_add(1);
        let per_picture = decode_ms / pictures as f32;
        if per_picture > budget_ms * SLOW_HW_DECODE_FACTOR {
            self.slow = self.slow.saturating_add(1);
            self.in_time = 0;
        } else {
            self.in_time += 1;
            if self.in_time >= SLOW_HW_RECOVERED_AFTER {
                self.interrupt();
                return false;
            }
        }
        self.should_switch()
    }

    /// A late picture was dropped (`watching`: during normal playback).
    fn on_late_drop(&mut self, watching: bool) {
        if self.enabled && self.warmup_left == 0 && watching {
            self.late_drops = self.late_drops.saturating_add(1);
        }
    }

    fn should_switch(&self) -> bool {
        self.enabled
            && self.slow >= SLOW_HW_DECODES_TO_SWITCH
            && self.late_drops >= SLOW_HW_LATE_DROPS_TO_SWITCH
            && self.slow.saturating_mul(2) >= self.decodes
    }
}

/// Watches for a hardware decoder that takes packet after packet and never
/// gives a picture (nor enough errors in a row): one whose keyframes fail
/// while everything after them is quietly skipped, or a stream without the
/// intra pictures it waits for. Without it the whole file would be read
/// with nothing to show.
///
/// It counts only from a keyframe on, as a decoder rightly skips what comes
/// before one, and only packets whose pictures would be shown (not a seek's
/// pre-roll). Any picture starts it over. Off on Android: MediaCodec has
/// its own such check, and moves between output modes by itself.
#[derive(Clone, Copy, Debug)]
struct SilentHwWatch {
    enabled: bool,
    keyframe_seen: bool,
    packets: u32,
    since: Option<Instant>,
}

impl SilentHwWatch {
    fn new(enabled: bool) -> Self {
        Self {
            enabled,
            keyframe_seen: false,
            packets: 0,
            since: None,
        }
    }

    /// A picture came out, or the decoder starts over (a seek).
    fn restart(&mut self) {
        *self = Self::new(self.enabled);
    }

    /// The decoder took a packet and gave nothing. `true` once it counts as
    /// stuck, `wait` after the first of them at the earliest.
    fn on_silent_packet(
        &mut self,
        keyframe: bool,
        shown: bool,
        now: Instant,
        wait: Duration,
    ) -> bool {
        self.keyframe_seen |= keyframe;
        if !self.enabled || !self.keyframe_seen || !shown {
            return false;
        }
        self.packets = self.packets.saturating_add(1);
        let since = *self.since.get_or_insert(now);
        self.silent_long_enough() && now.saturating_duration_since(since) >= wait
    }

    /// Enough packets went in without a picture (at the end of the stream,
    /// where the decoder was drained, no time needs to have passed).
    fn silent_long_enough(&self) -> bool {
        self.packets >= HWDEC_SILENT_PACKETS
    }
}

/// How many zero-copy frames the queue may hold for surfaces of `width` x
/// `height` in `format`. One until the first frame tells the size, and one
/// once an allocation failed (`allocation_tight`). Otherwise as many as fit
/// in [`ZERO_COPY_QUEUE_BUDGET_BYTES`], estimating each surface at 1.5x its
/// raw size for hardware alignment and tiling, within
/// [`MIN_ZERO_COPY_QUEUE`]..=[`MAX_QUEUED_VIDEO_FRAMES`]. Android's
/// MediaCodec sizes its image reader from it.
pub(crate) fn zero_copy_queue_limit(
    width: u32,
    height: u32,
    format: PixelFormat,
    allocation_tight: bool,
) -> usize {
    if allocation_tight || width == 0 || height == 0 {
        return 1;
    }
    let pixels = width as usize * height as usize;
    let raw = match format {
        PixelFormat::P010 => pixels * 3,
        PixelFormat::Nv12 => pixels * 3 / 2,
        PixelFormat::Rgba8 => pixels * 4,
    };
    let surface = (raw * 3 / 2).max(1);
    (ZERO_COPY_QUEUE_BUDGET_BYTES / surface).clamp(MIN_ZERO_COPY_QUEUE, MAX_QUEUED_VIDEO_FRAMES)
}

/// How many CPU pictures of `frame_bytes` each the queue may hold: as many
/// as fit in [`CPU_VIDEO_QUEUE_BUDGET_BYTES`], within
/// [`MIN_CPU_QUEUE`]..=[`MAX_QUEUED_VIDEO_FRAMES`] (the most while the
/// size is unknown).
fn cpu_queue_limit(frame_bytes: usize) -> usize {
    if frame_bytes == 0 {
        return MAX_QUEUED_VIDEO_FRAMES;
    }
    (CPU_VIDEO_QUEUE_BUDGET_BYTES / frame_bytes).clamp(MIN_CPU_QUEUE, MAX_QUEUED_VIDEO_FRAMES)
}

/// Bytes of a decoded CPU picture.
fn cpu_frame_bytes(frame: &VideoFrame) -> usize {
    frame.y_plane.len() + frame.uv_plane.len()
}

/// Expected bytes of a decoded CPU picture of `track` before the first
/// one is decoded: NV12, or P010 for HDR transfers.
fn track_frame_bytes(track: &VideoTrackInfo) -> usize {
    let pixels = track.width as usize * track.height as usize;
    let hdr = track.transfer.is_some_and(|t| t != TransferFunction::Sdr);
    if hdr {
        pixels * 3
    } else {
        pixels * 3 / 2
    }
}

/// Demuxed video packets waiting for room in the picture queue, with their
/// payload bytes counted as they come and go.
#[derive(Default)]
struct PendingVideo {
    packets: VecDeque<Packet>,
    bytes: usize,
}

impl PendingVideo {
    fn push_back(&mut self, packet: Packet) {
        self.bytes += packet.data.len();
        self.packets.push_back(packet);
    }

    /// Put back a packet the decoder turned away, first in line.
    fn push_front(&mut self, packet: Packet) {
        self.bytes += packet.data.len();
        self.packets.push_front(packet);
    }

    fn pop_front(&mut self) -> Option<Packet> {
        let packet = self.packets.pop_front()?;
        self.bytes = self.bytes.saturating_sub(packet.data.len());
        Some(packet)
    }

    fn clear(&mut self) {
        self.packets.clear();
        self.bytes = 0;
    }

    fn len(&self) -> usize {
        self.packets.len()
    }

    fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }

    fn front(&self) -> Option<&Packet> {
        self.packets.front()
    }

    fn back(&self) -> Option<&Packet> {
        self.packets.back()
    }

    /// Payload bytes of every packet held.
    fn bytes(&self) -> usize {
        self.bytes
    }
}

/// A hardware decode error that says surface memory ran out (VAStatus 0x2 is
/// `VA_STATUS_ERROR_ALLOCATION_FAILED`).
fn hwdec_allocation_failed(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("allocation") || lower.contains("memory") || lower.contains("out of") {
        return true;
    }
    lower.match_indices("0x2").any(|(i, m)| {
        let rest = &lower[i + m.len()..];
        let prev_hex = lower[..i]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        !prev_hex && !rest.chars().next().is_some_and(|c| c.is_ascii_hexdigit())
    })
}

/// A hardware decode error that leaves the decoder session unusable, or
/// that will repeat for the rest of the title (Apple AVD's bitstream limit:
/// switching right away keeps the kernel driver from ever faulting).
fn hwdec_session_dead(msg: &str) -> bool {
    msg.contains("VAStatus 0x17")
        || msg.contains(AVD_BITSTREAM_LIMIT)
        || msg.to_ascii_lowercase().contains("internal decoding error")
}

/// A decoder that turned the packet away because it has no room for input
/// right now (MediaCodec's non-blocking input): nothing was consumed, the
/// packet is offered again shortly. Not a decode error.
fn is_would_block(e: &PlayerError) -> bool {
    matches!(e, PlayerError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock)
}

/// A container frame rate worth matching the display to (0 otherwise).
fn nominal_fps(fps: f64) -> f64 {
    if fps.is_finite() && (1.0..=1000.0).contains(&fps) {
        fps
    } else {
        0.0
    }
}

/// How close to its due time the head picture must be for the worker to
/// wait for it instead of starting a decode (see [`Worker::decode_guard`]):
/// the decode time recent packets took at worst (p95) plus
/// [`PRESENT_SPIN`], at most 35 % of a frame (within [`PRESENT_SPIN`] and
/// [`MAX_DECODE_GUARD`]). Just [`PRESENT_SPIN`] while the clock is frozen,
/// without decode figures, without queue headroom (three pictures, or a
/// frame of 30 ms or more), and for a software decoder with fewer than two
/// pictures queued, whose decode is what keeps the queue from running dry.
/// A hardware decoder only hands the packet over (its input never blocks),
/// so it keeps the guard with a short queue as well.
fn decode_guard_for(
    queued: usize,
    frozen: bool,
    hardware: bool,
    frame_ms: f32,
    decode: &crate::diag::WindowStats,
) -> Duration {
    if frozen || (queued < 2 && !hardware) {
        return PRESENT_SPIN;
    }
    let has_headroom = queued >= 3 || (frame_ms.is_finite() && frame_ms >= 30.0);
    if !has_headroom {
        return PRESENT_SPIN;
    }
    if decode.n == 0 || !decode.p95.is_finite() || decode.p95 <= 0.0 {
        return PRESENT_SPIN;
    }
    let max_guard = if frame_ms.is_finite() && frame_ms > 0.0 {
        Duration::try_from_secs_f32((frame_ms * 0.35) / 1000.0)
            .unwrap_or(MAX_DECODE_GUARD)
            .clamp(PRESENT_SPIN, MAX_DECODE_GUARD)
    } else {
        MAX_DECODE_GUARD
    };
    // The p95 covers the slow decodes that would otherwise make a soon-due
    // picture late; the 35 % cap keeps most of every frame for decoding.
    let predicted = Duration::try_from_secs_f32(decode.p95 / 1000.0).unwrap_or(max_guard);
    (predicted + PRESENT_SPIN).clamp(PRESENT_SPIN, max_guard)
}

/// Run the calling (worker) thread at [`ENGINE_THREAD_NICE`].
#[cfg(target_os = "android")]
fn raise_engine_priority() {
    if let Err(why) = veylo_base::unix::step(ENGINE_THREAD_NICE) {
        log::debug!("engine thread priority unchanged ({why})");
    }
}

/// Hands `frame` the Dolby Vision reshaping of its RPU, unless the
/// decoder set one itself.
fn attach_dovi(frame: &mut EngineFrame, dovi: &mut crate::bitstream::dovi_rpu::RpuTracker) {
    let reshape = dovi.take(frame.pts_secs());
    let slot = match frame {
        EngineFrame::Cpu(f) => &mut f.dovi,
        EngineFrame::ZeroCopy(f) => &mut f.dovi,
    };
    if slot.is_none() {
        *slot = reshape;
    }
}

/// Decode one packet, preferring zero-copy export when asked.
fn decode_frames(
    dec: &mut dyn VideoDecoder,
    packet: &Packet,
    prefer_dmabuf: bool,
) -> Result<Vec<EngineFrame>> {
    if prefer_dmabuf {
        if let Some(frames) = dec.decode_dmabuf(packet)? {
            return Ok(frames.into_iter().map(EngineFrame::ZeroCopy).collect());
        }
    }
    Ok(dec
        .decode(packet)?
        .into_iter()
        .map(EngineFrame::Cpu)
        .collect())
}

/// Drain the decoder at end of stream, preferring zero-copy export.
fn flush_frames(dec: &mut dyn VideoDecoder, prefer_dmabuf: bool) -> Result<Vec<EngineFrame>> {
    if prefer_dmabuf {
        if let Some(frames) = dec.flush_dmabuf()? {
            return Ok(frames.into_iter().map(EngineFrame::ZeroCopy).collect());
        }
    }
    Ok(dec.flush()?.into_iter().map(EngineFrame::Cpu).collect())
}

/// Sends `item` on a bounded channel, discarding the oldest queued item
/// when full. Returns how many items were discarded.
fn send_newest<T>(tx: &Sender<T>, drain: &Receiver<T>, item: T) -> u64 {
    match tx.try_send(item) {
        Ok(()) => 0,
        Err(TrySendError::Full(item)) => {
            let stolen = u64::from(drain.try_recv().is_ok());
            stolen + u64::from(tx.try_send(item).is_err())
        }
        Err(TrySendError::Disconnected(_)) => 1,
    }
}

/// The worker's end of the host's [`EngineState`] channel.
///
/// The worker keeps a receiver of its own to drop stale states, so a host
/// that dropped (or never reads) its receiver never disconnects the
/// channel. Instead the outlet counts what the host read: once a full
/// channel went unread for [`STATE_HOST_IDLE_AFTER`] it stops making the
/// deep copy for the channel, until the host reads again (or the final
/// state, which is always sent).
#[derive(Debug)]
struct StateOutlet {
    tx: Sender<EngineState>,
    drain: Receiver<EngineState>,
    /// States put into the channel by us.
    sent: u64,
    /// States we took back out of it (stale ones).
    taken: u64,
    /// What the host had read at the last check.
    host_reads: u64,
    /// When the host was last seen reading (or the channel had room).
    host_seen: Instant,
    /// The host is not listening: skip the copy.
    idle: bool,
    /// The newest state was not sent while idle.
    behind: bool,
}

impl StateOutlet {
    fn new(tx: Sender<EngineState>, drain: Receiver<EngineState>) -> Self {
        Self {
            tx,
            drain,
            sent: 0,
            taken: 0,
            host_reads: 0,
            host_seen: Instant::now(),
            idle: false,
            behind: false,
        }
    }

    /// States the host has received so far.
    fn reads(&self) -> u64 {
        self.sent
            .wrapping_sub(self.taken)
            .wrapping_sub(self.tx.len() as u64)
    }

    /// Whether the host read since the last check, or the channel has
    /// room; updates the idle detection.
    fn host_active(&mut self, now: Instant) -> bool {
        let reads = self.reads();
        let active = reads != self.host_reads || self.tx.len() < STATE_CHANNEL_DEPTH;
        self.host_reads = reads;
        if active {
            self.host_seen = now;
            self.idle = false;
        } else if now.saturating_duration_since(self.host_seen) >= STATE_HOST_IDLE_AFTER {
            self.idle = true;
        }
        active
    }

    /// An idle outlet whose host read again (cheap: a few atomic loads).
    fn wants_catch_up(&self) -> bool {
        self.behind && self.idle && self.reads() != self.host_reads
    }

    /// Sends the newest state (`make` is only called when it is sent);
    /// `force` sends even to an idle host. Returns the states discarded.
    fn publish(&mut self, now: Instant, force: bool, make: impl FnOnce() -> EngineState) -> u64 {
        self.host_active(now);
        if self.idle && !force {
            self.behind = true;
            return 0;
        }
        self.behind = false;
        match self.tx.try_send(make()) {
            Ok(()) => {
                self.sent += 1;
                0
            }
            Err(TrySendError::Full(item)) => {
                let stolen = self.drain.try_recv().is_ok();
                self.taken += u64::from(stolen);
                let resent = self.tx.try_send(item).is_ok();
                self.sent += u64::from(resent);
                u64::from(stolen) + u64::from(!resent)
            }
            Err(TrySendError::Disconnected(_)) => {
                self.idle = true;
                1
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------

/// The floors of a frame step backward (see [`Worker::step_frame_backward`]).
#[derive(Debug, Clone, Copy)]
struct BackStep {
    /// Just below the picture on screen.
    floor: f64,
    /// What the decoder is told it may skip before.
    decoder_floor: f64,
}

/// Where on-screen subtitles come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubtitleSource {
    Off,
    External,
    /// Index into the subtitle track list.
    Track(usize),
}

/// The source after `current` in the cycle: the external file (if
/// loaded), each embedded track in order, then off.
fn next_subtitle_source(
    current: SubtitleSource,
    has_external: bool,
    tracks: usize,
) -> SubtitleSource {
    let mut order = Vec::with_capacity(tracks + 2);
    if has_external {
        order.push(SubtitleSource::External);
    }
    order.extend((0..tracks).map(SubtitleSource::Track));
    order.push(SubtitleSource::Off);
    match order.iter().position(|s| *s == current) {
        Some(i) => order[(i + 1) % order.len()],
        None => order[0],
    }
}

enum Flow {
    Continue,
    Stop,
}

/// What [`read_decision`] looks at.
#[derive(Debug, Clone, Copy)]
struct ReadInputs {
    has_video: bool,
    paused: bool,
    preview_pending: bool,
    /// Decoded pictures queued, and the most the queue may hold.
    queued: usize,
    max_queued: usize,
    /// Video packets read ahead and waiting for room in the queue, and
    /// their compressed bytes, and the most of each.
    pending: usize,
    pending_bytes: usize,
    max_pending: usize,
    max_pending_bytes: usize,
    /// Less audio buffered than the high-water mark (or no audio output).
    audio_low: bool,
    /// Buffering (start, seek or re-buffer) is waiting for pictures: the
    /// queue is below what ends it.
    waiting_for_video: bool,
}

/// Whether a picture at `pts` is a timestamp jump: far from both the
/// picture before it (`last`) and the clock (`now`). Backwards that is
/// always one; forwards a long still picture looks the same, so only past
/// the end of the media (`duration`, 0 when unknown: then a far longer
/// gap) does it count.
fn pts_jumped(pts: f64, last: f64, now: f64, duration: f64) -> bool {
    if last - pts > PTS_JUMP_SECS && now - pts > PTS_JUMP_SECS {
        return true;
    }
    let ahead = pts - now;
    if ahead <= PTS_JUMP_SECS || pts - last <= PTS_JUMP_SECS {
        return false;
    }
    if duration > 0.0 {
        pts > duration + PTS_JUMP_SECS
    } else {
        ahead > PTS_FORWARD_JUMP_LIVE_SECS
    }
}

/// Whether an audio packet at `pts_secs` lies so far before the seek floor
/// that decoding it is wasted work.
fn skip_pre_floor_audio(pts_secs: f64, floor: Option<f64>) -> bool {
    floor.is_some_and(|f| pts_secs + PRE_FLOOR_AUDIO_SKIP_SECS < f)
}

/// Whether to read another packet from the demuxer (before end of stream).
///
/// Video packets that arrive while the picture queue is full wait in
/// `pending_video`, so a starving audio output is fed regardless of the
/// queue: with a one-picture queue (4K P010 zero-copy) the head picture may
/// wait on a clock that only audio moves, and gating audio on queue room
/// livelocks playback.
fn read_decision(i: &ReadInputs) -> bool {
    if i.paused {
        // Only decode far enough to show the frame at a paused seek.
        return i.has_video && i.preview_pending && i.queued == 0 && i.pending == 0;
    }
    if !i.has_video {
        return i.audio_low;
    }
    if i.queued == 0 && i.pending == 0 {
        // The picture needs data.
        return true;
    }
    let pending_room = i.pending < i.max_pending && i.pending_bytes < i.max_pending_bytes;
    if i.waiting_for_video && pending_room {
        // Buffering for pictures: read on past a full audio buffer (an
        // interleaved stream may carry seconds of audio before the next
        // video packet, and a decoder with a deep output delay needs many
        // packets before its first picture), up to the packet cap.
        return true;
    }
    if i.audio_low && pending_room {
        // Audio needs data; never blocked by a full picture queue.
        return true;
    }
    i.queued < i.max_queued && i.pending == 0
}

struct Worker {
    demuxer: Box<dyn Demuxer>,
    duration: f64,
    audio_tracks: Vec<AudioTrackInfo>,
    subtitle_tracks: Vec<SubtitleTrackInfo>,
    video_dec: Option<Box<dyn VideoDecoder>>,
    /// `video_dec` is the VA-API decoder (a software one can replace it).
    using_hwdec: bool,
    /// Opens the software decoder for a hardware-to-software switch.
    sw_open: SoftwareOpener,
    prefer_dmabuf: bool,
    audio_dec: Option<AudioDecoder>,
    audio_out: Option<AudioOutput>,
    audio_output_enabled: bool,
    /// Device and channel layout for every audio output opened.
    audio_output_config: AudioOutputConfig,
    /// Linear volume and mute, applied to every audio output opened.
    volume: f64,
    muted: bool,
    /// Audio delay and DSP, applied to every audio output opened.
    audio_delay: f64,
    audio_dsp: AudioDspSettings,
    /// Live figures of an HTTP source.
    http_stats: Option<HttpStatsHandle>,
    /// How far a stream is loaded (see [`Demuxer::reserves`]).
    reserves: Vec<Arc<Reserve>>,
    /// The PGS picture on screen, shared with the handle.
    bitmap_shared: SharedBitmap,
    /// `id` of the picture in `bitmap_shared` (0: none).
    last_bitmap_id: u64,
    /// Start of the current fps window and the decoded count then.
    fps_window: Option<(Instant, u64)>,
    /// Index into `audio_tracks` of the track the demuxer delivers.
    audio_index: Option<usize>,
    clock: Arc<MasterClock>,
    sync: AvSync,
    cmd_rx: Receiver<EngineCommand>,
    stopped: Arc<AtomicBool>,
    /// The source's cancel token, told about the reads made here.
    cancel: CancelToken,
    frame_tx: Sender<EngineFrame>,
    /// Our end of the frame channel, to drop stale frames.
    frame_drain: Receiver<EngineFrame>,
    /// The host's state channel (see [`StateOutlet`]).
    state_out: StateOutlet,
    shared: SharedState,
    /// Working copy, published to `shared` / `state_out`.
    state: EngineState,
    /// Decoded frames in presentation order, waiting for their time.
    queue: VecDeque<EngineFrame>,
    /// Demuxed video packets waiting for room in `queue`, so a full picture
    /// queue never stops audio from being read.
    pending_video: PendingVideo,
    /// When the packet the video decoder last turned away (no free input
    /// buffer) is offered again; `None` once a decode went through.
    video_input_retry_at: Option<Instant>,
    /// Paused by the host.
    paused: bool,
    /// After a start or seek: the clock waits for the first data.
    buffering: bool,
    /// The demuxer has no more packets (or failed).
    demux_eos: bool,
    /// It had none ready when asked last: the next one wakes the worker.
    packet_awaited: bool,
    /// `demux_eos` and every pending packet decoded and flushed.
    eos: bool,
    ended: bool,
    /// After a seek: media before this time is decoded but not shown.
    seek_floor: Option<f64>,
    /// The first picture after a long jump (of so many seconds) is still to
    /// come: it is shown at once ([`Self::preview_seek`]), and only then the
    /// decoder hears of the floor.
    seek_preview: Option<f64>,
    /// The picture the host got last, which a seek leaves on the screen.
    on_screen_pts: Option<f64>,
    /// Seeks carried out ([`EngineState::seeks_shown`]).
    seeks: u64,
    /// Newest frame below the seek floor, shown if nothing reaches it.
    floor_holdback: Option<EngineFrame>,
    /// The seek is a frame step backward: once the floor is reached the
    /// held-back picture (the last one before it) is shown first.
    back_step: bool,
    /// End-of-stream flushes have yielded nothing since then while the
    /// decoder still reported pending output.
    eos_flush_stalled_since: Option<Instant>,
    /// The decoder's pending output was given up on (see [`EOS_FLUSH_GIVE_UP`]).
    eos_flush_given_up: bool,
    /// Paused seek: show the first frame at the new position anyway.
    preview_pending: bool,
    /// Nobody sees the film ([`EngineCommand::Rest`]): nothing is decoded.
    resting: bool,
    /// The decoder was let go for it: the film's place is sought afterwards.
    let_go: bool,
    /// Cues of the selected embedded track, fed from demuxed packets.
    streamed_subs: SubtitleEngine,
    /// Where the lines of the film's own tracks are, and its file to read some of them from (see
    /// `lines.rs`), those on their way, and how far ahead of the film they were read.
    index: Arc<FilmIndex>,
    film: Option<FilmFile>,
    coming: Option<lines::Coming>,
    scout: Option<lines::Scout>,
    /// Cues of the external file; kept across seeks and track switches.
    external_subs: Option<SubtitleEngine>,
    /// A `LoadExternalSubtitle` being read on its helper thread.
    external_load: Option<Receiver<std::result::Result<SubtitleEngine, String>>>,
    subtitle_source: SubtitleSource,
    subtitle_enabled: bool,
    subtitle_delay: f64,
    /// Lines shown for a while in place of those of the source.
    again: Option<Saying>,
    /// The demuxer still delivers their track.
    beside: bool,
    /// The playback window `[from, until)` over which the text cues
    /// [`refresh_subtitles`](Self::refresh_subtitles) found last still
    /// hold (`until`: the next cue start or end,
    /// [`SubtitleEngine::next_change_after`]). Inside it a refresh neither
    /// scans the timeline nor allocates. Cleared by
    /// [`invalidate_subtitle_text`](Self::invalidate_subtitle_text) on
    /// anything that changes the cues: a seek, a pushed cue, a track
    /// switch, an external file, the delay or the enabled flag.
    subtitle_text_window: Option<(f64, f64)>,
    /// Something changed: publish now.
    dirty: bool,
    next_publish: Instant,
    /// Shared with the handle: bumped on every publish, and when the
    /// static media description changes.
    state_rev: Arc<AtomicU64>,
    meta_rev: Arc<AtomicU64>,
    /// The static media description last published (`None`: never).
    published_meta: Option<MediaMeta>,
    /// Playing with subtitles on: when cues are checked next.
    next_subtitle_check: Instant,
    /// A picture was shown since cues were last checked.
    subtitle_tick: bool,
    /// Bytes of the newest decoded CPU picture (0: none yet), for the
    /// CPU queue depth.
    last_cpu_frame_bytes: usize,
    /// Late pictures dropped in a row.
    late_drop_streak: u32,
    /// The decoder holds a catch-up skip floor (not a seek's).
    catch_up_floor: bool,
    /// Hardware decode errors in a row before the first picture.
    initial_hwdec_failures: u32,
    /// Hardware decode errors in a row after the first picture, with no
    /// picture decoded in between.
    mid_stream_hwdec_failures: u32,
    /// A hardware decoder that takes packets and gives no picture.
    silent_hw: SilentHwWatch,
    /// The hardware decoder cannot take part of this stream, and no
    /// software decoder opened to replace it: not tried again.
    unsupported_hw_kept: bool,
    /// The decoder turned packets away until something outside it changes
    /// ([`VideoDecoder::held_retry`]).
    video_held: bool,
    /// Hardware CPU pictures that cannot keep up: switch to software.
    slow_hw: SlowHwWatch,
    /// The video decoder died before its first picture: stop the engine.
    fatal: bool,
    /// Size and format of the newest zero-copy picture, for the queue depth.
    last_zc_format: Option<(u32, u32, PixelFormat)>,
    /// A hardware decode ran out of surface memory: keep one frame queued.
    zc_allocation_tight: bool,
    /// Container-level video metadata, the fallback for what a decoded
    /// picture leaves at its default (SAR, rotation, HDR metadata, ...).
    video_track: Option<VideoTrackInfo>,
    /// Dolby Vision HEVC: the RPU of each packet, handed to the frame with
    /// the packet's time (whatever the decoder).
    dovi: Option<crate::bitstream::dovi_rpu::RpuTracker>,
    /// Stream rate from timestamps, while the container and VUI gave none.
    fps_estimator: crate::framerate::PtsEstimator,
    /// `buffering` was entered mid-stream (not by a start or seek).
    rebuffering: bool,
    /// Timestamp of the newest picture handed to the host since the last seek.
    last_delivered_pts: Option<f64>,
    /// Timestamps of the newest video / audio packets read.
    last_video_read_pts: Option<f64>,
    last_audio_read_pts: Option<f64>,
    /// Packet bytes read, and the media seconds they cover, for the
    /// stream's byte rate.
    stream_bytes: u64,
    stream_span_secs: f64,
    /// [`EngineConfig::start_lead_secs`].
    start_lead_secs: f64,
    /// When playback could have started but waited for the HTTP lead.
    lead_wait_since: Option<Instant>,
    /// What the line brings, for how much of a lead is waited for.
    lead_line: LeadLine,
    /// Times in a row the network stopped playback, and when it did last.
    stalls: usize,
    last_stall: Option<Instant>,
    /// Opens the source again (remote sources only).
    reopen: Option<Reopen>,
    /// The film is a file here.
    growing: Option<Growing>,
    /// An attempt at it on its own thread, and since when.
    reopening: Option<(Receiver<Reopened>, Instant)>,
    /// A reconnect after a network error is under way.
    reconnect: Option<Reconnect>,
    /// The lost connection reconnects are being made for, until playback
    /// gets past it.
    outage: Option<Outage>,
    /// The stream stopped on the fatal `error`, short of its end.
    cut_short: bool,
    /// `cut_short`, and everything read before it was played: the clock
    /// waits there.
    halted: bool,
    /// A read (or seek) was given up for a command: the demuxer goes back
    /// to this time before the next read.
    resume_seek: Option<f64>,
    /// An audio track whose choice was given up for a command that waited: chosen again after it.
    resume_track: Option<usize>,
    /// Audio decode errors in a row.
    audio_decode_errors: u32,
    /// Media time of the first packet of the sound since which none gave anything to hear.
    mute_since: Option<f64>,
    /// Sound before this belongs before a seek's target: it is not heard.
    sound_floor: Option<f64>,
    /// Times that start anew in the middle of the source go on instead.
    rebase: Rebase,
    /// When a picture was handed over last.
    shown_at: Option<Instant>,
    /// Since when nothing is left but what the sound device still has.
    drained_since: Option<Instant>,
    /// A jump past the end of everything is on its way to the last picture:
    /// once that is shown the film is over there, at this place.
    to_the_end: Option<f64>,
    /// Active A-B loop range `(start_secs, end_secs)`, clamped to `duration` when known.
    ab_loop: Option<(f64, f64)>,
    /// Active deinterlacing mode (CPU filter for CPU pictures, field-rate
    /// GPU bob for zero-copy ones).
    deinterlace: DeinterlaceMode,
    /// The video track's interlacing ([`interlace_hint`]), by track id:
    /// read once per track.
    interlace: Option<(u32, Option<FieldOrder>)>,
    /// Which pictures of such a track are interlaced ([`DeinterlaceMode::Auto`]).
    comb: CombMeter,
    /// Start of the current audio-clock stall check: when, and the clock.
    clock_watch: Option<ClockWatch>,
    /// Audio outputs dropped for a stalled clock since the track was chosen
    /// (see [`Worker::check_audio_clock_stall`]); a seek reopens one while
    /// this is below [`MAX_AUDIO_STALL_REOPENS`].
    audio_stall_drops: u32,
    /// There was no sound output to open: when the last try was, and how many
    /// there were.
    output_wanted: Option<(Instant, u32)>,
    /// Tests: open device-less outputs instead of the real device.
    #[cfg(all(test, not(target_os = "android")))]
    test_deviceless_audio: bool,
    /// Tests: the next so many are not there.
    #[cfg(all(test, not(target_os = "android")))]
    test_missing_outputs: u32,
    /// `StepFrame`: the next picture shown moves the clock to its time.
    step_pending: bool,
    /// Copy of the newest CPU picture handed to the host (`None` once a
    /// zero-copy one followed), for [`EngineCommand::CaptureCpuFrame`].
    /// Its plane buffers are reused from frame to frame. Only kept up to
    /// date while `capture_armed` or the clock is frozen: a 4K picture is
    /// ~25 MB, too much to copy on every frame for a screenshot that
    /// rarely comes.
    last_cpu_frame: Option<VideoFrame>,
    /// The picture on screen is a CPU frame that was not copied.
    last_cpu_missed: bool,
    /// The frozen state last asserted on the clock by
    /// [`Worker::process_commands`], so an idle loop iteration skips the
    /// clock lock.
    last_clock_frozen: Option<bool>,
    /// A capture was asked for: copy every CPU picture from now on.
    capture_armed: bool,
    /// Captures waiting for the next picture shown.
    pending_captures: Vec<FrameReply>,
    /// When each of `pending_captures` was asked for, oldest first; a
    /// capture whose host stopped waiting ([`CAPTURE_TIMEOUT`]) is dropped.
    capture_stamps: VecDeque<Instant>,
    /// A step moved the clock off the audio: re-sync when playing again.
    stepped: bool,
    /// Playback-quality telemetry (see [`crate::diag`]).
    diag: EngineDiag,
    /// Where [`Worker::publish`] puts the diagnostics for the handle.
    diag_shared: Arc<Mutex<PlaybackDiagnostics>>,
    /// Opt-in frame trace (`VEYLO_PLAYER_TRACE`).
    trace: Option<TraceSink>,
}

/// The worker's diagnostics bookkeeping: the working snapshot (rings and
/// counters) plus the timers behind its derived figures.
struct EngineDiag {
    snap: PlaybackDiagnostics,
    /// The engine opened.
    started: Instant,
    /// The previous picture handed to the host (`None` after a seek,
    /// pause or re-buffer, so the gap is not counted as an interval).
    last_deliver: Option<Instant>,
    /// Lateness of the picture being delivered, for its trace event.
    deliver_late_ms: f32,
    /// A seek after start-up waits for its first picture since then.
    seek_at: Option<Instant>,
    /// A mid-stream re-buffer under way since then.
    rebuffer_since: Option<Instant>,
    /// Video packet durations, for the per-picture budget.
    frame_ms: Median16,
    /// Audio output counters at the last fold (`None`: no output yet).
    audio_base: Option<AudioCounters>,
    /// Clock snaps at the last fold.
    snaps_base: u64,
    next_audio_sample: Instant,
    next_log: Instant,
}

impl EngineDiag {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            snap: PlaybackDiagnostics::default(),
            started: now,
            last_deliver: None,
            deliver_late_ms: 0.0,
            seek_at: None,
            rebuffer_since: None,
            frame_ms: Median16::default(),
            audio_base: None,
            snaps_base: 0,
            next_audio_sample: now,
            next_log: now + DIAG_LOG_INTERVAL,
        }
    }
}

/// The static media description in [`EngineState`]; a change bumps
/// [`PlayerHandle::meta_rev`].
struct MediaMeta {
    audio_tracks: Vec<AudioTrackInfo>,
    subtitle_tracks: Vec<SubtitleTrackInfo>,
    chapters: Vec<ChapterInfo>,
    width: u32,
    height: u32,
    codec: String,
    hwdec: String,
    duration_secs: f64,
}

impl MediaMeta {
    fn of(st: &EngineState) -> Self {
        Self {
            audio_tracks: st.audio_tracks.clone(),
            subtitle_tracks: st.subtitle_tracks.clone(),
            chapters: st.chapters.clone(),
            width: st.width,
            height: st.height,
            codec: st.codec.clone(),
            hwdec: st.hwdec.clone(),
            duration_secs: st.duration_secs,
        }
    }

    /// Whether `st` carries this description (compared without copying).
    fn matches(&self, st: &EngineState) -> bool {
        self.width == st.width
            && self.height == st.height
            && self.duration_secs.to_bits() == st.duration_secs.to_bits()
            && self.codec == st.codec
            && self.hwdec == st.hwdec
            && self.audio_tracks == st.audio_tracks
            && self.subtitle_tracks == st.subtitle_tracks
            && self.chapters == st.chapters
    }
}

/// Windows: asks for 1 ms timer resolution while the worker runs, so its
/// short sleeps until a picture is due are not rounded up to the 15.6 ms
/// default tick.
#[cfg(windows)]
struct TimerResolution {
    granted: bool,
}

#[cfg(windows)]
#[link(name = "winmm")]
unsafe extern "system" {
    fn timeBeginPeriod(milliseconds: u32) -> u32;
    fn timeEndPeriod(milliseconds: u32) -> u32;
}

#[cfg(windows)]
impl TimerResolution {
    const PERIOD_MS: u32 = 1;

    fn begin() -> Self {
        // SAFETY: only takes a period (TIMERR_NOERROR = 0 on success).
        let granted = unsafe { timeBeginPeriod(Self::PERIOD_MS) } == 0;
        Self { granted }
    }
}

#[cfg(windows)]
impl Drop for TimerResolution {
    fn drop(&mut self) {
        if self.granted {
            // SAFETY: matches the successful `timeBeginPeriod` call above.
            unsafe { timeEndPeriod(Self::PERIOD_MS) };
        }
    }
}

/// Whole milliseconds of `d`, saturating.
fn ms_u32(d: Duration) -> u32 {
    u32::try_from(d.as_millis()).unwrap_or(u32::MAX)
}

/// `cur - base` for a counter that restarts at 0 with a new audio output.
fn counter_delta(cur: u64, base: u64) -> u64 {
    if cur >= base {
        cur - base
    } else {
        cur
    }
}

/// Re-opens the source for a reconnect.
type Reopened = Result<(Box<dyn Demuxer>, Option<HttpStatsHandle>)>;
/// Opens the source again, for a place in it and, of a stream, in the quality
/// (bits a second) that played.
type Reopen = Arc<dyn Fn(f64, Option<u64>) -> Reopened + Send + Sync>;

/// A reconnect in progress.
#[derive(Debug, Clone, Copy)]
struct Reconnect {
    /// Attempts made so far.
    attempts: usize,
    /// When the next attempt runs.
    next_at: Instant,
    /// Since when no server answered.
    offline_since: Option<Instant>,
}

/// A lost connection playback has not got past yet. The source may open and
/// seek fine and still fail at the same place, so its attempts add up.
#[derive(Debug, Clone, Copy)]
struct Outage {
    /// Reconnect attempts made for it.
    attempts: usize,
    /// Newest media time read when it was lost.
    read_to: f64,
}

/// A film on a disk, which another program may still be writing: a download
/// that is watched meanwhile.
struct Growing {
    path: PathBuf,
    /// As long as it was when it was opened.
    len: u64,
    reopen: Reopen,
}
/// By less than this it is not worth to be opened again: whoever writes it is
/// no faster than who watches it.
const GROWN_BY: u64 = 4 << 20;

fn file_len(path: &std::path::Path) -> u64 {
    std::fs::metadata(path).map_or(0, |m| m.len())
}

/// Whether a demuxer error may be a dropped connection worth reconnecting.
fn is_network_error(err: &PlayerError) -> bool {
    matches!(err, PlayerError::Network(_) | PlayerError::Io(_))
}

/// Whether a server answered, if only with an error: the network is there.
fn server_answered(err: &PlayerError) -> bool {
    match err {
        PlayerError::Network(m) => m.contains("HTTP "),
        // What the reader met, as the container's reader hands it on.
        PlayerError::Io(e) => {
            let met = e.get_ref().and_then(|e| e.downcast_ref::<PlayerError>());
            met.is_none_or(server_answered)
        }
        _ => true,
    }
}

/// `frame` with every property the decoder left at its default filled
/// in from the container's video track.
fn apply_track_fallback(frame: &mut EngineFrame, track: &VideoTrackInfo) {
    use crate::{ColorRange, HdrMetadata};
    fn merge(
        sar: &mut (u32, u32),
        rotation: &mut u16,
        hdr: &mut HdrMetadata,
        transfer: &mut TransferFunction,
        color_space: &mut ColorSpace,
        range: &mut ColorRange,
        track: &VideoTrackInfo,
    ) {
        let track_sar_valid = track.sar.0 > 0 && track.sar.1 > 0;
        let frame_sar_default = *sar == (1, 1) || sar.0 == 0 || sar.1 == 0;
        if frame_sar_default && track_sar_valid {
            *sar = track.sar;
        }
        if *rotation == 0 {
            *rotation = track.rotation_deg;
        }
        *hdr = hdr.merge_fallback(&track.hdr_metadata);
        if *transfer == TransferFunction::Sdr {
            if let Some(t) = track.transfer.filter(|t| *t != TransferFunction::Sdr) {
                *transfer = t;
            }
        }
        if *color_space == ColorSpace::Bt709 {
            if let Some(cs) = track.color_space.filter(|cs| *cs != ColorSpace::Bt709) {
                *color_space = cs;
            }
        }
        if *range == ColorRange::Limited && track.color_range == Some(ColorRange::Full) {
            *range = ColorRange::Full;
        }
    }
    match frame {
        EngineFrame::Cpu(f) => merge(
            &mut f.sar,
            &mut f.rotation_deg,
            &mut f.hdr_metadata,
            &mut f.transfer,
            &mut f.color_space,
            &mut f.color_range,
            track,
        ),
        EngineFrame::ZeroCopy(f) => merge(
            &mut f.sar,
            &mut f.rotation_deg,
            &mut f.hdr_metadata,
            &mut f.transfer,
            &mut f.color_space,
            &mut f.color_range,
            track,
        ),
    }
}

/// See [`EngineState::display_aspect`].
fn shown_aspect(width: u32, height: u32, sar: (u32, u32), rotation_deg: u16) -> f32 {
    crate::render::display_aspect(width, height, sar, rotation_deg).map_or(0.0, |a| a as f32)
}

/// Whether the source opened again after a break is the film that broke off: one that runs less
/// than half as long is what a service plays in its place ("too many requests", "not ready").
fn same_film(was_secs: f64, secs: f64) -> bool {
    !(was_secs > 0.0 && secs > 0.0) || secs >= was_secs / 2.0
}

/// What [`Worker::check_audio_clock_stall`] measures from.
#[derive(Debug, Clone, Copy)]
struct ClockWatch {
    since: Instant,
    /// The clock then, and how often the sound had set it by then.
    start: f64,
    anchored: u64,
    /// Measured anew once already since the device set the clock.
    again: bool,
}
/// The longest way a sound has from the device to the ear, as far as is believed.
const LONGEST_WAY_SECS: f64 = 5.0;
/// The clock is at the very start of the film, and has no more than a callback's length.
const AT_THE_START_SECS: f64 = 0.2;

/// Maps the times of a source whose clock starts anew on the way (files put one behind the other, a
/// recording of a channel that was reset) onto one that goes on. Each stream by itself: they turn
/// over a little apart in the file.
#[derive(Debug, Default)]
struct Rebase {
    offset: [f64; 2],
    /// The newest time of each, as mapped.
    newest: [Option<f64>; 2],
}

impl Rebase {
    fn map(&mut self, packet: &mut Packet) {
        let i = match packet.kind {
            TrackKind::Video => 0,
            TrackKind::Audio => 1,
            // Lines go with the picture they are read beside.
            TrackKind::Subtitle => {
                packet.pts_secs += self.offset[0];
                packet.dts_secs += self.offset[0];
                return;
            }
        };
        let at = packet.pts_secs + self.offset[i];
        if !at.is_finite() {
            return;
        }
        let newest = self.newest[i].unwrap_or(at);
        if at < newest - PTS_JUMP_SECS {
            log::info!("the source's times start anew at {newest:.3} s; they go on from there");
            self.offset[i] += newest - at + packet.duration_secs.clamp(0.0, 0.1);
        }
        packet.pts_secs += self.offset[i];
        packet.dts_secs += self.offset[i];
        self.newest[i] = Some(newest.max(packet.pts_secs));
    }
}

impl Worker {
    /// Initial state, subtitle selection and start position (before the
    /// thread starts, so `PlayerHandle::state` is complete right away).
    fn prepare(&mut self, info: &MediaInfo, config: &EngineConfig) {
        let st = &mut self.state;
        st.loaded = true;
        st.duration_secs = self.duration;
        st.audio_tracks = self.audio_tracks.clone();
        st.subtitle_tracks = self.subtitle_tracks.clone();
        st.chapters = info.chapters.clone();
        if let Some(video) = &info.video {
            st.codec = codec_label(&video.codec);
            st.width = video.width;
            st.height = video.height;
            st.display_aspect =
                shown_aspect(video.width, video.height, video.sar, video.rotation_deg);
            st.video_fps = nominal_fps(self.video_track.as_ref().map_or(video.fps, |t| t.fps));
            // Before the first picture: the host builds its shaders for them.
            let color = crate::bitstream::PictureColor::of_track(video);
            st.transfer = color.transfer;
            st.color_space = color.color_space;
        }
        if let Some(dec) = &self.video_dec {
            st.hwdec = dec.name().to_string();
        }
        self.apply_audio_effects();

        if let Some(path) = &config.external_sub {
            self.load_external(&path.clone().into());
        }
        let first = config.first_subtitles && !self.subtitle_tracks.is_empty();
        if self.subtitle_source == SubtitleSource::Off && first {
            self.set_subtitle_source(SubtitleSource::Track(0), false);
        }

        // A live stream begins near its edge, whatever was seen of it before.
        let begins = self.demuxer.begins_at();
        self.clock.set_time(begins);
        let start = match self.demuxer.is_live() || begins > 0.0 {
            true => begins,
            false => config.start_secs,
        };
        let beyond = self.duration > 0.0 && start >= self.duration - NOTHING_LEFT_SECS;
        if beyond {
            // This file is shorter than the one that place is from.
            let length = self.duration;
            self.record_warning(format!(
                "seek to {start:.3} s failed: the file has {length:.0} s"
            ));
        }
        if beyond || !(start.is_finite() && start > 0.0) || start == begins {
            // Read on from here, however little the first seconds take: what
            // comes with the opening may hold them all, and the start waits
            // for what follows.
            if let Some(http) = &self.http_stats {
                http.reads_on();
            }
        } else if !self.seek_to(start) {
            // A source that cannot seek (a live or broken index) still
            // plays: from the start, with the failure only a `warning`.
            log::info!("resume position unreachable; playing from the start");
        }
        self.buffering = true;
        if config.at_rest {
            self.resting = true;
            self.set_paused(true);
        }
        self.apply_clock();
        self.refresh_state();
        self.publish(Instant::now());
    }

    fn run(mut self) {
        // Held only while the clock runs: a paused player leaves the
        // system timer alone.
        #[cfg(windows)]
        let mut timer_resolution: Option<TimerResolution> = None;
        loop {
            if self.stopped.load(Ordering::Acquire) || self.fatal {
                break;
            }
            #[cfg(windows)]
            {
                let want = !self.paused && !self.ended;
                if want != timer_resolution.is_some() {
                    timer_resolution = want.then(TimerResolution::begin);
                }
            }
            if let Flow::Stop = self.poll_commands() {
                break;
            }
            self.poll_external_load();
            self.poll_lines();
            if let Some(index) = self.resume_track.take() {
                self.select_audio_index(index);
            }
            self.update_buffering();
            self.hold_clock();
            self.check_audio_clock_stall();
            self.look_for_an_output();
            let wait = self.present_due();
            self.check_ab_loop();
            self.check_ended();
            self.maybe_publish();

            if !self.queue.is_empty() && !self.clock_frozen() && wait <= self.decode_guard() {
                // The head frame is due in a moment: wait for exactly that
                // long rather than start a decode that would make it late.
                match self.cmd_rx.recv_timeout(wait) {
                    Ok(cmd) => {
                        if let Flow::Stop = self.process_commands(Some(cmd)) {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                continue;
            }
            // When audio is running low (e.g. just after the 60 ms preroll),
            // feed the demuxer ahead of a multi-millisecond video decode so
            // audio never starves and triggers a mid-startup rebuffer.
            let audio_low = self.audio_out.as_ref().is_some_and(|out| {
                self.audio_dec.is_some()
                    && !self.demux_eos
                    && out.unheard_secs() < REBUFFER_AUDIO_WATERMARK_SECS
            });
            if audio_low && self.wants_packet() && self.read_packet() {
                continue;
            }
            // While catching up to a seek floor nothing is shown, so decode
            // back to back (commands are still polled above every packet, so
            // a newer seek or a stop cuts the fast-forward short).
            if self.decode_pending_video() {
                continue;
            }
            if self.try_reconnect() {
                continue;
            }
            if self.wants_packet() && self.read_packet() {
                continue;
            }

            match self.sleep_for(self.idle_timeout(wait)) {
                Ok(cmd) => {
                    if let Flow::Stop = self.process_commands(Some(cmd)) {
                        break;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.finish();
    }

    /// Sleeps for `time`, until a command comes, or (while one is waited for)
    /// a packet: that ends it like the time does.
    fn sleep_for(&self, time: Duration) -> std::result::Result<EngineCommand, RecvTimeoutError> {
        let arrivals = self.packet_awaited.then(|| self.demuxer.arrivals());
        let Some(arrivals) = arrivals.flatten() else {
            return self.cmd_rx.recv_timeout(time);
        };
        match channel::first(&[&self.cmd_rx, &arrivals], Some(Instant::now() + time)) {
            Some(0) => self.cmd_rx.recv_timeout(Duration::ZERO),
            _ => {
                let _ = arrivals.try_recv();
                Err(RecvTimeoutError::Timeout)
            }
        }
    }

    /// How long a head picture due in `wait` is waited for instead of
    /// starting a decode: the predicted decode time (recent p95 plus
    /// [`PRESENT_SPIN`], bounded), so a slow decode never makes a soon-due
    /// picture late; with a software decoder and one picture queued,
    /// [`PRESENT_SPIN`], so the queue never starves. See
    /// [`decode_guard_for`].
    fn decode_guard(&self) -> Duration {
        // Decode figures are refreshed with every diagnostics snapshot.
        decode_guard_for(
            self.queue.len(),
            self.clock_frozen(),
            self.using_hwdec,
            self.diag.snap.content_frame_ms,
            &self.diag.snap.decode_ms,
        )
    }

    /// How long the worker may sleep with nothing to do: until its earliest
    /// deadline (the head picture due in `head_wait`, the audio refill, the
    /// next state publish and diagnostics sample, a reconnect), at most
    /// [`IDLE_SLICE`] while playing and [`PAUSED_IDLE_SLICE`] while paused
    /// or ended. Commands wake it at once either way.
    fn idle_timeout(&self, head_wait: Duration) -> Duration {
        let now = Instant::now();
        let until = |at: Instant| at.saturating_duration_since(now);
        let mut timeout = if self.paused || self.ended {
            // The clock stands still: nothing comes due on its own.
            PAUSED_IDLE_SLICE
        } else {
            let mut t = IDLE_SLICE.min(head_wait);
            if let Some(refill) = self.audio_refill_wait() {
                t = t.min(refill);
            }
            t.min(until(self.next_publish))
                .min(until(self.diag.next_audio_sample))
        };
        if let Some(reconnect) = self.reconnect.as_ref().filter(|_| self.reopening.is_none()) {
            timeout = timeout.min(until(reconnect.next_at));
        }
        if self.external_load.is_some() || self.coming.is_some() || self.reopening.is_some() {
            // A subtitle file is being read, or the source opened: look for it soon.
            timeout = timeout.min(EXTERNAL_LOAD_POLL);
        }
        if let Some(retry) = self.video_input_retry_at.filter(|&at| at > now) {
            // A packet the decoder turned away is offered again then (a
            // passed deadline is ignored: nothing to wake for).
            timeout = timeout.min(until(retry));
        }
        timeout
    }

    /// A packet the decoder turned away waits for its retry time.
    fn video_input_waiting(&self) -> bool {
        self.video_input_retry_at
            .is_some_and(|at| Instant::now() < at)
    }

    /// With the device buffer above its refill point: how long until it
    /// drains there at the current speed (at least
    /// [`MIN_AUDIO_REFILL_WAIT`]). `None` without audio or when it is low.
    fn audio_refill_wait(&self) -> Option<Duration> {
        let (Some(out), Some(_)) = (&self.audio_out, &self.audio_dec) else {
            return None;
        };
        let buffered = out.buffered_secs();
        let low_mark = AUDIO_HIGH_WATER_SECS - AUDIO_REFILL_SLACK_SECS;
        if !buffered.is_finite() || buffered <= low_mark {
            return None;
        }
        let speed = self.clock.speed().max(crate::sync::MIN_SPEED);
        let secs = (buffered - low_mark) / speed;
        let wait = Duration::try_from_secs_f64(secs.max(0.0)).unwrap_or(IDLE_SLICE);
        Some(wait.max(MIN_AUDIO_REFILL_WAIT))
    }

    /// Release the pipeline and publish the final, unloaded state.
    fn finish(&mut self) {
        self.queue.clear();
        self.pending_video.clear();
        self.floor_holdback = None;
        self.last_cpu_frame = None;
        // Dropping the output joins its device thread.
        self.audio_out = None;
        self.clock.set_paused(true);
        self.refresh_state();
        self.state.loaded = false;
        // The final state reaches the channel even when the host looked idle.
        self.publish_with(Instant::now(), true);
        // The global plane pool is not cleared here: a session opened right
        // after this one (rapid title switches) may already be using it.
        // Hosts trim it once no session is active (see `crate::pool::clear`).
    }

    fn poll_commands(&mut self) -> Flow {
        self.process_commands(None)
    }

    /// Runs `first` and every command already queued behind it. Seeks in
    /// the batch are folded into one (relative ones count from the previous
    /// seek's target), so a burst of arrow presses or a dragged slider costs
    /// one demuxer seek and one decoder reset instead of one per command.
    /// A queued `Stop` ends the batch at once.
    fn process_commands(&mut self, first: Option<EngineCommand>) -> Flow {
        let mut batch: Vec<EngineCommand> = first.into_iter().collect();
        loop {
            match self.cmd_rx.try_recv() {
                Ok(cmd) => batch.push(cmd),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Flow::Stop,
            }
        }
        if batch.is_empty() {
            // No command, so no eager freeze from `PlayerHandle::send` to
            // undo: touch the clock only when the worker's own frozen
            // state changed since it was last asserted.
            let frozen = self.clock_frozen();
            if self.last_clock_frozen != Some(frozen) {
                self.clock.set_paused(frozen);
                self.last_clock_frozen = Some(frozen);
            }
            return Flow::Continue;
        }
        if batch.iter().any(|c| matches!(c, EngineCommand::Stop)) {
            return Flow::Stop;
        }
        let mut pending_seek: Option<f64> = None;
        for cmd in batch {
            match cmd {
                EngineCommand::SeekAbsolute(target) => {
                    if target.is_finite() {
                        pending_seek = Some(self.clamp_seek(target));
                    }
                }
                EngineCommand::SeekRelative(delta) => {
                    if delta.is_finite() {
                        let base = pending_seek.unwrap_or_else(|| self.place());
                        pending_seek = Some(self.clamp_seek(base + delta));
                    }
                }
                EngineCommand::Again(again) => {
                    self.say_again(&again);
                    let from = again.from.filter(|t| t.is_finite());
                    pending_seek = from.map(|t| self.clamp_seek(t)).or(pending_seek);
                }
                cmd => {
                    // Track switches re-seek to the current position, so the
                    // folded seek must land first. Everything else commutes
                    // with a seek (a pause before it even gets the paused
                    // seek's preview picture).
                    let seeks_itself = matches!(
                        cmd,
                        EngineCommand::SelectAudio(_)
                            | EngineCommand::NextAudioTrack
                            | EngineCommand::SelectSubtitle(_)
                            | EngineCommand::SelectForcedPictures(_)
                            | EngineCommand::NextSubtitleTrack
                            | EngineCommand::StepFrame
                            | EngineCommand::StepFrameBackward
                    );
                    if seeks_itself {
                        if let Some(target) = pending_seek.take() {
                            self.seek_to(target);
                        }
                    }
                    if let Flow::Stop = self.handle_command(cmd) {
                        return Flow::Stop;
                    }
                }
            }
        }
        if let Some(target) = pending_seek {
            self.seek_to(target);
            self.dirty = true;
        }
        // [`PlayerHandle::send`] may have frozen the clock ahead of a pause-like command that
        // turned out a no-op (a `StepFrame` without video or after the end, a stale
        // `TogglePause`): the worker's own state decides. The audio device already matches it
        // (only `apply_clock` moves it), so only the clock is re-asserted.
        let frozen = self.clock_frozen();
        self.clock.set_paused(frozen);
        self.last_clock_frozen = Some(frozen);
        Flow::Continue
    }

    fn handle_command(&mut self, cmd: EngineCommand) -> Flow {
        match cmd {
            EngineCommand::Play if self.resting => {}
            EngineCommand::Play => self.set_paused(false),
            EngineCommand::Pause => self.set_paused(true),
            EngineCommand::TogglePause => self.set_paused(self.resting || !self.paused),
            EngineCommand::Rest(on) => self.set_resting(on),
            EngineCommand::SeekAbsolute(target) => {
                if target.is_finite() {
                    self.seek_to(target);
                }
            }
            EngineCommand::SeekRelative(delta) => {
                if delta.is_finite() {
                    self.seek_to(self.place() + delta);
                }
            }
            EngineCommand::SetSpeed(speed) => {
                if speed.is_finite() && speed > 0.0 {
                    self.clock.set_speed(speed);
                    let speed = self.clock.speed();
                    if self.video_dec.as_mut().is_some_and(|d| d.set_speed(speed)) {
                        self.seek_to(self.place());
                    }
                }
            }
            EngineCommand::SetVolume(volume) => {
                if let Some(volume) = clamp_volume(volume) {
                    self.volume = volume;
                    self.apply_volume();
                }
            }
            EngineCommand::SetMuted(muted) => {
                self.muted = muted;
                self.apply_volume();
            }
            EngineCommand::ToggleMute => {
                self.muted = !self.muted;
                self.apply_volume();
            }
            EngineCommand::FadeIn(secs) => {
                if let Some(out) = &self.audio_out {
                    out.fade_in(secs);
                }
            }
            EngineCommand::SelectAudio(id) => {
                match self.audio_tracks.iter().position(|t| t.track_id == id) {
                    Some(index) => self.select_audio_index(index),
                    None => log::warn!("no audio track with id {id}"),
                }
            }
            EngineCommand::NextAudioTrack => {
                let count = self.audio_tracks.len();
                if count > 1 {
                    let next = self.audio_index.map_or(0, |i| (i + 1) % count);
                    self.select_audio_index(next);
                }
            }
            EngineCommand::SelectSubtitle(None) => {
                // (A file still being read was asked for before this.)
                self.external_load = None;
                self.set_forced_only(false);
                self.set_subtitle_source(SubtitleSource::Off, true);
            }
            EngineCommand::SelectForcedPictures(id) => {
                let track = self.subtitle_tracks.iter().position(|t| t.track_id == id);
                if let Some(index) = track {
                    self.external_load = None;
                    self.set_forced_only(true);
                    self.set_subtitle_source(SubtitleSource::Track(index), true);
                }
            }
            EngineCommand::SelectSubtitle(Some(id)) => {
                self.external_load = None;
                self.set_forced_only(false);
                match self.subtitle_tracks.iter().position(|t| t.track_id == id) {
                    Some(index) => self.set_subtitle_source(SubtitleSource::Track(index), true),
                    None => log::warn!("no subtitle track with id {id}"),
                }
            }
            EngineCommand::NextSubtitleTrack => {
                self.external_load = None;
                let now = match self.streamed_subs.forced_only() {
                    true => SubtitleSource::Off,
                    false => self.subtitle_source,
                };
                self.set_forced_only(false);
                let next = next_subtitle_source(
                    now,
                    self.external_subs.is_some(),
                    self.subtitle_tracks.len(),
                );
                self.set_subtitle_source(next, true);
            }
            EngineCommand::SetSubtitleEnabled(enabled) => self.set_subtitle_enabled(enabled),
            EngineCommand::ToggleSubtitles => self.set_subtitle_enabled(!self.subtitle_enabled),
            EngineCommand::SetSubtitleDelay(delay) => {
                if delay.is_finite() {
                    self.subtitle_delay = delay;
                    self.invalidate_subtitle_text();
                    self.streamed_subs.set_delay(delay);
                    if let Some(external) = &mut self.external_subs {
                        external.set_delay(delay);
                    }
                    self.lines_moved();
                }
            }
            EngineCommand::LoadExternalSubtitle(file) => self.load_external_async(file),
            EngineCommand::Again(again) => {
                self.say_again(&again);
                if let Some(from) = again.from.filter(|t| t.is_finite()) {
                    self.seek_to(from);
                }
            }
            EngineCommand::SetAudioDelay(delay) => {
                if let Some(delay) = clamp_audio_delay(delay) {
                    let nothing_heard = self
                        .audio_out
                        .as_ref()
                        .is_none_or(|out| out.buffered_secs() == 0.0);
                    if nothing_heard && (delay < 0.0 || self.sound_floor.is_some()) {
                        // The film is about to begin: its first sound is that
                        // of its first picture.
                        let from = self.pictures_begin().unwrap_or_else(|| self.position());
                        self.sound_floor = Some((from - delay).max(0.0));
                    }
                    self.audio_delay = delay;
                    self.apply_audio_effects();
                }
            }
            EngineCommand::SetAudioDsp(settings) => {
                self.audio_dsp = settings.sanitized();
                self.apply_audio_effects();
            }
            EngineCommand::StepFrame => self.step_frame(),
            EngineCommand::StepFrameBackward => self.step_frame_backward(),
            EngineCommand::CaptureCpuFrame(reply) => {
                // Nothing changes: no state publish needed. A host that
                // gave up waiting dropped the receiver; that is fine.
                if self.last_cpu_missed {
                    // Copy pictures until this one is answered.
                    self.capture_armed = true;
                    self.expire_captures();
                    self.capture_stamps.push_back(Instant::now());
                    self.pending_captures.push(reply);
                    self.settle_paused_captures();
                    self.reshow_for_paused_capture();
                } else {
                    let _ = reply.0.try_send(self.last_cpu_frame.clone());
                }
                return Flow::Continue;
            }
            EngineCommand::SetAbLoop(range) => match range {
                None => self.ab_loop = None,
                Some((start, end)) => {
                    if let Some(normalized) = normalize_ab_loop(start, end, self.duration) {
                        self.ab_loop = Some(normalized);
                    }
                }
            },
            EngineCommand::SetDeinterlace(mode) => self.deinterlace = mode,
            EngineCommand::Stop => return Flow::Stop,
        }
        self.dirty = true;
        Flow::Continue
    }

    // -- clock --------------------------------------------------------------

    fn clock_frozen(&self) -> bool {
        self.paused || self.buffering || self.ended || self.halted
    }

    /// Freeze or run the clock and the audio device to match the state.
    ///
    /// Freezing stops the device first, so no callback consumes audio
    /// against a frozen clock; running starts the clock first, so the
    /// device's first callback lands on a running timeline.
    fn apply_clock(&mut self) {
        let frozen = self.clock_frozen();
        if let Some(dec) = self.video_dec.as_mut() {
            dec.set_playing(!frozen);
        }
        if frozen {
            if let Some(out) = &self.audio_out {
                out.set_paused(true);
            }
            self.clock.set_paused(true);
        } else {
            self.clock.set_paused(false);
            if let Some(out) = &self.audio_out {
                out.set_paused(false);
            }
        }
    }

    /// Hands the volume and mute state to the audio device, if any.
    fn apply_volume(&self) {
        if let Some(out) = &self.audio_out {
            out.set_volume(self.volume);
            out.set_muted(self.muted);
        }
    }

    /// Hands the audio delay and DSP settings to the audio device, if any.
    fn apply_audio_effects(&self) {
        if let Some(out) = &self.audio_out {
            out.set_delay(self.audio_delay);
            out.set_dsp(self.audio_dsp);
        }
    }

    fn set_paused(&mut self, paused: bool) {
        // Steps moved the clock without the audio: restart both from the
        // stepped-to position (read while the clock is still frozen).
        let resync = (!paused && self.stepped).then(|| self.position());
        if paused != self.paused {
            self.diag.last_deliver = None;
        }
        if paused {
            // A step must show the very next picture: no catch-up skipping.
            self.late_drop_streak = 0;
            self.clear_catch_up_floor();
            // Nothing on screen yet: the first picture still comes.
            let more_to_show = !(self.eos && self.queue.is_empty()) && !self.ended;
            if self.video_dec.is_some() && self.last_delivered_pts.is_none() && more_to_show {
                self.preview_pending = true;
            }
        }
        self.paused = paused;
        if !paused {
            self.preview_pending = false;
            self.step_pending = false;
            // Time paused at the end is no stalled end-of-stream flush.
            self.eos_flush_stalled_since = None;
        }
        self.settle_paused_captures();
        self.apply_clock();
        if let Some(position) = resync {
            self.seek_to(position);
        }
    }

    /// See [`EngineCommand::Rest`].
    fn set_resting(&mut self, on: bool) {
        if on == self.resting {
            return;
        }
        if on {
            self.set_paused(true);
            self.resting = true;
            self.let_go = true;
            self.preview_pending = false;
            self.step_pending = false;
            self.queue.clear();
            self.pending_video.clear();
            self.video_input_retry_at = None;
            self.video_held = false;
            self.floor_holdback = None;
            // What the host has not taken yet belongs to the decoder too.
            while self.frame_drain.try_recv().is_ok() {}
            if let Some(dec) = self.video_dec.as_mut() {
                dec.rest();
            }
            return;
        }
        self.resting = false;
        if std::mem::take(&mut self.let_go) {
            self.seek_to(self.place());
        }
    }

    /// `StepFrame`: pause, then show exactly one more picture (the next
    /// queued one, or the next one decoded) and move the clock to it.
    fn step_frame(&mut self) {
        if self.video_dec.is_none() || self.ended {
            return;
        }
        if !self.paused {
            self.set_paused(true);
        }
        self.stepped = true;
        self.step_pending = true;
        // The paused-seek preview path decodes and shows one picture.
        self.preview_pending = true;
        self.dirty = true;
    }

    /// `StepFrameBackward`: pause, then seek back by one nominal frame
    /// duration (clamped to `0.0`) so the paused preview path shows the
    /// previous picture.
    fn step_frame_backward(&mut self) {
        if self.video_dec.is_none() {
            return;
        }
        if !self.paused {
            self.set_paused(true);
        }
        let fps = self
            .video_track
            .as_ref()
            .map(|t| t.fps)
            .filter(|f| f.is_finite() && *f > 0.0)
            .unwrap_or(24.0);
        let step = 1.0 / fps;
        let anchor = self.last_delivered_pts.unwrap_or_else(|| self.position());
        let target = (anchor - step).max(0.0);
        // The nominal rate says nothing exact about a variable-rate
        // stream's previous picture: the floor sits just below the picture
        // on screen and the last one decoded before it is shown (see
        // `enqueue`). The decoder may only skip pictures well before it.
        let back = BackStep {
            floor: anchor - SEEK_FLOOR_TOLERANCE_SECS,
            decoder_floor: (anchor - BACK_STEP_DECODE_FRAMES * step).max(0.0),
        };
        if self.seek_with(target, Some(back)) {
            // The position moves to the picture shown.
            self.step_pending = true;
        }
        self.stepped = true;
        self.preview_pending = true;
        self.dirty = true;
    }

    /// Where the film is, for the host and for seeks: the position, plus what
    /// was left out on the way there ([`Demuxer::holes`]).
    fn place(&self) -> f64 {
        let at = self.position();
        let passed = self
            .demuxer
            .holes()
            .into_iter()
            .filter(|(when, _)| *when <= at);
        let place = at + passed.map(|(_, secs)| secs).sum::<f64>();
        if self.duration > 0.0 {
            place.min(self.duration)
        } else {
            place
        }
    }

    /// Playback position on the clock of the packets, held at the duration
    /// once ended.
    fn position(&self) -> f64 {
        if self.ended && self.duration > 0.0 {
            return self.duration;
        }
        let t = self.clock.current_time();
        if self.duration > 0.0 {
            t.min(self.duration)
        } else {
            t
        }
    }

    fn buffering_done(&self) -> bool {
        if self.video_held {
            return false;
        }
        if self.eos || self.demux_eos {
            return true;
        }
        let start = self.pictures_ahead().map_or(1, |n| (n / 3).max(1));
        let video_ready = self.video_dec.is_none() || self.queue.len() >= start;
        let audio_ready = match (&self.audio_out, &self.audio_dec) {
            (Some(out), Some(_)) => {
                out.buffered_secs() >= AUDIO_PREROLL_SECS || self.sound_is_mute()
            }
            _ => true,
        };
        // `wants_packet` stops reading at a full queue, so a full queue must
        // end buffering or playback would never start.
        (video_ready && audio_ready) || self.queue.len() >= self.max_video_queue()
    }

    /// How many decoded frames `queue` holds at most: fewer when they are
    /// zero-copy (a decoder that cannot export falls back to CPU frames
    /// even with `prefer_dmabuf`, and those get the deeper queue). The
    /// zero-copy depth follows the surface size, see [`zero_copy_queue_limit`].
    fn max_video_queue(&self) -> usize {
        if let Some(ahead) = self.pictures_ahead() {
            return ahead;
        }
        let zero_copy = self.prefer_dmabuf
            && self
                .queue
                .front()
                .is_none_or(|f| matches!(f, EngineFrame::ZeroCopy(_)));
        if zero_copy {
            let (width, height, format) = self.last_zc_format.unwrap_or((0, 0, PixelFormat::P010));
            let limit = zero_copy_queue_limit(width, height, format, self.zc_allocation_tight);
            // More than the decoder lends would never fill the queue: every
            // attempt to would be turned away, hundreds of times a second.
            self.video_dec
                .as_ref()
                .and_then(|d| d.picture_queue_limit())
                .map_or(limit, |lent| limit.min(lent.max(1)))
        } else {
            let bytes = match self.last_cpu_frame_bytes {
                0 => self.video_track.as_ref().map_or(0, track_frame_bytes),
                bytes => bytes,
            };
            cpu_queue_limit(bytes)
        }
    }

    /// [`VideoDecoder::ahead_pictures`] of the stream's decoder.
    fn pictures_ahead(&self) -> Option<usize> {
        self.video_dec
            .as_ref()
            .and_then(|d| d.ahead_pictures())
            .map(|n| n.max(MIN_ZERO_COPY_QUEUE))
    }

    /// The pictures waited for before playback goes on after running dry.
    fn resume_pictures(&self) -> usize {
        self.pictures_ahead()
            .map_or(REBUFFER_VIDEO_WATERMARK_FRAMES, |n| n / 2)
    }

    /// Mid-stream re-buffering is over: enough is queued again on every
    /// stream, the demuxer is done, or nothing more would be read (a
    /// full queue must end it or playback would never resume).
    fn rebuffering_done(&self) -> bool {
        if self.reconnect.is_some() || self.video_held {
            return false;
        }
        if self.eos || self.demux_eos {
            return true;
        }
        let video_ready = self.video_dec.is_none()
            || self.queue.len() >= self.resume_pictures().min(self.max_video_queue())
            || !self.pictures_keep_up();
        let audio_ready = match (&self.audio_out, &self.audio_dec) {
            (Some(out), Some(_)) => {
                out.unheard_secs() >= REBUFFER_AUDIO_WATERMARK_SECS || !self.audio_keeps_up()
            }
            _ => true,
        };
        (video_ready && audio_ready) || !self.wants_packet()
    }

    /// Packets of the sound come, but nothing to hear with them (a format only half known, a
    /// damaged stretch): the film goes on without.
    fn sound_is_mute(&self) -> bool {
        let to = self.last_audio_read_pts;
        let spans = self.mute_since.zip(to).map(|(from, to)| to - from);
        spans.is_some_and(|secs| secs > MUTE_SOUND_SECS)
    }

    /// The picture's packets keep pace with those of the sound that is heard (so a missing one
    /// means a stall, not a track that ended, or a still that stands).
    fn pictures_keep_up(&self) -> bool {
        if self.audio_out.is_none() || self.audio_dec.is_none() || self.sound_is_mute() {
            return true;
        }
        let Some(sound) = self.last_audio_read_pts else {
            return true;
        };
        let pictures = self.last_video_read_pts.or(self.on_screen_pts);
        pictures.unwrap_or(self.seek_floor.unwrap_or(0.0)) + PICTURE_GAP_SECS >= sound
    }

    /// The audio track's packets keep pace with the video's (so silence
    /// means a stall, not a track that ended early).
    fn audio_keeps_up(&self) -> bool {
        if self.sound_is_mute() {
            return false;
        }
        match (self.last_audio_read_pts, self.last_video_read_pts) {
            (Some(audio), Some(video)) if self.video_dec.is_some() => {
                audio + AUDIO_TRACK_GAP_SECS >= video
            }
            (Some(_), _) => true,
            (None, _) => false,
        }
    }

    /// Playing, with data still to come, but a stream ran dry: no picture
    /// queued (or read ahead) and the next one overdue, or the audio
    /// device about to run out.
    #[cfg(test)]
    fn starving(&self) -> bool {
        self.starving_cause().is_some()
    }

    /// [`Worker::starving`], and which stream ran dry (video first).
    fn starving_cause(&self) -> Option<RebufferCause> {
        if self.paused || self.ended || self.seek_floor.is_some() {
            return None;
        }
        let grace = if self.packet_awaited {
            let picture = f64::from(self.frame_budget_ms()) / 1000.0;
            (picture * 1.5).clamp(DRY_VIDEO_GRACE_SECS, REBUFFER_VIDEO_GRACE_SECS)
        } else {
            REBUFFER_VIDEO_GRACE_SECS
        };
        let picture_overdue = self.queue.is_empty()
            && self
                .last_delivered_pts
                .is_some_and(|last| self.position() > last + grace);
        if self.video_held && picture_overdue {
            // No picture can come for now, whatever was read ahead: hold
            // the position (and the sound) until one can.
            return Some(RebufferCause::VideoStarved);
        }
        if self.eos || self.demux_eos {
            return None;
        }
        let running_dry = self.packet_awaited
            && self.pictures_ahead().is_some()
            && self.last_delivered_pts.is_some()
            && self.queued_ahead_secs() < DRY_AHEAD_SECS;
        let video_starving = self.video_dec.is_some()
            && self.pending_video.is_empty()
            && (picture_overdue || running_dry)
            && self.pictures_keep_up();
        let audio_starving = match (&self.audio_out, &self.audio_dec) {
            (Some(out), Some(_)) => {
                out.unheard_secs() < AUDIO_DRAINED_SECS && self.audio_keeps_up()
            }
            _ => false,
        };
        if video_starving {
            Some(RebufferCause::VideoStarved)
        } else if audio_starving {
            Some(RebufferCause::AudioStarved)
        } else {
            None
        }
    }

    /// Enter buffering mid-stream: the clock (and so the position and
    /// frame dropping) stops until the queues refill.
    fn start_rebuffering(&mut self, cause: RebufferCause) {
        if self.buffering {
            return;
        }
        log::debug!("re-buffering at {:.3} s", self.position());
        self.buffering = true;
        self.rebuffering = true;
        self.lead_wait_since = None;
        if cause != RebufferCause::Network && !self.video_held {
            let again = self
                .last_stall
                .is_some_and(|at| at.elapsed() < STALL_MEMORY);
            self.stalls = if again { self.stalls + 1 } else { 1 };
        }
        // Pictures late from waiting on data are no decoder deadline misses.
        self.slow_hw.interrupt();
        self.begin_rebuffer(cause);
        self.apply_clock();
        self.dirty = true;
    }

    /// Diagnostics: a mid-stream re-buffer starts (idempotent; a running
    /// one only takes the newer cause).
    fn begin_rebuffer(&mut self, cause: RebufferCause) {
        self.diag.snap.rebuffer.last_cause = cause;
        self.diag.last_deliver = None;
        if self.diag.rebuffer_since.is_some() {
            return;
        }
        self.diag.rebuffer_since = Some(Instant::now());
        let r = &mut self.diag.snap.rebuffer;
        r.count = r.count.saturating_add(1);
        let code = match cause {
            RebufferCause::None => 0.0,
            RebufferCause::VideoStarved => 1.0,
            RebufferCause::AudioStarved => 2.0,
            RebufferCause::Network => 3.0,
        };
        self.trace_event(TraceKind::RebufferStart, self.position(), code, 0.0);
    }

    /// Diagnostics: the re-buffer under way (if any) is over.
    fn end_rebuffer(&mut self) {
        let Some(since) = self.diag.rebuffer_since.take() else {
            return;
        };
        let ms = ms_u32(since.elapsed());
        let r = &mut self.diag.snap.rebuffer;
        r.total_ms = r.total_ms.saturating_add(u64::from(ms));
        r.current_ms = 0;
        self.trace_event(TraceKind::RebufferEnd, self.position(), ms as f32, 0.0);
    }

    fn update_buffering(&mut self) {
        if !self.buffering {
            if let Some(cause) = self.starving_cause() {
                self.start_rebuffering(cause);
            }
            return;
        }
        if self.paused && self.rebuffering {
            // The same stall goes on once it plays again: nothing is read meanwhile that would
            // tell of its end.
            return;
        }
        let done = if self.rebuffering {
            self.rebuffering_done()
        } else {
            self.reconnect.is_none() && self.buffering_done()
        };
        if done && self.start_lead_ready() {
            if self.rebuffering {
                self.end_rebuffer();
                self.last_stall = Some(Instant::now());
            }
            // The wait is no delivery interval.
            self.diag.last_deliver = None;
            self.buffering = false;
            self.rebuffering = false;
            self.state.refill = None;
            // Playback starts: from now on a slow answer is waited for.
            self.cancel.limit_answers(None);
            self.apply_clock();
            self.dirty = true;
        }
    }

    /// The time waits for a decoder that shows its pictures itself.
    fn hold_clock(&mut self) {
        let held = !self.clock_frozen() && self.video_dec.as_ref().is_some_and(|d| d.holds_clock());
        self.clock.hold(held);
        if held {
            self.clock_watch = None;
        }
    }

    /// Wall-clock fallback for an audio output that stopped moving the clock.
    ///
    /// The audio device drives the master clock. A device that takes no
    /// audio (or keeps reporting a latency that grows with what was
    /// written, as some headless VMs and emulators do) pins the clock, and
    /// playback sits on its first picture with the position stuck. When
    /// the clock runs unfrozen for [`AUDIO_CLOCK_STALL_WINDOW`] and moves
    /// less than [`AUDIO_CLOCK_STALL_RATIO`] of the wall time, the output
    /// is dropped: playback goes on video-only on the wall clock and
    /// `audio_error` says why (never the fatal `error`).
    fn check_audio_clock_stall(&mut self) {
        // (A decoder that shows the pictures plays the sound too, and is
        // watched by itself.)
        let driving = self.audio_out.is_some()
            && self.pictures_ahead().is_none()
            && !self.clock_frozen()
            && self.reconnect.is_none();
        if !driving {
            self.clock_watch = None;
            return;
        }
        // Time, speed and the paused flag under one clock lock.
        let (time, speed, clock_paused) = self.clock.snapshot();
        if clock_paused {
            self.clock_watch = None;
            return;
        }
        let now = crate::time::awake_now();
        let anchored = self.clock.snap_count();
        let Some(watch) = self.clock_watch else {
            self.clock_watch = Some(ClockWatch {
                since: now,
                start: time,
                anchored,
                again: false,
            });
            return;
        };
        if watch.anchored != anchored && !watch.again {
            // The device took over: its latency, or the delay somebody set, put the clock back by
            // as much. What counts is how it goes from there.
            self.clock_watch = Some(ClockWatch {
                since: now,
                start: time,
                anchored,
                again: true,
            });
            return;
        }
        let wall = now.saturating_duration_since(watch.since);
        if wall < AUDIO_CLOCK_STALL_WINDOW {
            return;
        }
        let start = watch.start;
        self.clock_watch = Some(ClockWatch {
            since: now,
            start: time,
            anchored,
            again: false,
        });
        let expected = wall.as_secs_f64() * speed;
        if time - start >= expected * AUDIO_CLOCK_STALL_RATIO {
            return;
        }
        // At the very beginning each callback puts the clock back to 0 until the first sample is
        // through a long way to the ear (AirPlay's two seconds).
        let way = self.clock.output_latency_secs();
        if time < AT_THE_START_SECS && way > time && way <= LONGEST_WAY_SECS {
            return;
        }
        let buffered = self
            .audio_out
            .as_ref()
            .map_or(0.0, AudioOutput::buffered_secs);
        // Re-anchor on the wall clock where the picture is, then let the
        // output go (dropping it joins its device thread). The next seek
        // opens a fresh one (see `reopen_stalled_audio`).
        self.audio_out = None;
        self.audio_stall_drops = self.audio_stall_drops.saturating_add(1);
        self.clock.set_time(time);
        self.clock_watch = None;
        self.record_audio_error(format!(
            "audio output stalled (clock moved {:.0} ms in {:.0} ms with {:.0} ms of audio \
             queued); playing without sound",
            (time - start) * 1000.0,
            wall.as_secs_f64() * 1000.0,
            buffered * 1000.0
        ));
    }

    /// Runs a due reconnect attempt. Returns whether it did any work.
    fn try_reconnect(&mut self) -> bool {
        let Some(state) = self.reconnect else {
            return false;
        };
        let gone = || PlayerError::Demux("the attempt ended without an answer".into());
        if let Some((coming, _)) = &self.reopening {
            let answer = match coming.try_recv() {
                Ok(answer) => answer,
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => Err(gone()),
            };
            self.reopening = None;
            self.reopened(state, answer);
            return true;
        }
        if Instant::now() < state.next_at {
            return false;
        }
        let Some(reopen) = self.reopen.clone() else {
            self.reconnect = None;
            self.demux_eos = true;
            return true;
        };
        log::info!(
            "reconnecting (attempt {} of {})",
            state.attempts + 1,
            RECONNECT_BACKOFF.len()
        );
        let r = &mut self.diag.snap.rebuffer;
        r.reconnect_attempts = r.reconnect_attempts.saturating_add(1);
        // It may take a minute, and whoever watches presses pause meanwhile.
        let (tell, coming) = channel::bounded(1);
        let attempt = Arc::clone(&reopen);
        let (at, quality) = (self.place(), self.demuxer.quality());
        let thread = thread::Builder::new().name("veylo-reopen".into());
        let begun = thread.spawn(move || {
            let _ = tell.send(attempt(at, quality));
        });
        let answer = match begun {
            Ok(_) => match coming.recv_timeout(AT_ONCE) {
                Ok(answer) => answer,
                Err(RecvTimeoutError::Timeout) => {
                    self.reopening = Some((coming, Instant::now()));
                    return true;
                }
                Err(RecvTimeoutError::Disconnected) => Err(gone()),
            },
            // No thread to spare: here, then.
            Err(_) => reopen(at, quality),
        };
        self.reopened(state, answer);
        true
    }

    /// An attempt to open the source again came to this.
    fn reopened(&mut self, state: Reconnect, answer: Reopened) {
        let attempt = state.attempts + 1;
        match answer {
            Ok((demuxer, _)) if !same_film(self.duration, demuxer.info().duration_secs) => {
                self.reconnect_failed(attempt, &"another file came in the film's place");
            }
            Ok((demuxer, http_stats)) => {
                let r = &mut self.diag.snap.rebuffer;
                r.reconnect_successes = r.reconnect_successes.saturating_add(1);
                self.demuxer = demuxer;
                match (&self.http_stats, &http_stats) {
                    // (Its clones are with whoever makes stills of the film.)
                    (Some(mine), Some(new)) => mine.follow(new),
                    _ => self.http_stats = http_stats,
                }
                self.reconnect = None;
                self.reserves = self.demuxer.reserves();
                self.restore_tracks();
                let mut read_to = self.outage.map(|o| o.read_to);
                if self.demuxer.is_live() {
                    // A live stream opened again starts a new timeline: its
                    // pictures would all lie before the old position. Only
                    // what is newer than the list it begins with is news.
                    self.land(self.demuxer.begins_at(), None);
                    read_to = self.demuxer.live_end();
                } else {
                    // Restart decoding at the position being watched; seeking
                    // keeps the clock stopped (buffering) until data is back.
                    self.seek_to(self.place());
                }
                self.outage = Some(Outage {
                    attempts: attempt,
                    read_to: read_to.unwrap_or_else(|| self.position()),
                });
                if self.reconnect.is_some() {
                    // The seek on the new connection failed on the network
                    // too: that was this attempt, not a fresh first one.
                    self.reconnect_failed(attempt, &"seek after reconnecting failed");
                }
                self.dirty = true;
            }
            Err(e) => {
                let since = state.offline_since.unwrap_or_else(Instant::now);
                if server_answered(&e) || since.elapsed() >= OFFLINE_PATIENCE {
                    self.reconnect_failed(attempt, &e);
                } else {
                    // That says nothing against the source: no attempt spent.
                    log::warn!("offline for {:?}: {e}", since.elapsed());
                    self.reconnect = Some(Reconnect {
                        next_at: Instant::now() + OFFLINE_RETRY,
                        offline_since: Some(since),
                        ..state
                    });
                    self.dirty = true;
                }
            }
        }
    }

    /// The connection broke in the middle of the stream. Attempts already
    /// made for the same place count: a source that opens fine but cannot
    /// deliver one part of the file must end in the `error` too.
    fn connection_lost(&mut self, e: &PlayerError) {
        let read_to = [self.last_video_read_pts, self.last_audio_read_pts]
            .into_iter()
            .flatten()
            .fold(self.position(), f64::max);
        let known = self
            .outage
            .filter(|o| read_to <= o.read_to + RECONNECT_PROGRESS_SECS);
        let outage = Outage {
            attempts: known.map_or(0, |o| o.attempts),
            read_to: known.map_or(read_to, |o| o.read_to.max(read_to)),
        };
        self.outage = Some(outage);
        log::warn!("demux: {e}; {} reconnects so far", outage.attempts);
        self.reconnect_after(outage.attempts, e);
        if self.reconnect.is_some() {
            // Keep the picture and position, stop the clock and reconnect in
            // the background.
            self.start_rebuffering(RebufferCause::Network);
            self.rebuffering = true;
            self.begin_rebuffer(RebufferCause::Network);
        }
    }

    /// Reconnect attempt `attempt` failed.
    fn reconnect_failed(&mut self, attempt: usize, e: &dyn fmt::Display) {
        log::warn!("reconnect attempt {attempt} failed: {e}");
        self.reconnect_after(attempt, e);
    }

    /// Plans the reconnect that follows `attempts` failed ones after its
    /// backoff, or the fatal `error` once every attempt was made.
    fn reconnect_after(&mut self, attempts: usize, e: &dyn fmt::Display) {
        match RECONNECT_BACKOFF.get(attempts) {
            Some(wait) => {
                self.reconnect = Some(Reconnect {
                    attempts,
                    next_at: Instant::now() + *wait,
                    offline_since: None,
                });
            }
            None => {
                self.reconnect = None;
                self.record_error(format!(
                    "connection lost; {attempts} reconnect attempts failed: {e}"
                ));
                self.demux_eos = true;
                self.cut_short = true;
                self.rebuffering = self.buffering;
            }
        }
    }

    /// A seek to `target` hit a dropped connection: nothing from before it
    /// is shown, the clock waits at `target`, and the reconnect seeks there.
    fn reconnect_to(&mut self, target: f64) {
        self.land(target, None);
        self.reconnect = Some(Reconnect {
            attempts: 0,
            next_at: Instant::now() + RECONNECT_BACKOFF[0],
            offline_since: None,
        });
        self.rebuffering = true;
        self.begin_rebuffer(RebufferCause::Network);
        // Set on the stopped clock, so it stays exactly there.
        self.clock.set_time(target);
    }

    /// Selects the audio and subtitle tracks in use on a re-opened demuxer.
    fn restore_tracks(&mut self) {
        if let Some(index) = self.audio_index.filter(|&i| i < self.audio_tracks.len()) {
            match self.select_demuxer_audio(index) {
                Ok(true) if self.audio_output_enabled => self.open_audio_decoder(index),
                Ok(_) => {}
                Err(e) => {
                    let id = self.audio_tracks[index].track_id;
                    self.record_warning(format!("selecting audio track {id} after reconnect: {e}"));
                }
            }
        }
        let subtitle_id = match self.subtitle_source {
            SubtitleSource::Track(i) => self.subtitle_tracks.get(i).map(|t| t.track_id),
            SubtitleSource::Off | SubtitleSource::External => None,
        };
        if let Err(e) = self.demuxer.select_subtitle_track(subtitle_id) {
            self.record_warning(format!("selecting subtitles after reconnect: {e}"));
        }
        self.read_lines_again();
    }

    // -- seeking and track selection ------------------------------------------

    /// `target` limited to the media (`0..=duration`, or what a live stream has so far).
    fn clamp_seek(&self, target: f64) -> f64 {
        let lower = self.demuxer.live_begin().unwrap_or(0.0).max(0.0);
        let upper = if self.duration > 0.0 {
            self.duration
        } else if let Some(end) = self.demuxer.live_end() {
            (end - LIVE_EDGE_SECS).max(self.position())
        } else {
            f64::MAX
        };
        target.clamp(lower.min(upper), upper)
    }

    /// Seeks to `target`. Returns whether the seek was made (or, for a
    /// dropped connection, a reconnect to it is under way); a failed seek
    /// is a `warning` and playback goes on where it was.
    fn seek_to(&mut self, target: f64) -> bool {
        self.seek_with(target, None)
    }

    /// [`Worker::seek_to`]; `back_step` makes it a frame step backward.
    fn seek_with(&mut self, target: f64, back_step: Option<BackStep>) -> bool {
        let target = self.clamp_seek(target);
        log::debug!("seek to {target:.3} s");
        self.packet_awaited = false;
        self.demuxer.hold();
        self.seek_within_lines(target);
        // Some sources load what is there first: the old place is not heard meanwhile.
        let was_buffering = std::mem::replace(&mut self.buffering, true);
        self.apply_clock();
        self.cancel.begin_read(self.cmd_rx.is_empty());
        let sought = self.demuxer.seek(target);
        if self.cancel.end_read() {
            // The next command waits behind this seek: made again after it
            // (unless it is another seek).
            self.land(target, back_step);
            self.resume_seek = Some(target);
            return true;
        }
        if let Err(e) = sought {
            if self.reopen.is_some() && is_network_error(&e) {
                log::warn!("seek: {e}; reconnecting");
                self.reconnect_to(target);
                return true;
            }
            self.record_warning(format!("seek to {target:.3} s failed: {e}"));
            self.buffering = was_buffering;
            self.apply_clock();
            return false;
        }
        self.land(target, back_step);
        self.read_lines_left_out(target);
        true
    }

    /// Restarts decoding, clock and queues at `target`, where the demuxer
    /// was just positioned.
    fn land(&mut self, target: f64, back_step: Option<BackStep>) {
        // The demuxer reads on from here: one request for all that follows.
        if let Some(http) = &self.http_stats {
            http.reads_on();
        }
        self.seeks += 1;
        self.outage = None;
        // A source that found its place again may have what is there: only a read that fails says
        // that it needs another connection.
        self.reconnect = None;
        self.reopening = None;
        self.resume_seek = None;
        self.rebase = Rebase::default();
        self.mute_since = None;
        self.shown_at = None;
        self.drained_since = None;
        self.to_the_end = None;
        self.halted = false;
        if std::mem::take(&mut self.cut_short) {
            // Away from where the stream broke off: it goes on.
            self.state.error = None;
        }
        let (floor, decoder_floor) =
            back_step.map_or((target, target), |b| (b.floor, b.decoder_floor));
        // From the picture on screen: ten presses of +10 s are a long jump.
        let jump = (target - self.on_screen_pts.unwrap_or_else(|| self.position())).abs();
        let previews = back_step.is_none()
            && jump >= SEEK_PREVIEW_MIN_JUMP_SECS
            && !self.zc_allocation_tight
            // Copying a hardware picture out can take as long as the seek.
            && (self.prefer_dmabuf || !self.using_hwdec)
            && self.video_dec.as_ref().is_some_and(|d| d.previews_seeks());
        self.seek_preview = previews.then_some(jump);
        // The seek's floor replaces any catch-up floor.
        self.catch_up_floor = false;
        self.late_drop_streak = 0;
        self.slow_hw.interrupt();
        self.fps_estimator.restart();
        self.eos_flush_stalled_since = None;
        self.eos_flush_given_up = false;
        if let Some(dovi) = self.dovi.as_mut() {
            dovi.reset();
        }
        if let Some(dec) = self.video_dec.as_mut() {
            let reset = dec.reset();
            // Pictures before the target only rebuild references.
            dec.set_seek_floor((!previews).then_some(decoder_floor));
            if let Err(e) = reset {
                self.record_warning(format!("resetting video decoder: {e}"));
            }
        }
        if let Some(dec) = self.audio_dec.as_mut() {
            dec.reset();
        }
        if let Some(out) = &self.audio_out {
            out.clear();
        }
        self.audio_decode_errors = 0;
        self.reopen_stalled_audio();
        if let Some((_, tries)) = self.output_wanted {
            // Somebody is there: at once.
            if let Some(due) = Instant::now().checked_sub(OUTPUT_RETRY_SLOWLY) {
                self.output_wanted = Some((due, tries));
            }
            self.look_for_an_output();
        }
        // Streamed cues are re-read from the new position; the external
        // file's cues stay.
        self.streamed_subs.clear();
        self.forget_lines();
        self.invalidate_subtitle_text();
        self.queue.clear();
        self.pending_video.clear();
        self.video_input_retry_at = None;
        self.video_held = false;
        self.silent_hw.restart();
        self.floor_holdback = None;
        // Pictures from before the seek must not reach the host afterwards.
        while self.frame_drain.try_recv().is_ok() {}
        // Catching up to the target decodes faster than real time.
        self.fps_window = None;
        self.clock.set_time(target);
        self.demux_eos = false;
        self.eos = false;
        self.ended = false;
        // Audio-only playback lifts it at the first audio frame there.
        self.seek_floor = Some(floor);
        // Of the sound what is heard with that picture.
        self.sound_floor = Some((floor - self.audio_delay).max(0.0));
        self.back_step = back_step.is_some();
        self.preview_pending = self.paused && self.video_dec.is_some();
        self.buffering = true;
        self.rebuffering = false;
        self.state.refill = None;
        self.lead_wait_since = None;
        self.lead_line.since = None;
        self.last_delivered_pts = None;
        self.last_video_read_pts = None;
        self.last_audio_read_pts = None;
        self.stepped = false;
        self.step_pending = false;
        self.apply_clock();
        self.dirty = true;
        // Diagnostics: a seek ends a re-buffer and restarts the timings;
        // after start-up it is timed to its first picture.
        self.end_rebuffer();
        self.diag.last_deliver = None;
        if self.diag.snap.rebuffer.startup_ms.is_some() {
            self.diag.seek_at = Some(Instant::now());
        }
        self.trace_event(TraceKind::Seek, target, target as f32, 0.0);
    }

    /// Has the demuxer deliver track `index`, which may teach us its real
    /// format (see [`select_demuxer_audio`]).
    fn select_demuxer_audio(&mut self, index: usize) -> Result<bool> {
        let learned = select_demuxer_audio(self.demuxer.as_mut(), &mut self.audio_tracks[index])?;
        if learned {
            self.state.audio_tracks.clone_from(&self.audio_tracks);
            self.dirty = true;
        }
        Ok(learned)
    }

    /// Opens the decoder of track `index`. Without one playback goes on
    /// silently (the picture keeps the clock); `audio_error` tells the host
    /// why there is no sound.
    fn open_audio_decoder(&mut self, index: usize) {
        self.audio_decode_errors = 0;
        self.state.audio_error = None;
        let track = &self.audio_tracks[index];
        self.audio_dec = match AudioDecoder::new(track) {
            Ok(dec) => Some(dec),
            Err(e) => {
                let error = format!(
                    "audio track {} ({:?}) cannot be decoded: {e}",
                    track.track_id, track.codec
                );
                self.record_audio_error(error);
                None
            }
        };
    }

    fn select_audio_index(&mut self, index: usize) {
        self.resume_track = None;
        let Some(id) = self.audio_tracks.get(index).map(|t| t.track_id) else {
            return;
        };
        // The host sees the new track right away, not at the next tick.
        let was = self.state.selected_audio_id.replace(id);
        self.dirty = true;
        if self.audio_index == Some(index) {
            return;
        }
        // Some sources load the track's first part here: the picture and the
        // old track do not go on meanwhile.
        self.packet_awaited = false;
        self.demuxer.hold();
        let was_buffering = std::mem::replace(&mut self.buffering, true);
        self.apply_clock();
        self.cancel.begin_read(self.cmd_rx.is_empty());
        let selected = self.select_demuxer_audio(index);
        let given_up = self.cancel.end_read();
        self.buffering = was_buffering;
        self.apply_clock();
        if let Err(e) = selected {
            if given_up {
                // The next command waits behind this one.
                self.resume_track = Some(index);
                return;
            }
            self.state.selected_audio_id = was;
            self.record_warning(format!("selecting audio track {id}: {e}"));
            return;
        }
        self.audio_index = Some(index);
        if !self.audio_output_enabled {
            return;
        }
        self.open_audio_decoder(index);
        // A newly chosen track gets fresh stall-reopen chances.
        self.audio_stall_drops = 0;
        if self.audio_dec.is_some() && self.audio_out.is_none() {
            let track = self.audio_tracks[index].clone();
            if let Err(e) = self.open_audio_output(&track) {
                self.record_audio_error(format!("no audio output: {e}"));
                self.output_wanted = Some((Instant::now(), 0));
            }
        } else if let Some(out) = &self.audio_out {
            out.set_track(&self.audio_tracks[index]);
        }
        // Restart at the current position so the new track lines up with
        // the picture instead of the demuxer's read-ahead point.
        self.seek_to(self.place());
    }

    /// Open the audio device for `track` and hand it the current pause,
    /// volume, delay and DSP state.
    fn open_audio_output(&mut self, track: &AudioTrackInfo) -> Result<()> {
        let (rate, channels) = output_format(track);
        #[cfg(all(test, not(target_os = "android")))]
        let opened = if self.test_missing_outputs > 0 {
            self.test_missing_outputs -= 1;
            Err(PlayerError::Audio("no device".into()))
        } else if self.test_deviceless_audio {
            Ok(AudioOutput::without_device(
                rate,
                channels,
                Arc::clone(&self.clock),
            ))
        } else {
            AudioOutput::new_with_config(
                rate,
                channels,
                Arc::clone(&self.clock),
                self.audio_output_config.clone(),
            )
        };
        #[cfg(not(all(test, not(target_os = "android"))))]
        let opened = AudioOutput::new_with_config(
            rate,
            channels,
            Arc::clone(&self.clock),
            self.audio_output_config.clone(),
        );
        let out = opened?;
        out.set_paused(self.clock_frozen());
        self.audio_out = Some(out);
        self.apply_volume();
        self.apply_audio_effects();
        // After those: they decide what it is played as.
        if let Some(out) = &self.audio_out {
            out.set_track(track);
        }
        Ok(())
    }

    /// The film began without a sound output: one may have come up since. (One
    /// that goes away later is followed by the output itself.)
    fn look_for_an_output(&mut self) {
        let Some((last, tries)) = self.output_wanted else {
            return;
        };
        let track = self.audio_index.and_then(|i| self.audio_tracks.get(i));
        let (Some(track), true, true) = (
            track.cloned(),
            self.audio_out.is_none() && self.audio_dec.is_some(),
            self.audio_output_enabled,
        ) else {
            self.output_wanted = None;
            return;
        };
        let every = if tries < OUTPUT_RETRIES {
            OUTPUT_RETRY
        } else {
            OUTPUT_RETRY_SLOWLY
        };
        if last.elapsed() < every {
            return;
        }
        match self.open_audio_output(&track) {
            Ok(()) => {
                log::info!("a sound output is there now");
                self.output_wanted = None;
                self.clock_watch = None;
                self.state.audio_error = None;
                self.dirty = true;
            }
            Err(e) => {
                log::debug!("still no audio output: {e}");
                self.output_wanted = Some((Instant::now(), tries.saturating_add(1)));
            }
        }
    }

    /// A seek after the stall watchdog dropped the audio output opens a new
    /// one, so sound comes back without a track switch (a seek right after
    /// a device hiccup, or a latency glitch the watchdog took for a stall,
    /// used to leave playback silent for good). Bounded by
    /// [`MAX_AUDIO_STALL_REOPENS`] so a device that really takes no audio
    /// does not hold the clock again after every seek.
    fn reopen_stalled_audio(&mut self) {
        if self.audio_out.is_some()
            || self.audio_dec.is_none()
            || !self.audio_output_enabled
            || self.audio_stall_drops == 0
            || self.audio_stall_drops > MAX_AUDIO_STALL_REOPENS
        {
            return;
        }
        let Some(track) = self
            .audio_index
            .and_then(|i| self.audio_tracks.get(i))
            .cloned()
        else {
            return;
        };
        match self.open_audio_output(&track) {
            Ok(()) => {
                log::info!(
                    "audio output reopened after a stall ({} so far)",
                    self.audio_stall_drops
                );
                self.clock_watch = None;
                self.state.audio_error = None;
                self.dirty = true;
            }
            Err(e) => log::warn!("reopening the audio output after a stall: {e}"),
        }
    }

    /// Switch the subtitle source. `reseek` re-reads from the current
    /// position so an embedded track shows cues that were already demuxed.
    fn set_subtitle_source(&mut self, source: SubtitleSource, reseek: bool) {
        self.stop_saying();
        if matches!(source, SubtitleSource::Track(_)) && source == self.subtitle_source {
            // Already on: the lines read so far stay.
            return;
        }
        let track_id = match source {
            SubtitleSource::Track(i) => self.subtitle_tracks.get(i).map(|t| t.track_id),
            SubtitleSource::Off | SubtitleSource::External => None,
        };
        let source = match self.demuxer.select_subtitle_track(track_id) {
            Ok(()) => source,
            Err(e) => {
                let _ = self.demuxer.select_subtitle_track(None);
                self.record_warning(format!("subtitle track not available: {e}"));
                SubtitleSource::Off
            }
        };
        let changed = source != self.subtitle_source;
        self.streamed_subs.clear();
        self.invalidate_subtitle_text();
        if let SubtitleSource::Track(i) = source {
            if let Some(track) = self.subtitle_tracks.get(i) {
                // ASS `[V4+ Styles]` the track's events inherit.
                self.streamed_subs
                    .set_track_header(&track.codec, &track.extra_data);
            }
        }
        self.subtitle_source = source;
        self.dirty = true;
        if reseek && changed && matches!(source, SubtitleSource::Track(_)) {
            self.seek_to(self.place());
        }
    }

    /// See [`EngineCommand::SelectForcedPictures`].
    fn set_forced_only(&mut self, only: bool) {
        if self.streamed_subs.forced_only() != only {
            self.streamed_subs.set_forced_only(only);
            self.subtitle_tick = true;
            self.dirty = true;
        }
    }

    fn set_subtitle_enabled(&mut self, enabled: bool) {
        self.stop_saying();
        self.subtitle_enabled = enabled;
        self.invalidate_subtitle_text();
        self.streamed_subs.set_enabled(enabled);
        if let Some(external) = &mut self.external_subs {
            external.set_enabled(enabled);
        }
    }

    /// Reads an external subtitle file on this thread (at open time).
    fn load_external(&mut self, file: &SubtitleFile) {
        self.apply_external(load_subtitle_file(file));
    }

    /// `LoadExternalSubtitle`: a big file takes a while to read and parse,
    /// so a helper thread does it and [`Worker::poll_external_load`] takes
    /// the result. A newer load replaces one still under way.
    fn load_external_async(&mut self, file: SubtitleFile) {
        let (tx, rx) = channel::bounded(1);
        let job = file.clone();
        let spawned = thread::Builder::new()
            .name("veylo-subload".into())
            .spawn(move || {
                let _ = tx.send(load_subtitle_file(&job));
            });
        match spawned {
            Ok(_) => self.external_load = Some(rx),
            Err(e) => {
                log::warn!("subtitle loader thread: {e}; loading here");
                self.external_load = None;
                self.load_external(&file);
            }
        }
    }

    /// Applies a finished background subtitle load, if any.
    fn poll_external_load(&mut self) {
        let Some(rx) = &self.external_load else {
            return;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.external_load = None;
                self.apply_external(result);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => self.external_load = None,
        }
    }

    fn apply_external(&mut self, loaded: std::result::Result<SubtitleEngine, String>) {
        match loaded {
            Ok(mut engine) => {
                engine.set_delay(self.subtitle_delay);
                engine.set_enabled(self.subtitle_enabled);
                self.external_subs = Some(engine);
                self.invalidate_subtitle_text();
                self.set_subtitle_source(SubtitleSource::External, false);
                self.dirty = true;
            }
            Err(message) => self.record_warning(message),
        }
    }

    /// Forgets the text-cue window of the last subtitle refresh, so the
    /// next one scans the timeline again.
    fn invalidate_subtitle_text(&mut self) {
        self.subtitle_text_window = None;
    }

    /// The text and the regions of the subtitle source shown at
    /// `time_secs` from one scan of its timeline, and the next time they
    /// can change (`None`: not before the cues themselves change).
    fn active_subtitle_all(
        &self,
        time_secs: f64,
    ) -> (Option<String>, Vec<StyledSubtitle>, Option<f64>) {
        match self.shown_subs() {
            Some(engine) => {
                let (text, regions) = engine.active_all_at(time_secs);
                (text, regions, engine.next_change_after(time_secs))
            }
            None => (None, Vec::new(), None),
        }
    }

    /// The PGS picture of the selected embedded track or external `.sup`
    /// file at `time_secs`.
    fn active_subtitle_bitmap(&self, time_secs: f64) -> Option<&SubtitleBitmap> {
        self.shown_subs()?.active_bitmap_at(time_secs)
    }

    /// [`Self::active_subtitle_bitmap`] as a shared handle (no pixel copy).
    fn active_subtitle_bitmap_arc(&self, time_secs: f64) -> Option<Arc<SubtitleBitmap>> {
        self.shown_subs()?.active_bitmap_arc_at(time_secs)
    }

    // -- decoding -------------------------------------------------------------

    /// See [`VideoDecoder::coming_up`].
    fn video_coming_up(&self) -> bool {
        self.video_dec.as_ref().is_some_and(|d| d.coming_up())
    }

    fn wants_packet(&self) -> bool {
        if self.eos || self.demux_eos || self.reconnect.is_some() {
            return false;
        }
        let audio_low = match (&self.audio_out, &self.audio_dec) {
            (Some(out), Some(_)) => out.buffered_secs() < AUDIO_HIGH_WATER_SECS,
            _ => true,
        };
        let max_queued = self.max_video_queue();
        // A file may have its sound far behind the picture it belongs to: then more pictures are
        // held to get at it.
        let dry = match (&self.audio_out, &self.audio_dec) {
            (Some(out), Some(_)) => {
                out.unheard_secs() < AUDIO_REFILL_SLACK_SECS && !self.sound_is_mute()
            }
            _ => false,
        };
        let lag = match (self.last_video_read_pts, self.last_audio_read_pts) {
            (Some(picture), Some(sound)) if dry => {
                // (Sound set to come earlier is read that much further ahead.)
                let early = (-self.audio_delay).max(0.0);
                (picture - sound).clamp(0.0, MAX_SOUND_LAG_SECS) + early
            }
            _ => 0.0,
        };
        let rate = 1000.0 / f64::from(self.frame_budget_ms().max(4.0));
        read_decision(&ReadInputs {
            has_video: self.video_dec.is_some() && self.pictures_keep_up(),
            max_pending: MAX_PENDING_VIDEO_PACKETS.max(((lag + 1.0) * rate) as usize),
            max_pending_bytes: match lag > 1.0 {
                true => MAX_LAGGING_VIDEO_BYTES,
                false => MAX_PENDING_VIDEO_BYTES,
            },
            paused: self.paused && !self.video_coming_up(),
            preview_pending: self.preview_pending,
            queued: self.queue.len(),
            max_queued,
            pending: self.pending_video.len(),
            pending_bytes: self.pending_video.bytes(),
            audio_low,
            waiting_for_video: self.buffering
                && self.queue.len() < self.resume_pictures().min(max_queued),
        })
    }

    /// Decode one read-ahead video packet if the picture queue has room
    /// (and, while paused, only for a paused-seek preview). Finishes the
    /// stream once the demuxer is done and nothing is pending. Returns
    /// whether it did any work.
    fn decode_pending_video(&mut self) -> bool {
        if self.video_dec.is_none() {
            self.pending_video.clear();
        }
        if self.resting {
            return false;
        }
        let may_decode = !self.paused
            || (self.preview_pending && self.queue.is_empty())
            || self.video_coming_up();
        if may_decode && self.queue.len() < self.max_video_queue() && !self.video_input_waiting() {
            if let Some(packet) = self.pending_video.pop_front() {
                if self.decode_video(&packet) {
                    // Turned away: first in line again, retried shortly.
                    self.pending_video.push_front(packet);
                    return false;
                }
                return true;
            }
        }
        if self.eos
            && may_decode
            && self.queue.len() < self.max_video_queue()
            && self.decoder_output_pending()
        {
            // The end-of-stream flush handed out a batch (zero-copy output
            // with every surface held): the next one.
            if let Some(dec) = self.video_dec.as_mut() {
                match flush_frames(dec.as_mut(), self.prefer_dmabuf) {
                    Ok(frames) if !frames.is_empty() => {
                        self.eos_flush_stalled_since = None;
                        self.enqueue(frames);
                        return true;
                    }
                    Ok(_) => {
                        // Nothing yet (the host may still hold surfaces):
                        // only for so long.
                        let since = *self
                            .eos_flush_stalled_since
                            .get_or_insert_with(Instant::now);
                        if since.elapsed() >= EOS_FLUSH_GIVE_UP {
                            log::warn!("decoder output pending at the end never came; ending");
                            self.eos_flush_given_up = true;
                        }
                        return false;
                    }
                    Err(e) => {
                        // A failed flush has nothing more to give.
                        self.eos_flush_given_up = true;
                        self.record_warning(format!("flushing video decoder: {e}"));
                    }
                }
            }
        }
        if self.demux_eos && !self.eos && self.pending_video.is_empty() {
            self.on_eos();
            return true;
        }
        false
    }

    /// A file that another program still writes ends where it ended when it
    /// was opened: whether there is enough more of it by now to go on with.
    fn read_what_came(&mut self) -> bool {
        let Some(file) = &mut self.growing else {
            return false;
        };
        let len = file_len(&file.path);
        if len < file.len + GROWN_BY {
            return false;
        }
        log::info!("the file grew from {} to {len} bytes; reading on", file.len);
        file.len = len;
        let reopen = Arc::clone(&file.reopen);
        let answer = reopen(self.place(), None);
        if let Err(e) = &answer {
            log::warn!("opening the file again: {e}");
            return false;
        }
        let first = Reconnect {
            attempts: 0,
            next_at: Instant::now(),
            offline_since: None,
        };
        self.reopened(first, answer);
        true
    }

    /// The source may find out on the way how long the film is: a second
    /// recording behind the first.
    fn learn_length(&mut self) {
        let secs = self.demuxer.info().duration_secs;
        let other = secs.is_finite() && (secs - self.duration).abs() > 0.5;
        if other && secs > 0.0 && self.duration > 0.0 {
            log::info!("the film is {secs:.1} s long, not {:.1} s", self.duration);
            self.duration = secs;
            self.state.duration_secs = secs;
            self.dirty = true;
        }
    }

    /// Takes the next packet from the demuxer. `false`: it has none ready
    /// ([`Demuxer::poll_packet`]), and there is time for something else.
    fn read_packet(&mut self) -> bool {
        if self.demuxer.needs_seek() {
            self.resume_seek.get_or_insert(self.place());
        }
        if let Some(target) = self.resume_seek.take() {
            self.seek_to(target);
            return true;
        }
        let began = Instant::now();
        let clock_was = self.clock.current_time();
        self.cancel.begin_read(self.cmd_rx.is_empty());
        let read = self.demuxer.poll_packet();
        let given_up = self.cancel.end_read();
        let stopped =
            began.elapsed() >= crate::io::net::READ_STALL && self.take_back_clock(clock_was);
        if given_up {
            self.resume_seek = Some(self.place());
            return true;
        }
        self.packet_awaited = matches!(read, Ok(Poll::Pending));
        let packet = match read {
            Ok(Poll::Pending) => return false,
            Ok(Poll::Ready(Some(mut packet))) => {
                if self.audio_out.is_some() && self.audio_dec.is_some() {
                    // (Without sound the clock follows the pictures: see `follow_pts_jump`.)
                    self.rebase.map(&mut packet);
                }
                self.learn_length();
                packet
            }
            Ok(Poll::Ready(None)) => {
                if self.read_what_came() {
                    return true;
                }
                log::debug!("end of stream");
                self.demux_eos = true;
                return true;
            }
            Err(e) => {
                if self.reopen.is_some() && is_network_error(&e) {
                    self.connection_lost(&e);
                    return true;
                }
                if self.read_what_came() {
                    return true;
                }
                self.record_error(format!("demux: {e}"));
                self.demux_eos = true;
                self.cut_short = true;
                return true;
            }
        };
        if stopped {
            // Playback ran dry in that read: with the one packet it brought
            // it would run dry again at once.
            self.start_rebuffering(if self.video_dec.is_some() {
                RebufferCause::VideoStarved
            } else {
                RebufferCause::AudioStarved
            });
        }
        self.note_packet_read(&packet);
        match packet.kind {
            TrackKind::Video => {
                if self.video_dec.is_none() {
                    return true;
                }
                if !self.resting
                    && self.pending_video.is_empty()
                    && self.queue.len() < self.max_video_queue()
                    && !self.video_input_waiting()
                {
                    if self.decode_video(&packet) {
                        self.pending_video.push_back(packet);
                    }
                } else {
                    // The picture queue is full: hold the packet so audio
                    // keeps being read while the head frame waits.
                    self.pending_video.push_back(packet);
                }
            }
            TrackKind::Audio => self.play_audio_packet(&packet),
            TrackKind::Subtitle => self.line_read(&packet),
        }
        true
    }

    /// A read kept this thread for long, and with it the picture: the clock
    /// ran on without anything to show or hear since `clock_was`. It goes
    /// back to there (or to the end of the sound that still played). Whether
    /// playback stood still.
    fn take_back_clock(&mut self, clock_was: f64) -> bool {
        if self.clock_frozen() {
            return false;
        }
        let stood_at = match (&self.audio_out, &self.audio_dec) {
            (Some(out), Some(_)) => {
                if out.unheard_secs() > AUDIO_DRAINED_SECS || !self.audio_keeps_up() {
                    return false;
                }
                self.clock.audio_position()
            }
            _ => clock_was,
        };
        if self.clock.current_time() > stood_at {
            self.clock.set_time(stood_at);
            self.dirty = true;
        }
        true
    }

    /// Read-ahead bookkeeping: newest timestamps per stream and the
    /// stream's byte rate.
    fn note_packet_read(&mut self, packet: &Packet) {
        let pts = packet.pts_secs;
        let finite = |t: f64| t.is_finite().then_some(t);
        match packet.kind {
            TrackKind::Video => {
                if let Some(t) = finite(pts) {
                    self.last_video_read_pts =
                        Some(self.last_video_read_pts.map_or(t, |p| p.max(t)));
                }
                self.diag
                    .frame_ms
                    .push((packet.duration_secs * 1000.0) as f32);
                if self.video_track.as_ref().is_some_and(|t| t.fps <= 0.0) {
                    if let Some(fps) = self.fps_estimator.push(pts) {
                        if let Some(t) = self.video_track.as_mut() {
                            t.fps = fps;
                        }
                        if let Some(dec) = self.video_dec.as_mut() {
                            dec.set_frame_rate(fps);
                        }
                        self.state.video_fps = nominal_fps(fps);
                    }
                }
            }
            TrackKind::Audio => {
                if let Some(t) = finite(pts) {
                    self.last_audio_read_pts =
                        Some(self.last_audio_read_pts.map_or(t, |p| p.max(t)));
                }
            }
            TrackKind::Subtitle => return,
        }
        self.stream_bytes = self.stream_bytes.saturating_add(packet.data.len() as u64);
        // The clock stream's durations measure the media the bytes cover.
        let clock_kind = if self.video_dec.is_some() {
            TrackKind::Video
        } else {
            TrackKind::Audio
        };
        if packet.kind == clock_kind
            && packet.duration_secs.is_finite()
            && packet.duration_secs > 0.0
        {
            self.stream_span_secs += packet.duration_secs;
        }
    }

    /// Seconds of media ready ahead of `position`: decoded and read-ahead
    /// data (the shorter of video and audio, as playback needs both), plus
    /// the HTTP read-ahead cache at the measured byte rate.
    /// `prefetch_bytes`: the HTTP source's read-ahead cache (0 for others).
    fn buffered_ahead(&self, position: f64, prefetch_bytes: u64) -> f64 {
        let video = self.video_dec.is_some().then(|| {
            let frame_end = self.queue.back().map(EngineFrame::pts_secs);
            let packet_end = self
                .pending_video
                .back()
                .map(|p| p.pts_secs + p.duration_secs.max(0.0));
            let end = match (frame_end, packet_end) {
                (Some(a), Some(b)) => Some(a.max(b)),
                (a, b) => a.or(b),
            };
            end.map_or(0.0, |end| (end - position).max(0.0))
        });
        let audio = match (&self.audio_out, &self.audio_dec) {
            (Some(out), Some(_)) => Some(out.unheard_secs().max(0.0)),
            _ => None,
        };
        let decoded = match (video, audio) {
            (Some(v), Some(a)) => v.min(a),
            (Some(v), None) => v,
            (None, Some(a)) => a,
            (None, None) => 0.0,
        };
        let network = match self.stream_ahead() {
            Some((secs, _)) => secs,
            None => self.http_ahead_secs(prefetch_bytes),
        };
        let total = decoded + network;
        if total.is_finite() {
            total
        } else {
            0.0
        }
    }

    /// Whether enough HTTP read-ahead is buffered to start the clock (see
    /// [`EngineConfig::start_lead_secs`]), called once the queues are ready.
    /// Always true for local sources, at the end of the stream, with the
    /// lead off, and once [`START_LEAD_MAX_WAIT`] has passed. After the
    /// network stopped playback [`STALL_REFILL`] applies.
    fn start_lead_ready(&mut self) -> bool {
        let (mut lead_secs, max_wait) = self.wanted_lead();
        if !self.rebuffering {
            lead_secs *= self.start_share();
        }
        // (What is read already came over the line as well.)
        let here = self.read_ahead_secs();
        let mut loaded = 1.0;
        let ready = self.eos
            || self.demux_eos
            || match &self.http_stats {
                None => self.stream_ahead().is_none_or(|(secs, loading)| {
                    let need = lead_secs - here;
                    loaded = secs / need.max(0.1);
                    // (A live stream may have no more yet.)
                    secs >= need || !loading
                }),
                Some(h) => {
                    let measured = self.measured_byte_rate();
                    match start_lead_bytes(
                        lead_secs - here,
                        measured,
                        h.content_length(),
                        self.duration,
                        h.stream_lead_capacity_bytes(),
                    ) {
                        None => true,
                        Some(need) => {
                            let s = h.stats();
                            let need = need.min(s.remaining_bytes).max(1);
                            loaded = s.prefetch_ahead_bytes as f64 / need as f64;
                            // (With all queues full nobody reads, and nobody else would ask for
                            // more. Where nothing can come a wait would bring nothing.)
                            loaded >= 1.0 || s.remaining_bytes == 0 || !h.load_on()
                        }
                    }
                }
            };
        if ready {
            self.lead_wait_since = None;
            return true;
        }
        let since = *self.lead_wait_since.get_or_insert_with(Instant::now);
        if since.elapsed() >= max_wait {
            self.lead_wait_since = None;
            return true;
        }
        if max_wait > START_LEAD_MAX_WAIT && since.elapsed() >= REFILL_SHOWN_AFTER {
            self.state.refill = Some(loaded);
        }
        false
    }

    /// Seconds of film that a stream has loaded beyond what was read of it,
    /// and whether more is on its way. `None` for a file.
    fn stream_ahead(&self) -> Option<(f64, bool)> {
        let read = self.last_video_read_pts.or(self.last_audio_read_pts);
        let read = read.unwrap_or_else(|| self.position());
        let read_ones = self
            .reserves
            .iter()
            .filter_map(|r| Some((r.loaded_to()?, r)));
        let (to, loading) = read_ones.fold((f64::INFINITY, false), |(least, any), (to, r)| {
            (to.min(least), any || r.is_loading())
        });
        to.is_finite().then(|| ((to - read).max(0.0), loading))
    }

    /// The media seconds to load ahead before the clock starts, and the
    /// longest wait for them.
    fn wanted_lead(&self) -> (f64, Duration) {
        let start = (self.start_lead_secs, START_LEAD_MAX_WAIT);
        if !self.rebuffering || self.start_lead_secs <= 0.0 {
            return start;
        }
        match self.stalls {
            0 => start,
            n => STALL_REFILL[n.min(STALL_REFILL.len()) - 1],
        }
    }

    /// [`lead_share`] of this line and this film.
    fn start_share(&mut self) -> f64 {
        let Some(h) = &self.http_stats else {
            return 1.0;
        };
        let rate = source_byte_rate(self.measured_byte_rate(), h.content_length(), self.duration);
        let Some(rate) = rate else {
            return 1.0;
        };
        h.film_takes(rate);
        let s = h.stats();
        let loaded = s.total_downloaded_bytes;
        lead_share(
            self.lead_line.speed(Instant::now(), loaded, s.line_bps),
            rate,
        )
    }

    /// Media seconds past the position that were read from the source already, for the start lead:
    /// packets a film's start has read, whether they are decoded or not, take from the read-ahead
    /// while they fill. The least of picture and sound. After a stop on the way, and in a live
    /// stream, only what a decoder that shows its pictures itself holds: there it is a reserve that
    /// is waited for.
    fn read_ahead_secs(&self) -> f64 {
        if self.rebuffering || self.duration <= 0.0 {
            return self.queued_ahead_secs();
        }
        let sounds = self.audio_out.is_some() && self.audio_dec.is_some() && !self.sound_is_mute();
        let pictures = self.video_dec.is_some().then_some(self.last_video_read_pts);
        let sound = sounds.then_some(self.last_audio_read_pts);
        let read = [pictures, sound].into_iter().flatten();
        let to = read.map(|to| to.unwrap_or(0.0)).reduce(f64::min);
        to.map_or(0.0, |to| (to - self.position()).max(0.0))
    }

    /// Media seconds of compressed pictures a decoder that shows them itself holds past the
    /// position; 0 for the others, whose few decoded pictures are no reserve.
    fn queued_ahead_secs(&self) -> f64 {
        if self.pictures_ahead().is_none() {
            return 0.0;
        }
        self.queue
            .back()
            .map_or(0.0, |last| (last.pts_secs() - self.position()).max(0.0))
    }

    /// Bytes of the packets read for each second of film, once enough of them were.
    fn measured_byte_rate(&self) -> Option<f64> {
        let known = self.stream_span_secs >= MIN_BYTE_RATE_SPAN_SECS && self.stream_bytes > 0;
        known.then_some(self.stream_bytes as f64 / self.stream_span_secs)
    }

    /// `prefetch_bytes` of HTTP read-ahead in media seconds at the
    /// stream's byte rate (0 until that is known).
    fn http_ahead_secs(&self, prefetch_bytes: u64) -> f64 {
        let length = self
            .http_stats
            .as_ref()
            .map_or(0, HttpStatsHandle::content_length);
        let measured = self.measured_byte_rate();
        let Some(byte_rate) =
            measured.and_then(|m| source_byte_rate(Some(m), length, self.duration))
        else {
            return 0.0;
        };
        let secs = prefetch_bytes as f64 / byte_rate;
        if secs.is_finite() {
            secs
        } else {
            0.0
        }
    }

    /// Decode one video packet. `true` when the decoder turned it away for
    /// now ([`is_would_block`]): the caller keeps it and offers it again
    /// after [`VIDEO_INPUT_RETRY`].
    fn decode_video(&mut self, packet: &Packet) -> bool {
        if self.video_dec.is_none() {
            return false;
        }
        if let Some(dovi) = self.dovi.as_mut() {
            // Before the decode: the packet's own picture may come out of
            // this very call.
            dovi.push_packet(packet);
        }
        // MPEG-TS has no configuration record: the first headers tell.
        if let Some(track) = self.video_track.as_ref().filter(|t| {
            tells_fields(&t.codec)
                && t.extra_data.is_empty()
                && self.interlace.is_none_or(|(id, _)| id != t.track_id)
        }) {
            self.interlace = interlace_hint_in_band(&track.codec, &packet.data)
                .map(|hint| (track.track_id, hint));
        }
        if self.prefer_dmabuf && self.fields_need_copies() {
            log::info!("the stream may hold fields: its pictures are copied, to be looked at");
            self.prefer_dmabuf = false;
        }
        let Some(dec) = self.video_dec.as_mut() else {
            return false;
        };
        let started = Instant::now();
        let result = decode_frames(dec.as_mut(), packet, self.prefer_dmabuf);
        if matches!(&result, Err(e) if is_would_block(e)) {
            // Not a decode: no timing sample, no error, nothing dropped.
            let held = dec.held_retry();
            self.video_held = held.is_some();
            let wait = held.or(dec.input_retry()).unwrap_or(VIDEO_INPUT_RETRY);
            self.video_input_retry_at = Some(Instant::now() + wait);
            return true;
        }
        self.video_input_retry_at = None;
        self.video_held = false;
        let silent = !matches!(&result, Ok(frames) if !frames.is_empty());
        // Before `enqueue`, which lifts the seek floor.
        let shown = self.shows_picture_at(packet.pts_secs);
        let decode_ms = started.elapsed().as_secs_f32() * 1000.0;
        self.diag.snap.spark_decode.push(decode_ms);
        match result {
            Ok(frames) => {
                self.trace_event(
                    TraceKind::Decode,
                    packet.pts_secs,
                    decode_ms,
                    frames.len() as f32,
                );
                self.initial_hwdec_failures = 0;
                if !frames.is_empty() {
                    self.mid_stream_hwdec_failures = 0;
                }
                // Before `enqueue`, which may reach a seek's target.
                let cpu_pictures = if self.using_hwdec {
                    frames
                        .iter()
                        .filter(|f| matches!(f, EngineFrame::Cpu(_)))
                        .count() as u32
                } else {
                    0
                };
                let watching = cpu_pictures > 0 && self.slow_hw_watching();
                self.enqueue(frames);
                if cpu_pictures > 0 {
                    self.note_hw_cpu_decode(decode_ms, cpu_pictures, watching);
                }
                let anew = self.video_dec.as_mut().is_some_and(|d| d.restarted());
                if anew && !self.demuxer.is_live() {
                    // A keyframe may be ten seconds away: back to the one
                    // before the picture that is on the screen.
                    let at = self.place();
                    log::info!("the decoder was opened again: going on from {at:.3} s");
                    self.seek_to(at);
                    return false;
                }
            }
            Err(e) => {
                self.trace_event(TraceKind::Decode, packet.pts_secs, decode_ms, -1.0);
                let d = &mut self.diag.snap;
                d.drops.decode_error += 1;
                if self.using_hwdec {
                    d.decoder.hw_faults = d.decoder.hw_faults.saturating_add(1);
                }
                if let PlayerError::HwDec(msg) = &e {
                    if !self.zc_allocation_tight && hwdec_allocation_failed(msg) {
                        // `wants_packet` stops decoding until the queue drains
                        // to the new depth, so no frame is lost.
                        log::warn!("hardware decode ran out of surface memory; queueing one frame");
                        self.zc_allocation_tight = true;
                    }
                }
                let fatal = self.note_initial_failure(&e);
                let stuck_hw = self.note_mid_stream_failure();
                // A kind of picture this decoder cannot take (field pictures
                // between frames, a new format): more of them follow, however
                // many it can decode in between.
                let unsupported = self.using_hwdec
                    && !self.unsupported_hw_kept
                    && matches!(&e, PlayerError::UnsupportedCodec(_));
                let dead_hw = self.using_hwdec
                    && matches!(&e, PlayerError::HwDec(msg) if hwdec_session_dead(msg));
                if self.using_hwdec
                    && matches!(&e, PlayerError::HwDec(msg) if msg.contains(AVD_BITSTREAM_LIMIT))
                {
                    log::warn!(
                        "HEVC picture over Apple AVD's 4 MiB bitstream limit; \
                         decoding this title in software"
                    );
                } else if stuck_hw {
                    log::warn!(
                        "{MAX_MID_STREAM_HWDEC_FAILURES} hardware decode errors in a row; \
                         decoding this title in software"
                    );
                }
                let message = format!("video decode at {:.3} s: {e}", packet.pts_secs);
                if self.state.decoded_frames == 0 {
                    // Before the first picture an `error` reads as "fall
                    // back to another player" to hosts: a recoverable error
                    // stays in the logs and diagnostics (`drops.decode_error`)
                    // and only giving up below reports it.
                    log::warn!("{message}");
                } else {
                    // Mid-stream: the next keyframe usually recovers.
                    self.record_warning(message.clone());
                }
                if (fatal || dead_hw || stuck_hw || unsupported) && self.using_hwdec {
                    let reason = if dead_hw || stuck_hw || !fatal {
                        FallbackReason::SessionDead
                    } else {
                        FallbackReason::InitialFailures
                    };
                    if self.switch_to_software(reason) {
                        // Done.
                    } else if fatal || dead_hw {
                        self.abandon_hardware(message);
                    } else {
                        // A live session with nothing to replace it: keep
                        // going (a keyframe may recover it), retry later.
                        self.mid_stream_hwdec_failures = 0;
                        self.unsupported_hw_kept |= unsupported;
                    }
                } else if fatal {
                    self.record_error(message);
                    self.abandon_video();
                }
            }
        }
        // (A software decoder may be as mute: with a format it only half knows. One that gave
        // pictures before may again.)
        let watched = self.using_hwdec || self.state.decoded_frames == 0;
        // (Those decode as they are fed, on every system.)
        let wait = if self.using_hwdec {
            HWDEC_SILENT_FOR
        } else {
            Duration::ZERO
        };
        if !silent {
            self.silent_hw.restart();
        } else if watched
            && self.video_dec.as_ref().is_some_and(|d| !d.refreshing())
            && self
                .silent_hw
                .on_silent_packet(packet.is_keyframe, shown, Instant::now(), wait)
        {
            self.replace_silent_decoder();
        }
        false
    }

    /// Whether the picture of a packet at `pts` is one to show: not before
    /// a seek's target, nor (while catching up) already late.
    fn shows_picture_at(&self, pts: f64) -> bool {
        let floor = match self.seek_floor {
            Some(floor) => floor,
            None if self.catch_up_floor => self.clock.current_time(),
            None => return true,
        };
        pts + SEEK_FLOOR_TOLERANCE_SECS >= floor
    }

    /// The decoder counts as stuck ([`SilentHwWatch`]): software takes over
    /// from hardware. With none to do so, playback that never showed a picture
    /// ends (the host tries something else); one that did goes on, as a
    /// later keyframe may bring the picture back. `true` unless it goes on.
    fn replace_silent_decoder(&mut self) -> bool {
        log::warn!(
            "no picture from the {} decoder in {} packets",
            if self.using_hwdec {
                "hardware"
            } else {
                "software"
            },
            self.silent_hw.packets
        );
        self.silent_hw.restart();
        let started = self.state.decoded_frames > 0;
        let reason = if started {
            FallbackReason::SessionDead
        } else {
            FallbackReason::InitialFailures
        };
        if self.using_hwdec && self.switch_to_software(reason) {
            return true;
        }
        if !started {
            let message = format!(
                "video decode at {:.3} s: the decoder gives no picture",
                self.position()
            );
            if self.using_hwdec {
                self.abandon_hardware(message);
            } else {
                self.record_error(message);
                self.abandon_video();
            }
        }
        !started
    }

    /// The hardware decoder failed for good and nothing replaces it.
    fn abandon_hardware(&mut self, message: String) {
        let at = self.position();
        let d = &mut self.diag.snap.decoder;
        d.fallback_reason = FallbackReason::NoSoftwareDecoder;
        d.fallback_at_secs = at;
        d.fallback_after_frames = self.state.decoded_frames;
        self.record_error(message);
        self.abandon_video();
    }

    /// Whether a decode error before the first picture means the hardware
    /// decoder is gone: a dead session (VA-API "internal decoding error")
    /// right away, or `MAX_INITIAL_HWDEC_FAILURES` errors in a row. Errors
    /// after a picture was decoded stay recoverable.
    fn note_initial_failure(&mut self, err: &PlayerError) -> bool {
        if self.state.decoded_frames > 0 {
            return false;
        }
        let dead = match err {
            PlayerError::HwDec(msg) => hwdec_session_dead(msg),
            // The decoder turned down the stream itself (a profile, bit
            // depth or size it cannot take, found in the bitstream): no
            // later packet decodes either.
            PlayerError::UnsupportedCodec(_) => true,
            // Damaged packets come and go; as many in a row as this are the
            // decoder's fault (see `silent_hw`, which counts them).
            _ => return false,
        };
        self.initial_hwdec_failures += 1;
        self.diag.snap.decoder.initial_hw_failures = self.initial_hwdec_failures;
        dead || self.initial_hwdec_failures >= MAX_INITIAL_HWDEC_FAILURES
    }

    /// Normal playback, where late pictures mean the decoder falls behind:
    /// the hardware decoder in use, playing at 1x past the first picture
    /// of a start or seek, with no pause, buffering, reconnect, preroll,
    /// paused preview or frame step under way.
    fn slow_hw_watching(&self) -> bool {
        self.using_hwdec
            && !self.paused
            && !self.buffering
            && !self.rebuffering
            && self.reconnect.is_none()
            && self.seek_floor.is_none()
            && !self.preview_pending
            && !self.step_pending
            && self.last_delivered_pts.is_some()
            && (self.clock.speed() - 1.0).abs() <= 0.01
    }

    /// The time per picture at 1x: the stream's rate, or packet durations
    /// while it is unknown (0 when neither is known).
    fn frame_budget_ms(&self) -> f32 {
        // The stream's rate first: packet durations are rounded to the
        // container's timescale (41/42 ms at 1 ms), so their median is not
        // the content rate; they only stand in while the rate is unknown.
        match self
            .video_track
            .as_ref()
            .filter(|t| t.fps.is_finite() && t.fps > 0.0)
        {
            Some(t) => (1000.0 / t.fps) as f32,
            None => self.diag.frame_ms.median().max(0.0),
        }
    }

    /// A hardware decode handed out `pictures` CPU pictures in `decode_ms`
    /// (`watching`: [`Self::slow_hw_watching`] before they were queued).
    /// Once [`SlowHwWatch`] finds the decoder cannot keep up, switch to
    /// software at the current position, once. Without a software decoder
    /// the hardware one stays, not retried and not an error.
    fn note_hw_cpu_decode(&mut self, decode_ms: f32, pictures: u32, watching: bool) {
        let budget_ms = self.frame_budget_ms();
        if !self
            .slow_hw
            .on_decode(decode_ms, pictures, budget_ms, watching)
        {
            return;
        }
        let w = self.slow_hw;
        self.slow_hw.disable();
        log::warn!(
            "hardware decoding with CPU copy-out cannot keep up: {} of {} decodes over {:.0} ms \
             per picture ({:.1} ms frames), {} late pictures dropped; trying software decoding",
            w.slow,
            w.decodes,
            budget_ms * SLOW_HW_DECODE_FACTOR,
            budget_ms,
            w.late_drops
        );
        if !self.switch_to_software(FallbackReason::HwReadbackTooSlow) {
            log::warn!("no software decoder to take over; staying on the hardware decoder");
        }
    }

    /// Whether hardware decode errors after the first picture went on for
    /// `MAX_MID_STREAM_HWDEC_FAILURES` packets in a row without a picture:
    /// the session is wedged, playback would stay frozen.
    fn note_mid_stream_failure(&mut self) -> bool {
        if !self.using_hwdec || self.state.decoded_frames == 0 {
            return false;
        }
        self.mid_stream_hwdec_failures += 1;
        self.mid_stream_hwdec_failures >= MAX_MID_STREAM_HWDEC_FAILURES
    }

    /// Replace a failing VA-API decoder with the software one for the same
    /// track and resume from the nearest keyframe at the current position.
    /// `false` when there is no hardware decoder to replace or no software
    /// decoder opens.
    fn switch_to_software(&mut self, reason: FallbackReason) -> bool {
        if !self.using_hwdec {
            return false;
        }
        let Some(track) = self.video_track.clone() else {
            return false;
        };
        if software_decode_hopeless(crate::decoders::WEAK_PROCESSOR, &track) {
            log::warn!(
                "not switching {}x{} video to software decoding (far too slow on this CPU)",
                track.width,
                track.height
            );
            return false;
        }
        let sw_dec = match (self.sw_open)(&track) {
            Ok(dec) => dec,
            Err(e) => {
                log::warn!("no software decoder to replace the hardware decoder: {e}");
                return false;
            }
        };
        log::info!(
            "switching from the hardware decoder to software decoder {} ({})",
            sw_dec.name(),
            reason.as_str()
        );
        self.state.hwdec = sw_dec.name().to_owned();
        self.video_dec = Some(sw_dec);
        self.using_hwdec = false;
        self.prefer_dmabuf = false;
        self.zc_allocation_tight = false;
        self.last_zc_format = None;
        self.initial_hwdec_failures = 0;
        self.mid_stream_hwdec_failures = 0;
        self.slow_hw.disable();
        self.fatal = false;
        self.state.zero_copy_active = false;
        if reason != FallbackReason::HwReadbackTooSlow {
            // The error was the hardware decoder's (a slow one made none).
            self.state.error = None;
            self.state.warning = None;
        }
        let at = self.position();
        // Hardware pictures still queued may reference the dead session.
        let mut flushed = (self.queue.len() + self.pending_video.len()) as u64;
        self.queue.clear();
        self.pending_video.clear();
        self.video_input_retry_at = None;
        self.floor_holdback = None;
        while self.frame_drain.try_recv().is_ok() {
            flushed += 1;
        }
        let d = &mut self.diag.snap;
        d.drops.fallback_flush += flushed;
        d.decoder.fallback_reason = reason;
        d.decoder.fallback_at_secs = at;
        d.decoder.fallback_after_frames = self.state.decoded_frames;
        let code = match reason {
            FallbackReason::None => 0.0,
            FallbackReason::SessionDead => 1.0,
            FallbackReason::InitialFailures => 2.0,
            FallbackReason::NoSoftwareDecoder => 3.0,
            FallbackReason::HwReadbackTooSlow => 4.0,
        };
        self.trace_event(TraceKind::HwFallback, at, code, flushed as f32);
        self.seek_to(at);
        self.dirty = true;
        true
    }

    /// Stop feeding a dead hardware decoder (a broken session can wedge the
    /// kernel driver) and end the engine, so the host falls back right away.
    fn abandon_video(&mut self) {
        log::warn!("video decoder failed before the first picture; stopping");
        self.video_dec = None;
        self.queue.clear();
        self.pending_video.clear();
        self.fatal = true;
        self.state.loaded = false;
        self.dirty = true;
    }

    /// The demuxer is done and every pending packet is decoded: flush the
    /// decoder's delayed pictures.
    fn on_eos(&mut self) {
        self.demux_eos = true;
        self.eos = true;
        if let Some(dec) = self.video_dec.as_mut() {
            match flush_frames(dec.as_mut(), self.prefer_dmabuf) {
                Ok(frames) => {
                    if !frames.is_empty() {
                        self.silent_hw.restart();
                    }
                    self.enqueue(frames);
                }
                Err(e) => self.record_warning(format!("flushing video decoder: {e}")),
            }
        }
        let watched = self.using_hwdec || self.state.decoded_frames == 0;
        if watched && self.silent_hw.silent_long_enough() && self.replace_silent_decoder() {
            // Software plays it from here, or playback stopped.
            return;
        }
        self.seek_preview = None;
        self.sound_floor = None;
        // A seek past the last picture: show the last one there is.
        if let Some(floor) = self.seek_floor.take() {
            self.back_step = false;
            self.clear_decoder_seek_floor();
            let last = self
                .last_video_read_pts
                .filter(|_| self.video_dec.is_some());
            let held = self.floor_holdback.take();
            let before = |t: f64, than: f64| t + SEEK_FLOOR_TOLERANCE_SECS < than;
            let missed = last.filter(|t| {
                let held = held.as_ref().map(EngineFrame::pts_secs);
                before(*t, floor) && held.is_none_or(|h| before(h, *t))
            });
            if let Some(last) = missed {
                // The decoder gave out nothing from before the target (once
                // it was told of it): once more, to that picture.
                let over = (self.newest_read()).is_none_or(|t| !before(floor, t));
                if self.seek_to(last) {
                    self.to_the_end = over.then_some(floor);
                }
                return;
            }
            self.queue.extend(held);
        }
        if self.queue.is_empty() {
            self.preview_pending = false;
            self.step_pending = false;
        }
        self.dirty = true;
    }

    fn play_audio_packet(&mut self, packet: &Packet) {
        let current = self
            .audio_index
            .and_then(|i| self.audio_tracks.get(i))
            .map(|t| t.track_id);
        if current.is_some_and(|id| id != packet.track_id) {
            // Read ahead of a track switch.
            return;
        }
        if let Some(out) = self.audio_out.as_ref().filter(|o| o.takes_packets()) {
            out.push_packet(packet);
        }
        if skip_pre_floor_audio(packet.pts_secs, self.sound_floor) {
            // Would be decoded only to be thrown away below the floor.
            return;
        }
        let (Some(dec), Some(out)) = (self.audio_dec.as_mut(), self.audio_out.as_ref()) else {
            return;
        };
        let frames = match dec.decode(packet) {
            Ok(frames) => {
                self.audio_decode_errors = 0;
                if frames.is_empty() {
                    self.mute_since.get_or_insert(packet.pts_secs);
                } else {
                    self.mute_since = None;
                }
                frames
            }
            Err(e) => {
                log::warn!("audio decode at {:.3} s: {e}", packet.pts_secs);
                self.mute_since.get_or_insert(packet.pts_secs);
                self.audio_decode_errors += 1;
                if self.audio_decode_errors == MAX_AUDIO_DECODE_ERRORS {
                    self.record_audio_error(format!("audio keeps failing to decode: {e}"));
                }
                return;
            }
        };
        let mute = self.mute_since.map_or(0.0, |from| packet.pts_secs - from);
        let dead = dec.failing_secs().max(mute) >= DEAD_AUDIO_SECS;
        let dead = dead.then(|| dec.codec().clone());
        let mut output_error = None;
        let mut reached_floor = false;
        let from = self.pictures_begin();
        for frame in frames {
            if let Some(floor) = self.sound_floor {
                let ch = usize::from(frame.channels.max(1));
                let len = (frame.samples.len() / ch) as f64 / f64::from(frame.sample_rate.max(1));
                if frame.pts_secs + len < floor {
                    continue;
                }
                reached_floor = true;
            }
            let due = |picture: f64| picture - self.audio_delay;
            if let Some(from) = from.filter(|&t| frame.pts_secs > due(t) + LATE_SOUND_SECS) {
                // The clock follows the sound: a track that begins later than
                // the picture (or is set to be heard later) would take it there
                // at once.
                out.begin_at(from, frame.pts_secs);
            }
            if let Err(e) = out.push_frame(&frame) {
                log::warn!("audio output: {e}");
                output_error = Some(e);
            }
        }
        if reached_floor {
            self.sound_floor = None;
            if self.video_dec.is_none() {
                // Without pictures the seek target is reached by the audio: the
                // floor goes, or a later stall would never rebuffer.
                self.seek_floor = None;
            }
        }
        if let Some(e) = output_error {
            if self.state.audio_error.is_none() {
                self.record_audio_error(format!("audio output: {e}"));
            }
        }
        if let Some(codec) = dead.filter(|_| self.state.audio_error.is_none()) {
            self.record_audio_error(format!(
                "nothing in the {codec:?} audio track can be decoded"
            ));
        }
    }

    /// Where the picture is, or will be once there is one: what the sound that
    /// begins now belongs to. `None` without pictures.
    fn pictures_begin(&self) -> Option<f64> {
        self.video_dec.as_ref()?;
        let queued = self.queue.front().map(EngineFrame::pts_secs);
        let pending = self.pending_video.front().map(|p| p.pts_secs);
        let first = self.seek_floor.or(self.last_delivered_pts);
        let first = first.or(queued).or(pending)?;
        Some(self.position().max(first))
    }

    fn enqueue(&mut self, frames: Vec<EngineFrame>) {
        for mut frame in frames {
            if let Some(track) = &self.video_track {
                apply_track_fallback(&mut frame, track);
            }
            if let Some(dovi) = self.dovi.as_mut() {
                attach_dovi(&mut frame, dovi);
            }
            self.state.decoded_frames += 1;
            self.note_picture(&frame);
            if let Some(floor) = self.seek_floor {
                // Frames before the seek target only rebuild references.
                if frame.pts_secs() + SEEK_FLOOR_TOLERANCE_SECS < floor {
                    if let Some(jump) = self.seek_preview.take() {
                        if let Some(dec) = self.video_dec.as_mut() {
                            dec.set_seek_floor(Some(floor));
                        }
                        let gap = floor - frame.pts_secs();
                        // Clearly nearer to the target than what is on screen.
                        if gap >= SEEK_PREVIEW_MIN_GAP_SECS && gap * 2.0 <= jump {
                            self.preview_seek(frame);
                            continue;
                        }
                    }
                    if self.zc_allocation_tight && matches!(frame, EngineFrame::ZeroCopy(_)) {
                        // Surfaces are short: holding one back could leave
                        // the decoder none for the pictures still to come.
                        self.diag.snap.drops.preroll_discarded += 1;
                        if self.floor_holdback.take().is_some() {
                            self.diag.snap.drops.preroll_discarded += 1;
                        }
                        continue;
                    }
                    if self.floor_holdback.replace(frame).is_some() {
                        self.diag.snap.drops.preroll_discarded += 1;
                    }
                    continue;
                }
                self.seek_floor = None;
                self.seek_preview = None;
                let held = self.floor_holdback.take();
                if std::mem::take(&mut self.back_step) {
                    // A step backward shows the last picture before the
                    // one that was on screen (this frame comes after it).
                    if let Some(previous) = held {
                        self.queue.push_back(previous);
                    }
                } else if held.is_some() {
                    self.diag.snap.drops.preroll_discarded += 1;
                }
                self.clear_decoder_seek_floor();
            }
            self.queue.push_back(frame);
        }
    }

    /// Shows the first picture a long jump comes by (the keyframe before the
    /// target) while the ones up to the target are decoded, which takes a
    /// second or more in a film with few keyframes. The clock stands at the
    /// target and nothing else takes notice: the target's own picture is
    /// still the first one shown there.
    fn preview_seek(&mut self, frame: EngineFrame) {
        if self.capture_armed || !self.pending_captures.is_empty() {
            // A capture wants the picture at the target.
            self.diag.snap.drops.preroll_discarded += 1;
            return;
        }
        let seek_at = self.diag.seek_at.take();
        self.diag.deliver_late_ms = 0.0;
        self.deliver(frame);
        self.last_delivered_pts = None;
        self.diag.last_deliver = None;
        self.diag.seek_at = seek_at;
    }

    /// The seek target is reached: the decoder shows every picture again.
    fn clear_decoder_seek_floor(&mut self) {
        if let Some(dec) = self.video_dec.as_mut() {
            dec.set_seek_floor(None);
        }
    }

    /// Track the picture format in the state.
    fn note_picture(&mut self, frame: &EngineFrame) {
        match frame {
            EngineFrame::ZeroCopy(zf) => {
                self.last_zc_format = Some((
                    zf.dmabuf.width.max(zf.display_width),
                    zf.dmabuf.height.max(zf.display_height),
                    zf.format,
                ));
            }
            EngineFrame::Cpu(f) => self.last_cpu_frame_bytes = cpu_frame_bytes(f),
        }
        let (range, hdr, sar, turn) = match frame {
            EngineFrame::Cpu(f) => (f.color_range, f.hdr_metadata, f.sar, f.rotation_deg),
            EngineFrame::ZeroCopy(f) => (f.color_range, f.hdr_metadata, f.sar, f.rotation_deg),
        };
        let aspect = shown_aspect(frame.width(), frame.height(), sar, turn);
        let nits = |v: Option<f32>| {
            v.filter(|v| v.is_finite() && *v > 0.0)
                .map_or(0, |v| v as u32)
        };
        self.diag.snap.source = crate::diag::SourceColor {
            bit_depth: if frame.format() == PixelFormat::P010 {
                10
            } else {
                8
            },
            full_range: range == crate::ColorRange::Full,
            primaries: frame.color_space(),
            transfer: frame.transfer(),
            max_cll: hdr.max_cll.unwrap_or(0),
            max_fall: hdr.max_fall.unwrap_or(0),
            mastering_max_nits: nits(hdr.mastering_max_luminance),
            dolby_vision: frame.color_space() == ColorSpace::DolbyVisionIpt
                || self
                    .video_track
                    .as_ref()
                    .is_some_and(|t| t.dolby_vision_profile.is_some()),
        };
        let st = &mut self.state;
        let format = pixel_format_label(frame.format());
        if st.width != frame.width()
            || st.height != frame.height()
            || st.display_aspect != aspect
            || st.pixel_format != format
            || st.transfer != frame.transfer()
            || st.color_space != frame.color_space()
        {
            st.width = frame.width();
            st.height = frame.height();
            st.display_aspect = aspect;
            st.pixel_format = format.to_string();
            st.transfer = frame.transfer();
            st.color_space = frame.color_space();
            self.dirty = true;
        }
    }

    // -- presentation -------------------------------------------------------

    /// Hands due frames to the host and drops late ones. Returns how long
    /// until the head frame is due.
    fn present_due(&mut self) -> Duration {
        let mut wait = IDLE_SLICE;
        while let Some(front_pts) = self.queue.front().map(EngineFrame::pts_secs) {
            self.follow_pts_jump(front_pts);
            // The first one of a start or a seek is shown while the rest still loads.
            let first = self.buffering
                && self.seek_floor.is_none()
                && self.last_delivered_pts.is_none()
                && self.pictures_ahead().is_none();
            let (action, ahead) = if self.preview_pending || first {
                (SyncAction::PresentNow, None)
            } else {
                let (action, ahead) = self.sync.evaluate_with_lateness(front_pts);
                (action, Some(ahead))
            };
            // A picture handed over ahead of its time (a present lead) is
            // not late.
            let late_ms = ahead.map_or(0.0, |a| (-a * 1000.0).max(0.0) as f32);
            match action {
                SyncAction::PresentNow => {
                    if ahead.is_some() {
                        self.diag.snap.spark_late.push(late_ms);
                    }
                    // On time again: the decoder shows every picture again.
                    self.late_drop_streak = 0;
                    self.clear_catch_up_floor();
                    self.diag.deliver_late_ms = late_ms;
                    if let Some(frame) = self.queue.pop_front() {
                        self.preview_pending = false;
                        if self.step_pending {
                            // A frame step: the position moves to the picture.
                            self.step_pending = false;
                            self.clock.set_time(frame.pts_secs());
                            self.dirty = true;
                        }
                        self.deliver(frame);
                    }
                }
                SyncAction::Drop if self.last_delivered_pts.is_none() => {
                    // Nothing shown since the start or seek yet: a decoder
                    // with a deep output delay (MediaCodec `output.delay`)
                    // or a slow first decode hands its first pictures over
                    // late, and dropping them all would leave the screen
                    // black while the clock runs on. Show this one.
                    self.diag.deliver_late_ms = late_ms;
                    if let Some(frame) = self.queue.pop_front() {
                        self.preview_pending = false;
                        self.deliver(frame);
                    }
                }
                SyncAction::Drop
                    if (self.shown_at).is_some_and(|at| at.elapsed() >= LATE_PICTURE_EVERY) =>
                {
                    // Behind for so long that nothing is on time any more: the film can still be
                    // followed by a picture now and then. (The decoder goes on catching up.)
                    self.diag.deliver_late_ms = late_ms;
                    if let Some(frame) = self.queue.pop_front() {
                        self.deliver(frame);
                        self.note_late_drop();
                        if self.slow_hw.enabled {
                            let watching = self.slow_hw_watching();
                            self.slow_hw.on_late_drop(watching);
                        }
                    }
                }
                SyncAction::Drop => {
                    if let Some(frame) = self.queue.pop_front() {
                        log::trace!("dropped late frame at {:.3} s", frame.pts_secs());
                        self.state.dropped_frames += 1;
                        self.diag.snap.drops.late_sync += 1;
                        self.trace_event(TraceKind::DropLate, frame.pts_secs(), late_ms, 0.0);
                        self.note_late_drop();
                        if self.slow_hw.enabled {
                            let watching = self.slow_hw_watching();
                            self.slow_hw.on_late_drop(watching);
                        }
                    }
                }
                SyncAction::Wait(d) => {
                    wait = d;
                    break;
                }
            }
        }
        wait
    }

    /// Video-only playback whose next picture at `pts` is far from both the
    /// clock and the picture shown before it: the timestamps jumped (a TS
    /// wrap, an HLS discontinuity), so the clock follows them rather than
    /// drop every picture as late (or wait for ever on an early one). With
    /// audio, the audio device drives the clock instead.
    fn follow_pts_jump(&mut self, pts: f64) {
        if self.audio_out.is_some() || self.preview_pending || self.clock_frozen() {
            return;
        }
        let Some(last) = self.last_delivered_pts else {
            return;
        };
        let now = self.clock.current_time();
        if pts_jumped(pts, last, now, self.duration) {
            log::info!(
                "video timestamps jumped by {:.3} s; following them",
                pts - last
            );
            self.clock.set_time(pts);
            self.dirty = true;
        }
    }

    /// A late picture was dropped. From [`CATCH_UP_DROP_STREAK`] in a row
    /// (and with no seek floor of its own) the decoder gets a catch-up skip
    /// floor just ahead of the clock, so it skips the output work (plane
    /// packing, copies) on pictures that would be dropped as late too.
    fn note_late_drop(&mut self) {
        self.late_drop_streak = self.late_drop_streak.saturating_add(1);
        if self.late_drop_streak < CATCH_UP_DROP_STREAK || self.seek_floor.is_some() {
            return;
        }
        let floor = self.clock.current_time() + CATCH_UP_FLOOR_LEAD_SECS;
        let late = CATCH_UP_SHOWN_LATE_SECS * self.clock.speed().max(1.0);
        if let Some(dec) = self.video_dec.as_mut() {
            if floor.is_finite() {
                // (A decoder that keeps pictures from before a seek's target
                // must not do so here.)
                let margin = (dec.seek_floor_margin() - late).max(0.0);
                dec.set_seek_floor(Some(floor + margin));
                self.catch_up_floor = true;
            }
        }
    }

    /// Lifts a catch-up skip floor (never a seek's floor).
    fn clear_catch_up_floor(&mut self) {
        if !std::mem::take(&mut self.catch_up_floor) || self.seek_floor.is_some() {
            return;
        }
        self.clear_decoder_seek_floor();
    }

    /// Drops captures whose host stopped waiting ([`CAPTURE_TIMEOUT`]), so
    /// they neither pile up nor keep every picture being copied.
    fn expire_captures(&mut self) {
        if self.pending_captures.len() != self.capture_stamps.len() {
            // Answered since (captures are answered all at once).
            let now = Instant::now();
            self.capture_stamps = VecDeque::from(vec![now; self.pending_captures.len()]);
        }
        let mut expired = 0;
        while self
            .capture_stamps
            .front()
            .is_some_and(|at| at.elapsed() >= CAPTURE_TIMEOUT)
        {
            self.capture_stamps.pop_front();
            expired += 1;
        }
        if expired > 0 {
            self.pending_captures.drain(..expired);
            if self.pending_captures.is_empty() {
                self.capture_armed = false;
            }
        }
    }

    /// Paused by the host on a picture that was not copied (it was shown
    /// during playback, before any capture): answer waiting captures with
    /// the next queued picture, the closest one still at hand. Waiting
    /// captures otherwise get the next picture shown.
    fn settle_paused_captures(&mut self) {
        if self.pending_captures.is_empty() || !self.paused || self.preview_pending {
            return;
        }
        let Some(EngineFrame::Cpu(next)) = self.queue.front() else {
            return;
        };
        for reply in self.pending_captures.drain(..) {
            let _ = reply.0.try_send(Some(next.clone()));
        }
        // Answered: stop copying pictures (while playing) until the next
        // capture.
        self.capture_armed = false;
    }

    /// Paused on an uncopied picture with nothing queued to answer a
    /// waiting capture: decode the picture on screen again (the paused
    /// preview path, as a backward step does) so the armed capture copies
    /// it. Pictures are not copied while paused, so a capture costs one
    /// re-decode instead of every scrubbed picture costing a copy.
    fn reshow_for_paused_capture(&mut self) {
        if self.pending_captures.is_empty()
            || !self.paused
            || self.preview_pending
            || !self.queue.is_empty()
            || self.video_dec.is_none()
        {
            return;
        }
        let Some(pts) = self.last_delivered_pts else {
            return;
        };
        if self.seek_to(pts) {
            self.preview_pending = true;
            self.dirty = true;
        }
    }

    /// Whether pictures must come as copies: only there can the comb meter
    /// look at them and the filter work, which a stream that may hold fields
    /// needs (1080i is cheap to copy). Not where a television takes the
    /// lines out itself.
    fn fields_need_copies(&mut self) -> bool {
        self.deinterlace == DeinterlaceMode::Auto
            && self.video_dec.as_ref().is_some_and(|d| !d.deinterlaces())
            && self.deinterlace_order().is_some()
    }

    /// The field order to deinterlace with now, `None` to leave pictures
    /// as they are: the stream's own order when it is known interlaced,
    /// top field first when forced on a stream that does not say, nothing
    /// for [`DeinterlaceMode::Auto`] on a progressive or unknown stream
    /// (`deliver` then asks each picture as well).
    fn deinterlace_order(&mut self) -> Option<FieldOrder> {
        if self.deinterlace == DeinterlaceMode::Off {
            return None;
        }
        let hint = match (&self.interlace, &self.video_track) {
            (Some((id, hint)), Some(track)) if *id == track.track_id => *hint,
            // Not told yet, see `decode_video`.
            (_, Some(track)) if track.extra_data.is_empty() => None,
            (_, Some(track)) => {
                let hint = interlace_hint(track);
                self.interlace = Some((track.track_id, hint));
                hint
            }
            (_, None) => None,
        };
        match self.deinterlace {
            DeinterlaceMode::Auto => hint,
            _ => Some(hint.unwrap_or_default()),
        }
    }

    fn deliver(&mut self, frame: EngineFrame) {
        let order = self.deinterlace_order();
        let auto = self.deinterlace == DeinterlaceMode::Auto;
        let frame = match (frame, order) {
            // Filtered in the picture's own planes: no copy.
            (EngineFrame::Cpu(mut f), Some(order)) => {
                if !auto || self.comb.interlaced(&f) {
                    deinterlace_in_place(&mut f, self.deinterlace, order);
                }
                EngineFrame::Cpu(f)
            }
            // The renderer rebuilds the fields on the GPU, at field rate. A
            // picture there cannot be measured, and a film in an interlaced
            // stream would lose half its detail: never by itself (see
            // `fields_need_copies`).
            (EngineFrame::ZeroCopy(mut zf), order) => {
                zf.deinterlace = order.filter(|_| !auto);
                EngineFrame::ZeroCopy(zf)
            }
            (other, None) => other,
        };
        if let EngineFrame::ZeroCopy(zf) = &frame {
            // From here the frame belongs to the display side; the decoder
            // may briefly wait for its surface rather than allocate a new one.
            zf.mark_delivered();
        }
        self.shown_at = Some(Instant::now());
        self.last_delivered_pts = Some(frame.pts_secs());
        self.on_screen_pts = self.last_delivered_pts;
        // (With the floor still up it is one on the way there.)
        if self.seek_floor.is_none() && self.state.seeks_shown != self.seeks {
            self.state.seeks_shown = self.seeks;
            self.dirty = true;
        }
        match &frame {
            EngineFrame::Cpu(f) => {
                // Held once ended so a capture there answers at once. Not
                // while paused: scrubbing shows a picture per seek and a
                // copy each (12-25 MB at 4K) would be wasted; a capture
                // there re-shows the picture instead (see
                // `reshow_for_paused_capture`). Not while merely buffering
                // either: a capture then gets the next picture shown.
                let hold = self.ended;
                if self.capture_armed || hold || !self.pending_captures.is_empty() {
                    copy_frame_into(&mut self.last_cpu_frame, f);
                    self.last_cpu_missed = false;
                    for reply in self.pending_captures.drain(..) {
                        let _ = reply.0.try_send(self.last_cpu_frame.clone());
                    }
                    // Every waiting capture is answered: a one-off
                    // screenshot must not leave a ~25 MB copy per 4K
                    // picture switched on for the rest of the title.
                    self.capture_armed = false;
                } else {
                    // Playing with nobody capturing: no copy (and no stale
                    // one kept around).
                    self.last_cpu_frame = None;
                    self.last_cpu_missed = true;
                }
            }
            EngineFrame::ZeroCopy(_) => {
                self.last_cpu_frame = None;
                self.last_cpu_missed = false;
                for reply in self.pending_captures.drain(..) {
                    let _ = reply.0.try_send(None);
                }
                self.capture_armed = false;
            }
        }
        self.subtitle_tick = true;
        let zero_copy = frame.is_zero_copy();
        if self.state.zero_copy_active != zero_copy {
            self.state.zero_copy_active = zero_copy;
            self.dirty = true;
        }
        let pts = frame.pts_secs();
        let now = Instant::now();
        let interval_ms = match self.diag.last_deliver.replace(now) {
            Some(prev) => {
                let ms = now.saturating_duration_since(prev).as_secs_f32() * 1000.0;
                self.diag.snap.spark_deliver.push(ms);
                ms
            }
            None => 0.0,
        };
        let rebuffer = &mut self.diag.snap.rebuffer;
        if rebuffer.startup_ms.is_none() {
            rebuffer.startup_ms = Some(ms_u32(now.saturating_duration_since(self.diag.started)));
        }
        if let Some(at) = self.diag.seek_at.take() {
            rebuffer.last_seek_ms = Some(ms_u32(now.saturating_duration_since(at)));
        }
        let discarded = send_newest(&self.frame_tx, &self.frame_drain, frame);
        self.state.dropped_frames += discarded;
        if discarded > 0 {
            self.diag.snap.drops.host_overflow += discarded;
            self.trace_event(TraceKind::DropOverflow, pts, discarded as f32, 0.0);
        }
        self.trace_event(
            TraceKind::Deliver,
            pts,
            interval_ms,
            self.diag.deliver_late_ms,
        );
    }

    fn check_ab_loop(&mut self) {
        let Some((start, end)) = self.ab_loop else {
            return;
        };
        if self.paused || self.buffering {
            return;
        }
        if self.place() >= end && !self.seek_to(start) {
            self.ab_loop = None;
            self.dirty = true;
        }
    }

    /// The decoder still holds pictures from the end-of-stream flush (and
    /// they were not given up on).
    fn decoder_output_pending(&self) -> bool {
        !self.eos_flush_given_up
            && self
                .video_dec
                .as_ref()
                .is_some_and(|d| d.has_pending_output())
    }

    fn check_ended(&mut self) {
        // (Paused, nothing is read once there is a picture. Nothing followed
        // it the first time.)
        let there = self.paused && !self.preview_pending && self.queue.is_empty();
        if let Some(end) = self.to_the_end.take_if(|_| there) {
            self.demux_eos = true;
            self.eos = true;
            self.clock.set_time(end);
        }
        if self.ended || self.halted || !self.eos || !self.queue.is_empty() {
            return;
        }
        if self.decoder_output_pending() {
            // The decoder's last pictures come in another flush batch.
            return;
        }
        if let (Some(out), Some(_)) = (&self.audio_out, &self.audio_dec) {
            // (With no device left to take it, what is queued is over once the clock is past it.)
            let over = (self.newest_read()).is_some_and(|t| self.clock.current_time() > t + 1.0);
            if out.unheard_secs() > AUDIO_DRAINED_SECS && !over {
                self.drained_since = None;
                return;
            }
            // The device has it all, and still plays the last of it.
            let since = *self.drained_since.get_or_insert_with(Instant::now);
            let way = Duration::try_from_secs_f64(self.clock.output_latency_secs());
            let way = way.unwrap_or_default().min(MAX_LAST_SOUND);
            if !over && !self.clock_frozen() && since.elapsed() < way {
                return;
            }
        }
        if let Some(at) = self.breaks_off().filter(|_| !self.cut_short) {
            let all = self.duration;
            self.record_error(format!("the file breaks off at {at:.0} s of {all:.0}"));
            self.cut_short = true;
        }
        if self.cut_short {
            // Not the end: hosts must find the place where it broke off.
            log::debug!("the stream broke off here");
            self.halted = true;
            self.apply_clock();
            self.dirty = true;
            return;
        }
        if self.video_dec.is_none()
            && self.audio_out.is_none()
            && self.clock.current_time() < self.duration
        {
            // Nothing audible or visible: let the clock reach the end.
            return;
        }
        if let Some((start, _)) = self.ab_loop {
            log::debug!("ab loop reached end of stream; seeking to {start:.3} s");
            if self.seek_to(start) {
                return;
            }
            self.ab_loop = None;
        }
        log::debug!("playback ended");
        self.ended = true;
        self.apply_clock();
        self.dirty = true;
    }

    /// The newest time read since the last seek.
    fn newest_read(&self) -> Option<f64> {
        let read = [self.last_video_read_pts, self.last_audio_read_pts];
        read.into_iter().flatten().reduce(f64::max)
    }

    /// Where the file stops, if that is far short of the length it says it has: the rest of it is
    /// missing, and that is not the end of the film.
    fn breaks_off(&self) -> Option<f64> {
        let read = self.newest_read()?;
        let missing = self.duration - read;
        let far = BREAKS_OFF_SECS.max(self.duration * BREAKS_OFF_SHARE);
        (self.duration > 0.0 && missing > far && !self.demuxer.is_live()).then_some(read)
    }

    // -- state ----------------------------------------------------------------

    /// Playback cannot go on: the fatal `error` (hosts give up on the
    /// source, or fall back to another one before the first picture).
    fn record_error(&mut self, message: String) {
        log::warn!("{message}");
        self.state.error = Some(message);
        self.dirty = true;
    }

    /// Something went wrong but playback carries on: the `warning` only,
    /// never the fatal `error`.
    fn record_warning(&mut self, message: String) {
        log::warn!("{message}");
        self.state.warning = Some(message);
        self.dirty = true;
    }

    /// Audio will not be heard: tell the host in `audio_error` only.
    /// Playback carries on video-only, so this is never the fatal `error`
    /// (hosts treat an `error` before the first frame as "fall back").
    fn record_audio_error(&mut self, message: String) {
        log::warn!("{message}");
        self.state.audio_error = Some(message);
        self.dirty = true;
    }

    /// Brings the on-screen subtitle fields (text, styled runs, regions,
    /// PGS picture) up to date for `position`; marks the state dirty when
    /// they changed.
    fn refresh_subtitles(&mut self, position: f64) {
        self.subtitle_tick = false;
        self.next_subtitle_check = Instant::now() + SUBTITLE_REFRESH_INTERVAL;
        self.say_until(position);
        self.streamed_subs.trim_bitmap_cache(position);
        let others = [
            self.external_subs.as_mut(),
            self.again.as_mut().map(|a| &mut a.subs),
        ];
        for subs in others.into_iter().flatten() {
            subs.trim_bitmap_cache(position);
        }
        // Text cues: one scan, and none at all (no allocation either) while
        // the clock stays inside the window the last scan found.
        let text_current = self
            .subtitle_text_window
            .is_some_and(|(from, until)| position >= from && position < until);
        if !text_current {
            let (text, regions, next) = self.active_subtitle_all(position);
            self.subtitle_text_window = position
                .is_finite()
                .then(|| (position, next.unwrap_or(f64::INFINITY)));
            let st = &mut self.state;
            if st.subtitle_text != text {
                st.subtitle_text = text;
                self.dirty = true;
            }
            if st.subtitle_regions != regions {
                st.subtitle_regions = regions;
                self.dirty = true;
            }
        }
        // Bitmap timelines (PGS, VobSub) are their own: a lookup, no copy.
        let bitmap_id = self.active_subtitle_bitmap(position).map_or(0, |b| b.id);
        if bitmap_id != self.last_bitmap_id {
            // Only on a change, and shared: the pixels are never copied
            // and never ride along with snapshots.
            let bitmap = self.active_subtitle_bitmap_arc(position);
            *lock_state(&self.bitmap_shared) = bitmap;
            self.last_bitmap_id = bitmap_id;
            self.dirty = true;
        }
        self.state.subtitle_bitmap_id = bitmap_id;
    }

    /// Subtitles are on (or still on screen) and a picture was shown or a
    /// cue read since they were last checked, or, while the clock runs,
    /// [`SUBTITLE_REFRESH_INTERVAL`] passed.
    fn subtitles_due(&self, now: Instant) -> bool {
        let chosen = self.subtitle_enabled && self.subtitle_source != SubtitleSource::Off;
        let shown = chosen || self.again.is_some();
        let on_screen = self.state.subtitle_text.is_some()
            || !self.state.subtitle_regions.is_empty()
            || self.state.subtitle_bitmap_id != 0;
        (shown || on_screen)
            && (self.subtitle_tick || (!self.clock_frozen() && now >= self.next_subtitle_check))
    }

    fn refresh_state(&mut self) {
        let (position, place) = (self.position(), self.place());
        self.refresh_subtitles(position);
        let selected_audio_id = self
            .audio_index
            .and_then(|i| self.audio_tracks.get(i))
            .map(|t| t.track_id);
        let selected_subtitle_id = match self.subtitle_source {
            SubtitleSource::Track(_) if self.streamed_subs.forced_only() => None,
            SubtitleSource::Track(i) => self.subtitle_tracks.get(i).map(|t| t.track_id),
            _ => None,
        };
        self.update_fps();
        let sync_offset = self
            .audio_out
            .as_ref()
            .map_or(0.0, AudioOutput::sync_offset_ms);
        // One stats read per refresh (it locks the reader's shared state).
        let http_stats = self.http_stats.as_ref().map(HttpStatsHandle::stats);
        let prefetch_bytes = http_stats.map_or(0, |s| s.prefetch_ahead_bytes);
        let st = &mut self.state;
        st.audio_delay_secs = self.audio_delay;
        st.audio_dsp = self.audio_dsp;
        st.audio_sync_offset_ms = if sync_offset.is_finite() {
            sync_offset
        } else {
            0.0
        };
        st.http_stats = http_stats;
        st.position_secs = place;
        st.paused = self.paused;
        st.ended = self.ended;
        st.speed = self.clock.speed();
        st.volume = self.volume;
        st.muted = self.muted;
        st.ab_loop = self.ab_loop;
        st.deinterlace = self.deinterlace;
        st.selected_audio_id = selected_audio_id;
        st.selected_subtitle_id = selected_subtitle_id;
        st.has_external_subtitle = self.external_subs.is_some();
        st.using_external_subtitle = self.subtitle_source == SubtitleSource::External;
        st.subtitle_enabled = self.subtitle_enabled;
        st.saying_again = self.again.is_some();
        st.subtitle_delay_secs = self.subtitle_delay;
        if st.buffering != self.buffering {
            st.buffering = self.buffering;
            self.dirty = true;
        }
        let unanswered = |(_, since): &(Receiver<Reopened>, Instant)| since.elapsed() >= NO_ANSWER;
        self.state.offline = self.reconnect.is_some_and(|r| r.offline_since.is_some())
            || self.reopening.as_ref().is_some_and(unanswered);
        let ahead = self.buffered_ahead(position, prefetch_bytes);
        self.state.buffered_ahead_secs = ahead;
    }

    /// Measures decoded frames per second of playing time over
    /// [`FPS_WINDOW`]; the window restarts while the clock is frozen.
    fn update_fps(&mut self) {
        if self.clock_frozen() {
            self.fps_window = None;
            return;
        }
        let now = Instant::now();
        let decoded = self.state.decoded_frames;
        match self.fps_window {
            None => self.fps_window = Some((now, decoded)),
            Some((start, at_start)) => {
                let elapsed = now.duration_since(start);
                if elapsed >= FPS_WINDOW {
                    let frames = decoded.saturating_sub(at_start) as f64;
                    self.state.fps = frames / elapsed.as_secs_f64();
                    self.fps_window = Some((now, decoded));
                }
            }
        }
    }

    /// Publishes the state when something changed or the periodic update
    /// is due. The full refresh (clock, audio, HTTP figures, ...) only runs
    /// then; in between only the subtitles are checked, on every picture
    /// shown and every [`SUBTITLE_REFRESH_INTERVAL`], so a cue change still
    /// publishes at once.
    fn maybe_publish(&mut self) {
        if !self.capture_stamps.is_empty() {
            self.expire_captures();
        }
        let now = Instant::now();
        if now >= self.diag.next_audio_sample {
            self.sample_audio_diag();
            self.diag.next_audio_sample = now + AUDIO_DIAG_INTERVAL;
        }
        if self.state_out.wants_catch_up() {
            // A host that stopped reading reads again: bring it the newest.
            self.dirty = true;
        }
        let periodic = !self.paused && !self.ended && now >= self.next_publish;
        if !self.dirty && !periodic && self.subtitles_due(now) {
            let position = self.position();
            self.refresh_subtitles(position);
        }
        if self.dirty || periodic {
            self.refresh_state();
            self.publish(now);
        }
        if now >= self.diag.next_log {
            self.diag.next_log = now + DIAG_LOG_INTERVAL;
            if diag_debug_enabled() {
                self.log_diag_line(now);
            }
        }
    }

    fn publish(&mut self, now: Instant) {
        self.publish_with(now, false);
    }

    /// Publishes the working state: one deep copy into the shared snapshot,
    /// and a second one for the host's channel only while it is read
    /// (`force`: even when it looks idle).
    fn publish_with(&mut self, now: Instant, force: bool) {
        let snapshot = Arc::new(self.state.clone());
        let old = std::mem::replace(&mut *lock_state(&self.shared), Arc::clone(&snapshot));
        // The previous snapshot (track lists, subtitle text) is freed
        // outside the lock.
        drop(old);
        self.state_out
            .publish(now, force, || EngineState::clone(&snapshot));
        if !self
            .published_meta
            .as_ref()
            .is_some_and(|meta| meta.matches(&self.state))
        {
            self.published_meta = Some(MediaMeta::of(&self.state));
            self.meta_rev.fetch_add(1, Ordering::AcqRel);
        }
        self.state_rev.fetch_add(1, Ordering::AcqRel);
        self.sample_audio_diag();
        self.diag.snap.seq = self.diag.snap.seq.wrapping_add(1);
        let snapshot = self.diag_snapshot(now);
        *lock_state(&self.diag_shared) = snapshot;
        self.dirty = false;
        self.next_publish = now + STATE_INTERVAL;
    }

    // -- diagnostics ------------------------------------------------------------

    /// Queues a trace event when `VEYLO_PLAYER_TRACE` is on.
    fn trace_event(&self, kind: TraceKind, pts: f64, a: f32, b: f32) {
        if let Some(trace) = &self.trace {
            trace.emit(
                kind,
                pts,
                a,
                b,
                self.queue.len().min(usize::from(u8::MAX)) as u8,
                self.pending_video.len().min(usize::from(u16::MAX)) as u16,
            );
        }
    }

    /// Folds the audio output's counters into the diagnostics. Underruns
    /// and short callbacks only count while playing mid-stream: the end of
    /// the stream drains the device dry on purpose.
    fn sample_audio_diag(&mut self) {
        let snaps = self.clock.snap_count();
        let new_snaps = counter_delta(snaps, self.diag.snaps_base);
        self.diag.snaps_base = snaps;
        self.diag.snap.audio.clock_snaps += new_snaps;
        if new_snaps > 0 {
            self.trace_event(TraceKind::ClockSnap, self.position(), new_snaps as f32, 0.0);
        }
        let Some(out) = &self.audio_out else {
            self.diag.audio_base = None;
            return;
        };
        let c = out.diag_counters();
        let base = self.diag.audio_base.replace(c).unwrap_or_default();
        let playing =
            !self.demux_eos && !self.eos && !self.buffering && !self.paused && !self.ended;
        let a = &mut self.diag.snap.audio;
        let mut underrun_event = None;
        if playing {
            let short = counter_delta(c.short_callbacks, base.short_callbacks);
            let frames = counter_delta(c.underrun_frames, base.underrun_frames);
            a.underruns += counter_delta(c.underruns, base.underruns);
            a.short_callbacks += short;
            let ms = if c.device_rate > 0 {
                frames as f64 * 1000.0 / f64::from(c.device_rate)
            } else {
                0.0
            };
            a.underrun_ms += ms as f32;
            if short > 0 {
                underrun_event = Some((short as f32, ms as f32));
            }
        }
        let gaps = counter_delta(c.gap_fill_frames, base.gap_fill_frames);
        a.gap_fills += counter_delta(c.gap_fills, base.gap_fills);
        if c.stream_rate > 0 {
            a.gap_fill_ms += (gaps as f64 * 1000.0 / f64::from(c.stream_rate)) as f32;
        }
        a.server_near_underruns +=
            counter_delta(c.server_near_underruns, base.server_near_underruns);
        a.device_latency_ms = (c.device_latency_secs * 1000.0) as f32;
        a.callback_interval = c.callback_interval;
        if let Some((short, ms)) = underrun_event {
            self.trace_event(TraceKind::Underrun, self.position(), short, ms);
        }
    }

    /// Brings the derived figures of the working diagnostics up to date and
    /// returns a copy for the handle.
    fn diag_snapshot(&mut self, now: Instant) -> PlaybackDiagnostics {
        let audio_ms = match (&self.audio_out, &self.audio_dec) {
            (Some(out), Some(_)) => (out.buffered_secs() * 1000.0) as f32,
            _ => 0.0,
        };
        let http_ahead =
            self.state
                .http_stats
                .map_or(0.0, |s| self.http_ahead_secs(s.prefetch_ahead_bytes)) as f32;
        let budget = self.frame_budget_ms();
        let queues = crate::diag::QueueDiag {
            video: self.queue.len().min(usize::from(u8::MAX)) as u8,
            video_max: self.max_video_queue().min(usize::from(u8::MAX)) as u8,
            pending_packets: self.pending_video.len().min(usize::from(u16::MAX)) as u16,
            pending_max: MAX_PENDING_VIDEO_PACKETS as u16,
            frame_channel: self.frame_tx.len().min(usize::from(u8::MAX)) as u8,
            audio_ms,
            audio_high_water_ms: (AUDIO_HIGH_WATER_SECS * 1000.0) as f32,
            http_ahead_secs: http_ahead,
        };
        let output_latency_ms = (self.clock.output_latency_secs() * 1000.0) as f32;
        let hw_active = self.using_hwdec && self.video_dec.is_some();
        let tight = self.zc_allocation_tight;
        let current_ms = self
            .diag
            .rebuffer_since
            .map_or(0, |since| ms_u32(now.saturating_duration_since(since)));
        let uptime_ms = u64::try_from(now.saturating_duration_since(self.diag.started).as_millis())
            .unwrap_or(u64::MAX);
        let d = &mut self.diag.snap;
        d.uptime_ms = uptime_ms;
        d.content_frame_ms = budget;
        d.decode_ms = d.spark_decode.stats();
        d.late_ms = d.spark_late.stats();
        d.deliver_interval_ms = d.spark_deliver.stats();
        d.rebuffer.current_ms = current_ms;
        d.decoder.hw_active = hw_active;
        d.decoder.zc_allocation_tight = tight;
        d.audio.output_latency_ms = output_latency_ms;
        d.audio.buffered_ms = audio_ms;
        d.queues = queues;
        *d
    }

    /// `VEYLO_PLAYER_DEBUG=1`: one diagnostics line, numbers only. Goes to
    /// stderr too when no logger is installed (Flutter desktop runs).
    fn log_diag_line(&mut self, now: Instant) {
        let snapshot = self.diag_snapshot(now);
        let stalls = self.state.http_stats.map_or(0, |s| s.read_stalls);
        let line = format_diag_line(
            &snapshot,
            self.position(),
            self.state.fps as f32,
            &self.state.hwdec,
            stalls,
        );
        if log::is_heard(log::Level::Info) {
            log::info!(target: "veylo_player::diag", "{line}");
        } else {
            eprintln!("veylo_player::diag {line}");
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    mod flow;
    use crate::demux::test_util;
    use crate::{AudioCodec, DmaBufExport, DmaBufPlane, SubtitleCodec, VideoTrackInfo};
    use std::sync::atomic::AtomicUsize;

    const TIMEOUT: Duration = Duration::from_secs(5);

    // -- helpers --------------------------------------------------------------

    fn wait_for(
        handle: &PlayerHandle,
        what: &str,
        mut pred: impl FnMut(&EngineState) -> bool,
    ) -> EngineState {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let st = handle.state();
            if pred(&st) {
                return st;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {what}: {st:#?}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Receives frames until one matches `pred`, returning it.
    fn frame_where(
        rx: &Receiver<EngineFrame>,
        what: &str,
        mut pred: impl FnMut(&EngineFrame) -> bool,
    ) -> EngineFrame {
        let deadline = Instant::now() + TIMEOUT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let frame = rx
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("no frame for {what}: {e}"));
            if pred(&frame) {
                return frame;
            }
        }
    }

    fn collect_for(rx: &Receiver<EngineFrame>, dur: Duration) -> Vec<EngineFrame> {
        let deadline = Instant::now() + dur;
        let mut frames = Vec::new();
        while let Ok(f) = rx.recv_deadline(deadline) {
            frames.push(f);
        }
        frames
    }

    fn assert_increasing(frames: &[EngineFrame]) {
        for pair in frames.windows(2) {
            assert!(
                pair[1].pts_secs() > pair[0].pts_secs(),
                "pts not increasing: {} then {}",
                pair[0].pts_secs(),
                pair[1].pts_secs()
            );
        }
    }

    fn cpu_frame(pts: f64) -> VideoFrame {
        VideoFrame {
            width: 16,
            height: 8,
            pts_secs: pts,
            format: PixelFormat::Rgba8,
            color_space: ColorSpace::Bt709,
            transfer: TransferFunction::Sdr,
            y_plane: vec![0; 16 * 8 * 4],
            y_stride: 16 * 4,
            uv_plane: Vec::new(),
            uv_stride: 0,
            color_range: crate::ColorRange::Full,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            chroma_location: crate::ChromaLocation::default(),
            dovi: None,
        }
    }

    fn zero_copy_frame(pts: f64) -> ZeroCopyFrame {
        #[cfg(target_os = "linux")]
        let fd = std::fs::File::open("/dev/null")
            .expect("open /dev/null")
            .into();
        ZeroCopyFrame {
            dmabuf: DmaBufExport {
                width: 64,
                height: 32,
                fourcc: crate::hwdec::DRM_FORMAT_P010,
                modifier: 0,
                #[cfg(target_os = "linux")]
                fd,
                #[cfg(target_os = "linux")]
                second: None,
                #[cfg(target_os = "android")]
                hardware_buffer: None,
                #[cfg(target_os = "android")]
                direct: None,
                #[cfg(windows)]
                d3d11: None,
                #[cfg(target_os = "macos")]
                pixel_buffer: None,
                planes: vec![
                    DmaBufPlane {
                        offset: 0,
                        pitch: 128,
                        object: 0,
                    },
                    DmaBufPlane {
                        offset: 4096,
                        pitch: 128,
                        object: 0,
                    },
                ],
            },
            display_width: 60,
            display_height: 30,
            pts_secs: pts,
            format: PixelFormat::P010,
            color_space: ColorSpace::Bt2020,
            transfer: TransferFunction::Pq,
            surface_lease: None,
            color_range: crate::ColorRange::Limited,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            crop_origin: (0, 0),
            chroma_location: crate::ChromaLocation::default(),
            deinterlace: None,
            dovi: None,
        }
    }

    // -- fake pipeline ----------------------------------------------------------

    const FPS: f64 = 25.0;
    const SUB_TRACK: u32 = 3;

    /// A synthetic clip: video packets at 25 fps (keyframe every 10), one
    /// subtitle cue over the whole clip and two listed audio tracks.
    struct FakeDemuxer {
        info: MediaInfo,
        packets: Vec<Packet>,
        pos: usize,
        subtitle: Option<u32>,
        /// The second subtitle track each time one was asked for, the last one delivered.
        besides: Arc<Mutex<Vec<Option<u32>>>>,
        audio_selects: Arc<AtomicUsize>,
        /// Every seek target, in order.
        seeks: Arc<Mutex<Vec<f64>>>,
        /// The audio track whose packets are delivered.
        audio: u32,
        /// Track ids of every audio packet delivered, in order.
        delivered_audio: Arc<Mutex<Vec<u32>>>,
        /// Fail with a network error once this many packets were read.
        fail_after: Option<usize>,
        /// The next read takes this long.
        slow_read: Option<Duration>,
        /// Every seek fails like this.
        seek_fail: Option<SeekFail>,
        /// What selecting this track teaches about it (HLS, DASH).
        learns: Option<AudioTrackInfo>,
        /// See [`Demuxer::holes`].
        holes: Vec<(f64, f64)>,
        live: bool,
    }

    /// How [`FakeDemuxer::seek`] fails.
    #[derive(Debug, Clone, Copy)]
    enum SeekFail {
        /// The connection dropped.
        Network,
        /// The source cannot seek at all.
        Unseekable,
    }

    impl FakeDemuxer {
        fn new(secs: f64, audio_selects: Arc<AtomicUsize>) -> Self {
            let frames = (secs * FPS).round() as usize;
            let mut packets = vec![Packet {
                track_id: SUB_TRACK,
                kind: TrackKind::Subtitle,
                pts_secs: 0.0,
                dts_secs: 0.0,
                duration_secs: secs,
                is_keyframe: true,
                data: b"Embedded line".to_vec(),
            }];
            packets.extend((0..frames).map(|i| Packet {
                track_id: 1,
                kind: TrackKind::Video,
                pts_secs: i as f64 / FPS,
                dts_secs: i as f64 / FPS,
                duration_secs: 1.0 / FPS,
                is_keyframe: i % 10 == 0,
                data: vec![i as u8],
            }));
            let audio = |id| AudioTrackInfo {
                track_id: id,
                codec: AudioCodec::Aac,
                sample_rate: 48_000,
                channels: 2,
                extra_data: Vec::new(),
                duration_secs: secs,
                lang: if id == 2 { "ita" } else { "eng" }.into(),
                title: String::new(),
                default: id == 2,
                forced: false,
                pcm_format: None,
            };
            let info = MediaInfo {
                duration_secs: secs,
                video: Some(VideoTrackInfo {
                    track_id: 1,
                    codec: VideoCodec::H264,
                    width: 16,
                    height: 8,
                    fps: FPS,
                    timescale: 1000,
                    duration_secs: secs,
                    extra_data: Vec::new(),
                    nal_length_size: 4,
                    color_space: None,
                    color_range: None,
                    transfer: None,
                    hdr_metadata: crate::HdrMetadata::default(),
                    sar: (1, 1),
                    rotation_deg: 0,
                    dolby_vision_profile: None,
                    dolby_vision_base: None,
                }),
                audio: Some(audio(2)),
                audio_tracks: vec![audio(2), audio(4)],
                subtitle_tracks: vec![SubtitleTrackInfo {
                    track_id: SUB_TRACK,
                    codec: SubtitleCodec::Srt,
                    lang: "eng".into(),
                    title: String::new(),
                    default: false,
                    forced: false,
                    extra_data: Vec::new(),
                }],
                chapters: vec![
                    ChapterInfo {
                        start_secs: 0.0,
                        end_secs: Some(secs / 2.0),
                        title: "Intro".into(),
                    },
                    ChapterInfo {
                        start_secs: secs / 2.0,
                        end_secs: None,
                        title: "Credits".into(),
                    },
                ],
            };
            Self {
                info,
                packets,
                pos: 0,
                subtitle: None,
                besides: Arc::default(),
                audio_selects,
                seeks: Arc::default(),
                audio: 2,
                delivered_audio: Arc::default(),
                fail_after: None,
                slow_read: None,
                seek_fail: None,
                learns: None,
                live: false,
                holes: Vec::new(),
            }
        }

        /// Adds one audio packet per video frame for each listed audio
        /// track; only the selected track's packets are delivered.
        fn add_audio_packets(&mut self) {
            let mut out = Vec::with_capacity(self.packets.len() * 3);
            for p in self.packets.drain(..) {
                let video = (p.kind == TrackKind::Video).then_some(p.pts_secs);
                out.push(p);
                if let Some(pts) = video {
                    for id in [2, 4] {
                        out.push(Packet {
                            track_id: id,
                            kind: TrackKind::Audio,
                            pts_secs: pts,
                            dts_secs: pts,
                            duration_secs: 1.0 / FPS,
                            is_keyframe: true,
                            data: vec![0; 4],
                        });
                    }
                }
            }
            self.packets = out;
        }

        /// Adds a subtitle track and its packets (read before the video).
        fn add_subtitle(&mut self, track: SubtitleTrackInfo, packets: Vec<Packet>) {
            self.info.subtitle_tracks.push(track);
            for (i, p) in packets.into_iter().enumerate() {
                self.packets.insert(1 + i, p);
            }
        }
    }

    impl Demuxer for FakeDemuxer {
        fn info(&self) -> &MediaInfo {
            &self.info
        }

        fn next_packet(&mut self) -> Result<Option<Packet>> {
            if self.fail_after.is_some_and(|n| self.pos >= n) {
                return Err(PlayerError::Network("connection reset".into()));
            }
            if let Some(time) = self.slow_read.take() {
                thread::sleep(time);
            }
            while let Some(p) = self.packets.get(self.pos) {
                self.pos += 1;
                let beside = self.besides.lock().unwrap().last().copied().flatten();
                if p.kind == TrackKind::Subtitle
                    && ![self.subtitle, beside].contains(&Some(p.track_id))
                {
                    continue;
                }
                if p.kind == TrackKind::Audio {
                    if p.track_id != self.audio {
                        continue;
                    }
                    self.delivered_audio.lock().unwrap().push(p.track_id);
                }
                return Ok(Some(p.clone()));
            }
            Ok(None)
        }

        fn seek(&mut self, time_secs: f64) -> Result<()> {
            match self.seek_fail {
                Some(SeekFail::Network) => {
                    return Err(PlayerError::Network("connection reset".into()))
                }
                Some(SeekFail::Unseekable) => {
                    return Err(PlayerError::Demux("no index to seek with".into()))
                }
                None => {}
            }
            self.seeks.lock().unwrap().push(time_secs);
            // Every packet from the keyframe at or before the target on,
            // like a container cluster seek.
            let keyframe = self
                .packets
                .iter()
                .filter(|p| p.kind == TrackKind::Video && p.is_keyframe)
                .map(|p| p.pts_secs)
                .filter(|&pts| pts <= time_secs + 1e-9)
                .fold(0.0, f64::max);
            self.pos = self
                .packets
                .iter()
                .position(|p| p.pts_secs >= keyframe)
                .unwrap_or(0);
            Ok(())
        }

        fn select_audio_track(&mut self, track_id: u32) -> Result<()> {
            self.audio_selects.fetch_add(1, Ordering::SeqCst);
            self.audio = track_id;
            if let Some(learned) = self.learns.clone().filter(|t| t.track_id == track_id) {
                let tracks = self.info.audio_tracks.iter_mut();
                for t in tracks.filter(|t| t.track_id == track_id) {
                    t.clone_from(&learned);
                }
            }
            Ok(())
        }

        fn is_live(&self) -> bool {
            self.live
        }

        fn holes(&self) -> Vec<(f64, f64)> {
            self.holes.clone()
        }

        fn live_end(&self) -> Option<f64> {
            let last = self.packets.iter().rfind(|p| p.kind == TrackKind::Video);
            last.filter(|_| self.live)
                .map(|p| p.pts_secs + p.duration_secs)
        }

        fn select_subtitle_track(&mut self, track_id: Option<u32>) -> Result<()> {
            self.subtitle = track_id;
            Ok(())
        }

        fn subtitles_beside(&mut self, track_id: Option<u32>) -> Result<()> {
            self.besides.lock().unwrap().push(track_id);
            Ok(())
        }
    }

    /// One picture per packet; optionally exports DMA-BUFs or fails on
    /// packets in a time range.
    struct FakeDecoder {
        dmabuf: bool,
        fail: Option<(f64, f64)>,
        fail_msg: &'static str,
        decodes: Arc<AtomicUsize>,
        /// Every `set_seek_floor` hint, in order.
        floors: Arc<Mutex<Vec<Option<f64>>>>,
    }

    impl VideoDecoder for FakeDecoder {
        fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
            self.floors.lock().unwrap().push(floor_secs);
        }

        fn name(&self) -> &str {
            "fake"
        }

        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            self.decodes.fetch_add(1, Ordering::SeqCst);
            if let Some((from, to)) = self.fail {
                if (from..to).contains(&packet.pts_secs) {
                    return Err(PlayerError::HwDec(self.fail_msg.into()));
                }
            }
            Ok(vec![cpu_frame(packet.pts_secs)])
        }

        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }

        fn reset(&mut self) -> Result<()> {
            Ok(())
        }

        fn decode_dmabuf(&mut self, packet: &Packet) -> Result<Option<Vec<ZeroCopyFrame>>> {
            if self.dmabuf {
                if let Some((from, to)) = self.fail {
                    if (from..to).contains(&packet.pts_secs) {
                        return Err(PlayerError::HwDec(self.fail_msg.into()));
                    }
                }
            }
            Ok(self.dmabuf.then(|| vec![zero_copy_frame(packet.pts_secs)]))
        }

        fn flush_dmabuf(&mut self) -> Result<Option<Vec<ZeroCopyFrame>>> {
            Ok(self.dmabuf.then(Vec::new))
        }
    }

    struct Fake {
        secs: f64,
        dmabuf: bool,
        fail: Option<(f64, f64)>,
        fail_msg: &'static str,
        decodes: Arc<AtomicUsize>,
        config: EngineConfig,
        extra_subs: Vec<(SubtitleTrackInfo, Vec<Packet>)>,
        seek_fail: Option<SeekFail>,
    }

    impl Fake {
        fn new(secs: f64) -> Self {
            Self {
                secs,
                dmabuf: false,
                fail: None,
                fail_msg: "corrupt slice",
                decodes: Arc::new(AtomicUsize::new(0)),
                config: EngineConfig {
                    source: "fake.mkv".into(),
                    enable_audio_output: false,
                    ..EngineConfig::default()
                },
                extra_subs: Vec::new(),
                seek_fail: None,
            }
        }

        fn start(self) -> (EngineParts, Arc<AtomicUsize>) {
            let selects = Arc::new(AtomicUsize::new(0));
            let mut demuxer = Box::new(FakeDemuxer::new(self.secs, Arc::clone(&selects)));
            demuxer.seek_fail = self.seek_fail;
            for (track, packets) in self.extra_subs {
                demuxer.add_subtitle(track, packets);
            }
            let decoder = Box::new(FakeDecoder {
                dmabuf: self.dmabuf,
                fail: self.fail,
                fail_msg: self.fail_msg,
                decodes: Arc::clone(&self.decodes),
                floors: Arc::default(),
            });
            let parts = launch(self.config, demuxer, Some(decoder), None).expect("launch");
            (parts, selects)
        }
    }

    // -- seek coalescing and fast-forward ---------------------------------------

    type Seeks = Arc<Mutex<Vec<f64>>>;
    type Floors = Arc<Mutex<Vec<Option<f64>>>>;

    /// A prepared worker on the fake clip, driven by hand (no thread).
    fn manual_worker(secs: f64) -> (BuiltWorker, Seeks, Floors, Arc<AtomicUsize>) {
        let selects = Arc::new(AtomicUsize::new(0));
        let demuxer = FakeDemuxer::new(secs, Arc::clone(&selects));
        let seeks = Arc::clone(&demuxer.seeks);
        let floors: Floors = Arc::default();
        let decoder = Box::new(FakeDecoder {
            dmabuf: false,
            fail: None,
            fail_msg: "",
            decodes: Arc::new(AtomicUsize::new(0)),
            floors: Arc::clone(&floors),
        });
        let config = EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: false,
            ..EngineConfig::default()
        };
        let built = build_worker(config, Box::new(demuxer), Some(decoder), None).expect("build");
        (built, seeks, floors, selects)
    }

    fn take<T>(log: &Mutex<Vec<T>>) -> Vec<T> {
        std::mem::take(&mut *log.lock().unwrap())
    }

    #[test]
    fn queued_seeks_coalesce_into_one() {
        let (mut b, seeks, _, selects) = manual_worker(10.0);
        assert!(take(&seeks).is_empty());

        for cmd in [
            EngineCommand::SeekAbsolute(1.0),
            EngineCommand::SeekRelative(0.5),
            EngineCommand::SeekAbsolute(2.0),
            EngineCommand::SeekRelative(-0.4),
            EngineCommand::SeekRelative(f64::NAN),
        ] {
            b.cmd_tx.send(cmd).unwrap();
        }
        assert!(matches!(b.worker.poll_commands(), Flow::Continue));
        let done = take(&seeks);
        assert_eq!(done.len(), 1, "{done:?}");
        assert!((done[0] - 1.6).abs() < 1e-9);
        assert!((b.worker.position() - 1.6).abs() < 1e-6);

        // Relative seeks clamp at each step, like separate seeks would.
        for cmd in [
            EngineCommand::SeekRelative(-30.0),
            EngineCommand::SeekRelative(2.0),
        ] {
            b.cmd_tx.send(cmd).unwrap();
        }
        b.worker.poll_commands();
        assert_eq!(take(&seeks), vec![2.0]);

        // Play/pause commute with the folded seek, which runs last: the
        // paused seek still gets its preview picture.
        for cmd in [
            EngineCommand::SeekAbsolute(3.0),
            EngineCommand::Pause,
            EngineCommand::SeekRelative(1.0),
        ] {
            b.cmd_tx.send(cmd).unwrap();
        }
        b.worker.poll_commands();
        assert_eq!(take(&seeks), vec![4.0]);
        assert!(b.worker.paused);
        assert!(b.worker.preview_pending);
        b.cmd_tx.send(EngineCommand::Play).unwrap();
        b.cmd_tx.send(EngineCommand::SeekAbsolute(5.0)).unwrap();
        b.worker.poll_commands();
        assert_eq!(take(&seeks), vec![5.0]);
        assert!(!b.worker.paused && !b.worker.preview_pending);

        // A track switch keeps its place: the seek before it lands first.
        for cmd in [
            EngineCommand::SeekAbsolute(1.0),
            EngineCommand::SelectAudio(4),
            EngineCommand::SeekAbsolute(2.0),
            EngineCommand::SeekAbsolute(3.0),
        ] {
            b.cmd_tx.send(cmd).unwrap();
        }
        b.worker.poll_commands();
        assert_eq!(take(&seeks), vec![1.0, 3.0]);
        assert_eq!(selects.load(Ordering::SeqCst), 1);

        // A queued stop wins over everything with it.
        b.cmd_tx.send(EngineCommand::SeekAbsolute(6.0)).unwrap();
        b.cmd_tx.send(EngineCommand::Stop).unwrap();
        b.cmd_tx.send(EngineCommand::SeekAbsolute(7.0)).unwrap();
        assert!(matches!(b.worker.poll_commands(), Flow::Stop));
        assert!(take(&seeks).is_empty());

        // The command that woke the worker joins the batch.
        b.cmd_tx.send(EngineCommand::SeekRelative(1.0)).unwrap();
        let flow = b
            .worker
            .process_commands(Some(EngineCommand::SeekAbsolute(8.0)));
        assert!(matches!(flow, Flow::Continue));
        assert_eq!(take(&seeks), vec![9.0]);
    }

    #[test]
    fn seek_floor_reaches_the_decoder_and_clears() {
        let (mut b, _, floors, _) = manual_worker(2.0);
        let w = &mut b.worker;
        assert!(take(&floors).is_empty());

        // The target's keyframe is 0.8 s: 1.0 s is five pictures in.
        w.seek_to(1.0);
        assert_eq!(take(&floors), vec![Some(1.0)]);
        assert_eq!(w.seek_floor, Some(1.0));
        while w.queue.is_empty() {
            w.read_packet();
        }
        assert_eq!(w.seek_floor, None);
        assert!((w.queue[0].pts_secs() - 1.0).abs() < 1e-9);
        assert_eq!(take(&floors), vec![None]);

        // Past the last picture: the floor clears at the end of stream and
        // the last picture there is gets shown.
        w.seek_to(5.0);
        assert_eq!(take(&floors), vec![Some(2.0)]);
        while !w.demux_eos {
            w.read_packet();
        }
        assert!(w.decode_pending_video());
        assert!(w.eos);
        assert_eq!(w.seek_floor, None);
        assert_eq!(take(&floors), vec![None]);
        assert!((w.queue[0].pts_secs() - 1.96).abs() < 1e-9);
    }

    /// A decoder that gives out nothing from before a seek's target, or keeps
    /// the last `margin` seconds before it.
    struct StrictDecoder {
        of: FakeDecoder,
        floor: Option<f64>,
        margin: f64,
    }

    impl VideoDecoder for StrictDecoder {
        fn name(&self) -> &str {
            "strict"
        }
        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            let mut out = self.of.decode(packet)?;
            out.retain(|f| {
                self.floor
                    .is_none_or(|floor| f.pts_secs + self.margin >= floor)
            });
            Ok(out)
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
        fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
            self.floor = floor_secs;
            self.of.set_seek_floor(floor_secs);
        }
        fn seek_floor_margin(&self) -> f64 {
            self.margin
        }
    }

    /// [`manual_worker`] with such a decoder, and its floors.
    fn strict_worker(secs: f64, margin: f64) -> (BuiltWorker, Floors) {
        let (mut b, ..) = manual_worker(secs);
        let floors: Floors = Arc::default();
        b.worker.video_dec = Some(Box::new(StrictDecoder {
            of: FakeDecoder {
                dmabuf: false,
                fail: None,
                fail_msg: "",
                decodes: Arc::default(),
                floors: Arc::clone(&floors),
            },
            floor: None,
            margin,
        }));
        (b, floors)
    }

    #[test]
    fn a_seek_past_the_last_picture_finds_it_with_every_decoder() {
        let (mut b, floors) = strict_worker(2.0, 0.0);
        let w = &mut b.worker;
        w.seek_to(5.0);
        let started = Instant::now();
        while w.queue.is_empty() {
            assert!(started.elapsed() < Duration::from_secs(5), "no picture");
            w.read_packet();
            w.decode_pending_video();
        }
        assert!((w.queue[0].pts_secs() - 1.96).abs() < 1e-9);
        assert_eq!(take(&floors), vec![Some(2.0), None, Some(1.96), None]);
        assert_eq!(w.seek_floor, None);
    }

    /// While catching up nothing comes out that would be dropped as late all
    /// the same, whatever the decoder keeps from before a seek's target.
    #[test]
    fn catching_up_leaves_out_what_is_late_already() {
        for (margin, more) in [(0.0, 0.0), (0.15, 0.09)] {
            let (mut b, floors) = strict_worker(2.0, margin);
            let w = &mut b.worker;
            w.clock.set_paused(true);
            w.clock.set_time(1.0);
            w.seek_floor = None;
            w.note_late_drop();
            assert!(take(&floors).is_empty(), "one is no streak");
            w.note_late_drop();
            let told = take(&floors)[0].unwrap();
            let want = 1.0 + CATCH_UP_FLOOR_LEAD_SECS + more;
            assert!((told - want).abs() < 1e-3, "{told} for {margin}");
        }
    }

    /// A decoder whose pictures may be shown on the way to a seek's target.
    struct PreviewingDecoder(FakeDecoder);

    impl VideoDecoder for PreviewingDecoder {
        fn name(&self) -> &str {
            "previewing"
        }
        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            self.0.decode(packet)
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            self.0.flush()
        }
        fn reset(&mut self) -> Result<()> {
            self.0.reset()
        }
        fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
            self.0.set_seek_floor(floor_secs);
        }
        fn previews_seeks(&self) -> bool {
            true
        }
    }

    /// A film with a keyframe every 8 s, on a decoder that previews seeks.
    fn long_gop_worker() -> (BuiltWorker, Floors) {
        let mut demuxer = FakeDemuxer::new(120.0, Arc::default());
        for p in &mut demuxer.packets {
            if p.kind == TrackKind::Video {
                p.is_keyframe = (p.pts_secs / 8.0).fract() < 1e-9;
            }
        }
        let floors: Floors = Arc::default();
        let decoder = Box::new(PreviewingDecoder(FakeDecoder {
            dmabuf: false,
            fail: None,
            fail_msg: "",
            decodes: Arc::default(),
            floors: Arc::clone(&floors),
        }));
        let config = EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: false,
            ..EngineConfig::default()
        };
        let built = build_worker(config, Box::new(demuxer), Some(decoder), None).expect("build");
        (built, floors)
    }

    #[test]
    fn a_long_jump_shows_its_keyframe_on_the_way() {
        let (mut b, floors) = long_gop_worker();
        let frames = b.frame_rx.clone();
        let w = &mut b.worker;
        w.seek_to(46.0);
        // The decoder hears of the floor only once the preview came out.
        assert_eq!(take(&floors), vec![None]);
        while frames.is_empty() {
            assert!(w.queue.is_empty());
            w.read_packet();
        }
        assert!((frames.recv().unwrap().pts_secs() - 40.0).abs() < 1e-9);
        assert_eq!(take(&floors), vec![Some(46.0)]);
        // Nothing else notices: the target is still to come.
        assert_eq!(w.seek_floor, Some(46.0));
        assert_eq!(w.last_delivered_pts, None);
        assert!((w.position() - 46.0).abs() < 1e-6);
        while w.queue.is_empty() {
            w.read_packet();
        }
        assert!(frames.is_empty(), "one preview only");
        assert!((w.queue[0].pts_secs() - 46.0).abs() < 1e-9);
        assert_eq!(take(&floors), vec![None]);
    }

    #[test]
    fn short_jumps_and_near_keyframes_have_no_preview() {
        let (mut b, floors) = long_gop_worker();
        let frames = b.frame_rx.clone();
        let w = &mut b.worker;
        // Ten seconds on: the keyframe at 8 s could look like a step back.
        w.seek_to(10.0);
        assert_eq!(take(&floors), vec![Some(10.0)]);
        while w.queue.is_empty() {
            w.read_packet();
        }
        assert!(frames.is_empty());
        take(&floors);
        // A long jump to just after a keyframe: its own picture is as soon.
        w.seek_to(48.4);
        while w.queue.is_empty() {
            w.read_packet();
        }
        assert!(frames.is_empty());
        assert!((w.queue[0].pts_secs() - 48.4).abs() < 0.081);
        assert_eq!(take(&floors), vec![None, Some(48.4), None]);
        assert!(w.seek_preview.is_none());
    }

    #[test]
    fn many_short_presses_are_one_long_jump() {
        let (mut b, floors) = long_gop_worker();
        let frames = b.frame_rx.clone();
        let w = &mut b.worker;
        w.on_screen_pts = Some(4.0);
        // Each one overtakes the seek before: 4 s stays on the screen.
        for target in [14.0, 24.0, 34.0, 44.0] {
            w.seek_to(target);
        }
        assert_eq!(take(&floors), vec![Some(14.0), None, None, None]);
        while frames.is_empty() {
            w.read_packet();
        }
        assert!((frames.recv().unwrap().pts_secs() - 40.0).abs() < 1e-9);
        // The preview is what the next press starts from.
        take(&floors);
        w.seek_to(54.0);
        assert_eq!(take(&floors), vec![Some(54.0)]);
    }

    #[test]
    fn a_seek_counts_as_shown_with_its_own_picture_also_while_paused() {
        let (mut b, _) = long_gop_worker();
        let frames = b.frame_rx.clone();
        let w = &mut b.worker;
        w.set_paused(true);
        w.on_screen_pts = Some(4.0);
        // The one it comes by on the way is not it.
        w.seek_to(47.9);
        while frames.is_empty() {
            w.read_packet();
        }
        assert!(frames.recv().unwrap().pts_secs() < 47.0);
        assert_eq!(w.state.seeks_shown, 0);
        for _ in 0..2000 {
            pump(w);
            if w.state.seeks_shown == 1 {
                break;
            }
        }
        assert_eq!(w.state.seeks_shown, 1);
        assert!((frames.recv().unwrap().pts_secs() - 47.9).abs() < 0.081);
        assert!(w.paused);
    }

    #[test]
    fn a_keyframe_no_nearer_than_the_screen_is_not_shown() {
        let (mut b, _) = long_gop_worker();
        let frames = b.frame_rx.clone();
        let w = &mut b.worker;
        // One keyframe in the whole film: showing it would look like a
        // jump back to the start.
        w.on_screen_pts = Some(20.0);
        w.seek_to(47.9);
        w.seek_preview = Some(12.0);
        while w.queue.is_empty() {
            w.read_packet();
        }
        assert!(frames.is_empty());
    }

    // -- buffering, reconnect, audio errors, frame stepping -------------------

    /// Runs one pass of the worker loop body without waiting.
    fn pump(w: &mut Worker) {
        w.poll_lines();
        w.update_buffering();
        w.present_due();
        w.check_ended();
        if w.decode_pending_video() {
            return;
        }
        if w.try_reconnect() {
            return;
        }
        if w.wants_packet() {
            w.read_packet();
        }
    }

    #[test]
    fn engine_state_reports_buffering_and_buffered_ahead() {
        let st = EngineState::default();
        assert!(!st.buffering);
        assert_eq!(st.buffered_ahead_secs, 0.0);
        assert_eq!(st.audio_error, None);

        let (mut b, _, _, _) = manual_worker(4.0);
        let w = &mut b.worker;
        // Start: buffering until the first pictures are in.
        assert!(w.buffering);
        assert!(w.state.buffering, "published before the thread starts");
        while w.queue.len() < MAX_QUEUED_VIDEO_FRAMES {
            w.read_packet();
        }
        w.update_buffering();
        assert!(!w.buffering);
        w.refresh_state();
        assert!(!w.state.buffering);
        // Four pictures 0.00..0.12 s queued at position 0.
        let ahead = w.state.buffered_ahead_secs;
        assert!((ahead - 0.12).abs() < 0.03, "ahead {ahead}");
        // Read-ahead packets count too.
        for _ in 0..5 {
            w.read_packet();
        }
        assert!(!w.pending_video.is_empty());
        w.refresh_state();
        assert!(w.state.buffered_ahead_secs > ahead + 0.1);
    }

    #[test]
    fn an_eager_pause_never_outlives_a_command_the_worker_ignores() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        while w.buffering {
            pump(w);
        }
        assert!(!w.clock.is_paused());
        // What `PlayerHandle::send` does for a `StepFrame` before the worker sees it ...
        w.clock.set_paused(true);
        // ... which the worker then ignores (no video to step through).
        w.video_dec = None;
        b.cmd_tx.send(EngineCommand::StepFrame).unwrap();
        let w = &mut b.worker;
        assert!(matches!(w.poll_commands(), Flow::Continue));
        assert!(!w.paused);
        assert!(!w.clock.is_paused(), "the worker's state wins");
    }

    #[test]
    fn first_picture_after_a_start_or_seek_is_never_dropped_late() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        while w.buffering {
            pump(w);
        }
        // A deep-output-delay decoder: its first pictures arrive well
        // behind the running clock.
        w.queue.clear();
        w.pending_video.clear();
        // The host took what was shown while buffering.
        while w.frame_drain.try_recv().is_ok() {}
        w.last_delivered_pts = None;
        w.clock.set_time(5.0);
        for pts in [1.0, 1.04, 1.08] {
            w.queue.push_back(EngineFrame::Cpu(cpu_frame(pts)));
        }
        let dropped = w.state.dropped_frames;
        w.present_due();
        assert_eq!(w.last_delivered_pts, Some(1.0), "the first one is shown");
        assert!(w.queue.is_empty());
        assert_eq!(w.state.dropped_frames, dropped + 2, "later late ones drop");
    }

    /// Regression: a film begun while the television came up stayed silent to
    /// its end.
    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_sound_output_that_comes_up_later_is_used() {
        let (mut b, _, _, _) = manual_worker(30.0);
        let w = &mut b.worker;
        w.audio_output_enabled = true;
        w.test_deviceless_audio = true;
        w.test_missing_outputs = 3;
        w.audio_tracks[1] = audio_track(4, AudioCodec::Pcm);
        w.select_audio_index(1);
        // (Choosing a track starts over from here, which looks once more.)
        assert!(w.audio_out.is_none() && w.audio_dec.is_some());
        assert!(w.state.audio_error.is_some());
        assert_eq!(w.test_missing_outputs, 1);
        // Not over and over.
        w.look_for_an_output();
        assert_eq!(w.test_missing_outputs, 1);
        // Nobody has to choose anything again.
        for _ in 0..2 {
            let (_, tries) = w.output_wanted.unwrap();
            w.output_wanted = Some((Instant::now() - OUTPUT_RETRY, tries));
            w.look_for_an_output();
        }
        assert!(w.audio_out.is_some() && w.output_wanted.is_none());
        assert_eq!(w.state.audio_error, None);
        w.look_for_an_output();
        // Off is off.
        w.audio_out = None;
        w.audio_dec = None;
        w.output_wanted = Some((Instant::now(), 0));
        w.look_for_an_output();
        assert!(w.output_wanted.is_none());
    }

    /// Regression: with the sound set 0.3 s later or earlier every jump landed
    /// off by as much.
    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_jump_takes_the_sound_that_belongs_to_the_picture() {
        let mut b = worker_with_audio(60.0);
        let w = &mut b.worker;
        for (delay, floor) in [(0.3, 19.7), (-0.3, 20.3), (0.0, 20.0)] {
            w.process_commands(Some(EngineCommand::SetAudioDelay(delay)));
            w.seek_to(20.0);
            assert!((w.sound_floor.unwrap() - floor).abs() < 1e-9, "{delay}");
        }
        // Set before the first sound: from the start.
        w.seek_to(0.0);
        w.process_commands(Some(EngineCommand::SetAudioDelay(-0.4)));
        assert!((w.sound_floor.unwrap() - 0.4).abs() < 1e-9);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_stalled_audio_device_falls_back_to_the_wall_clock() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        while w.buffering {
            pump(w);
        }
        // An output whose device never takes audio, pinning the clock the
        // way a growing latency report does.
        w.audio_out = Some(AudioOutput::without_device(48_000, 2, Arc::clone(&w.clock)));
        w.clock.set_paused(true);
        w.clock.set_time(2.0);
        w.check_audio_clock_stall();
        assert!(w.clock_watch.is_none(), "a frozen clock is not watched");
        w.clock.set_paused(false);
        w.check_audio_clock_stall();
        let watch = w.clock_watch.expect("watching");
        let (since, at) = (watch.since, watch.start);
        // Pretend the window passed with the clock pinned.
        w.clock_watch = Some(ClockWatch {
            since: since - AUDIO_CLOCK_STALL_WINDOW,
            start: at + 0.01,
            ..watch
        });
        w.clock.set_paused(true);
        w.clock.set_time(at + 0.02);
        w.clock.set_paused(false);
        w.check_audio_clock_stall();
        assert!(w.audio_out.is_none(), "the stalled output is dropped");
        let why = w.state.audio_error.clone().expect("audio error");
        assert!(why.contains("stalled"), "{why}");
        assert_eq!(w.state.error, None, "not fatal");
        // The wall clock runs on.
        let t = w.clock.current_time();
        thread::sleep(Duration::from_millis(30));
        assert!(w.clock.current_time() > t + 0.02);

        // A clock that keeps pace is left alone.
        w.audio_out = Some(AudioOutput::without_device(48_000, 2, Arc::clone(&w.clock)));
        w.state.audio_error = None;
        w.check_audio_clock_stall();
        let watch = w.clock_watch.expect("watching");
        let (since, at) = (watch.since, watch.start);
        w.clock_watch = Some(ClockWatch {
            since: since - AUDIO_CLOCK_STALL_WINDOW,
            start: at - 1.5,
            ..watch
        });
        w.check_audio_clock_stall();
        assert!(w.audio_out.is_some());
        assert_eq!(w.state.audio_error, None);
    }

    /// A worker playing a decodable (PCM) track on a device-less output.
    #[cfg(not(target_os = "android"))]
    fn worker_with_audio(secs: f64) -> BuiltWorker {
        let (mut b, _, _, _) = manual_worker(secs);
        let w = &mut b.worker;
        w.audio_output_enabled = true;
        w.test_deviceless_audio = true;
        w.audio_tracks[1] = audio_track(4, AudioCodec::Pcm);
        w.select_audio_index(1);
        assert!(w.audio_dec.is_some() && w.audio_out.is_some());
        b
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_track_where_nothing_decodes_is_reported() {
        let mut b = worker_with_audio(10.0);
        let w = &mut b.worker;
        w.audio_dec = Some(AudioDecoder::new(&audio_track(4, AudioCodec::Mp3)).unwrap());
        for i in 0..200 {
            w.play_audio_packet(&Packet {
                track_id: 4,
                kind: TrackKind::Audio,
                pts_secs: f64::from(i) * 0.024,
                dts_secs: f64::from(i) * 0.024,
                duration_secs: 0.024,
                is_keyframe: true,
                data: vec![0xe5; 600],
            });
            if i == 100 {
                assert_eq!(w.state.audio_error, None, "a rough patch is not");
            }
        }
        let why = w.state.audio_error.clone().expect("audio error");
        assert!(why.contains("can be decoded"), "{why}");
        assert_eq!(w.state.error, None, "not fatal");
    }

    /// Runs the stall watchdog over a window in which the clock was pinned.
    #[cfg(not(target_os = "android"))]
    fn trip_stall_watchdog(w: &mut Worker) {
        pump_until(w, "playback", |w| !w.buffering);
        w.clock_watch = None;
        w.check_audio_clock_stall();
        let watch = w.clock_watch.expect("watching");
        let (since, at) = (watch.since, watch.start);
        w.clock_watch = Some(ClockWatch {
            since: since - AUDIO_CLOCK_STALL_WINDOW,
            start: at + 0.01,
            ..watch
        });
        w.clock.set_paused(true);
        w.clock.set_time(at + 0.02);
        w.clock.set_paused(false);
        w.check_audio_clock_stall();
        assert!(w.audio_out.is_none(), "the stalled output is dropped");
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_seek_brings_back_audio_the_stall_watchdog_dropped() {
        let mut b = worker_with_audio(120.0);
        let tx = b.cmd_tx.clone();
        let w = &mut b.worker;
        trip_stall_watchdog(w);
        assert!(w.state.audio_error.clone().unwrap().contains("stalled"));
        // A burst of +10 s taps: one folded seek, and the sound is back
        // without switching the track.
        for _ in 0..4 {
            tx.send(EngineCommand::SeekRelative(10.0)).unwrap();
        }
        let _ = w.process_commands(None);
        assert!(w.audio_out.is_some(), "the seek reopened the output");
        assert_eq!(w.state.audio_error, None);
        assert!(w.audio_out.as_ref().unwrap().is_paused(), "buffering");
        // Each reopen is bounded: a device that really takes no audio stops
        // being retried after MAX_AUDIO_STALL_REOPENS.
        for _ in 1..MAX_AUDIO_STALL_REOPENS {
            trip_stall_watchdog(w);
            w.seek_to(w.position() + 10.0);
            assert!(w.audio_out.is_some());
        }
        trip_stall_watchdog(w);
        w.seek_to(w.position() + 10.0);
        assert!(w.audio_out.is_none(), "given up on the device");
        // Choosing a track still opens one, with fresh chances.
        w.select_audio_index(0);
        w.audio_tracks[1] = audio_track(4, AudioCodec::Pcm);
        w.select_audio_index(1);
        assert!(w.audio_out.is_some());
        assert_eq!(w.audio_stall_drops, 0);
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn rapid_back_to_back_seeks_reset_audio_and_clock_each_time() {
        let mut b = worker_with_audio(300.0);
        let w = &mut b.worker;
        pump_until(w, "playback", |w| !w.buffering);
        for i in 0..15 {
            let before = w.position();
            // Audio queued from before the seek, and a decoder in trouble.
            let frame = crate::AudioFrame {
                pts_secs: before,
                sample_rate: 48_000,
                channels: 2,
                samples: vec![0.1; 48_000],
            };
            w.audio_out.as_ref().unwrap().push_frame(&frame).unwrap();
            assert!(w.audio_out.as_ref().unwrap().buffered_secs() > 0.4);
            w.audio_decode_errors = MAX_AUDIO_DECODE_ERRORS - 1;
            // Not coalesced: each tap lands before the next one arrives.
            let _ = w.handle_command(EngineCommand::SeekRelative(10.0));
            let target = w.seek_floor.expect("seek floor");
            assert!(
                (target - before - 10.0).abs() < 0.05,
                "seek {i}: {before} -> {target}"
            );
            let out = w.audio_out.as_ref().expect("output kept");
            assert_eq!(out.buffered_secs(), 0.0, "seek {i}: stale audio dropped");
            assert!(out.is_paused(), "seek {i}: device held while buffering");
            assert!(w.clock.is_paused());
            assert!((w.clock.current_time() - target).abs() < 1e-3, "seek {i}");
            assert!((w.clock.audio_position() - target).abs() < 1e-3, "seek {i}");
            assert_eq!(w.audio_decode_errors, 0);
            // Half of them play a moment before the next tap.
            if i % 2 == 0 {
                pump_until(w, "playback after a seek", |w| !w.buffering);
                assert!(!w.clock.is_paused());
                assert!(!w.audio_out.as_ref().unwrap().is_paused());
            }
        }
        assert_eq!(w.state.audio_error, None);
    }

    #[test]
    fn running_dry_mid_stream_rebuffers_with_the_clock_stopped() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        while w.buffering {
            pump(w);
        }
        assert!(!w.clock.is_paused());
        // The network stalls: nothing queued, the last picture long gone.
        w.queue.clear();
        w.pending_video.clear();
        w.last_delivered_pts = Some(0.5);
        w.clock.set_time(1.0);
        assert!(w.starving());
        w.update_buffering();
        assert!(w.buffering && w.rebuffering);
        assert!(w.clock.is_paused(), "watch time stops while re-buffering");
        let held = w.position();
        thread::sleep(Duration::from_millis(30));
        assert_eq!(w.position(), held);
        w.refresh_state();
        assert!(w.state.buffering);
        assert!(w.dirty);
        // Paused playback never counts as starving.
        w.paused = true;
        assert!(!w.starving());
        w.paused = false;

        // Data comes back: buffering ends above the watermark.
        w.read_packet();
        w.update_buffering();
        assert!(w.buffering, "one picture is below the watermark");
        while w.queue.len() < REBUFFER_VIDEO_WATERMARK_FRAMES {
            w.read_packet();
        }
        w.update_buffering();
        assert!(!w.buffering && !w.rebuffering);
        assert!(!w.clock.is_paused());
        w.refresh_state();
        assert!(!w.state.buffering);

        // At the end of the stream there is nothing to wait for.
        w.queue.clear();
        w.demux_eos = true;
        assert!(!w.starving());
    }

    #[test]
    fn network_errors_reconnect_and_keep_the_tracks() {
        let selects = Arc::new(AtomicUsize::new(0));
        let mut demuxer = FakeDemuxer::new(10.0, Arc::clone(&selects));
        demuxer.fail_after = Some(30);
        let decoder = Box::new(FakeDecoder {
            dmabuf: false,
            fail: None,
            fail_msg: "",
            decodes: Arc::new(AtomicUsize::new(0)),
            floors: Arc::default(),
        });
        let config = EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: false,
            ..EngineConfig::default()
        };
        let mut b = build_worker(config, Box::new(demuxer), Some(decoder), None).expect("build");
        let w = &mut b.worker;
        // Pretend the source is remote: reopening yields a fresh demuxer.
        let reopened: Arc<Mutex<Vec<Seeks>>> = Arc::default();
        let attempts = Arc::new(AtomicUsize::new(0));
        let fail_reopens = Arc::new(AtomicUsize::new(0));
        {
            let reopened = Arc::clone(&reopened);
            let attempts = Arc::clone(&attempts);
            let fail_reopens = Arc::clone(&fail_reopens);
            let selects = Arc::clone(&selects);
            w.reopen = Some(Arc::new(move |_, _| {
                attempts.fetch_add(1, Ordering::SeqCst);
                if fail_reopens.load(Ordering::SeqCst) > 0 {
                    fail_reopens.fetch_sub(1, Ordering::SeqCst);
                    return Err(PlayerError::Network("HTTP 404 Not Found".into()));
                }
                let d = FakeDemuxer::new(10.0, Arc::clone(&selects));
                reopened.lock().unwrap().push(Arc::clone(&d.seeks));
                Ok((Box::new(d) as Box<dyn Demuxer>, None))
            }));
        }
        w.audio_index = Some(1);
        w.set_subtitle_source(SubtitleSource::Track(0), false);
        while w.buffering {
            pump(w);
        }
        // Play into the failure.
        w.clock.set_time(0.6);
        for _ in 0..200 {
            if w.reconnect.is_some() {
                break;
            }
            pump(w);
        }
        assert!(w.reconnect.is_some(), "a network error starts a reconnect");
        assert!(w.buffering, "the clock waits during the reconnect");
        assert!(w.clock.is_paused());
        assert!(!w.demux_eos, "a dropped connection is not the end");
        assert!(!w.wants_packet());
        assert!(w.state.error.is_none());
        assert!(!w.rebuffering_done());

        // The backoff has to pass first.
        assert!(!w.try_reconnect());
        w.reconnect.as_mut().unwrap().next_at = Instant::now();
        let selects_before = selects.load(Ordering::SeqCst);
        assert!(w.try_reconnect());
        assert_eq!(attempts.load(Ordering::SeqCst), 1);
        assert!(w.reconnect.is_none());
        // Diagnostics: one network re-buffer, ended by the reconnect seek.
        let r = w.diag.snap.rebuffer;
        assert_eq!(r.count, 1, "{r:?}");
        assert_eq!(r.last_cause, RebufferCause::Network);
        assert_eq!((r.reconnect_attempts, r.reconnect_successes), (1, 1));
        assert!(w.diag.rebuffer_since.is_none());
        // Same audio track and subtitles on the new connection, read from
        // the position being watched.
        assert_eq!(selects.load(Ordering::SeqCst), selects_before + 1);
        let seeks = reopened.lock().unwrap()[0].lock().unwrap().clone();
        assert_eq!(seeks.len(), 1);
        assert!((seeks[0] - w.position()).abs() < 1e-6, "{seeks:?}");
        assert!(w.buffering);
        for _ in 0..50 {
            pump(w);
        }
        assert!(!w.buffering, "playback resumes after reconnecting");
        assert!(!w.queue.is_empty() || w.last_delivered_pts.is_some());

        // A source that is gone gives up after the last attempt.
        w.demuxer = {
            let mut d = FakeDemuxer::new(10.0, Arc::clone(&selects));
            d.fail_after = Some(0);
            Box::new(d)
        };
        w.queue.clear();
        w.pending_video.clear();
        // Played on past the first loss: this one is new.
        w.outage = None;
        let position = w.position();
        fail_reopens.store(RECONNECT_BACKOFF.len(), Ordering::SeqCst);
        w.read_packet();
        assert!(w.reconnect.is_some());
        for _ in 0..RECONNECT_BACKOFF.len() {
            w.reconnect.as_mut().unwrap().next_at = Instant::now();
            assert!(w.try_reconnect());
        }
        assert!(w.reconnect.is_none());
        assert!(w.demux_eos);
        let error = w.state.error.clone().unwrap_or_default();
        assert!(error.contains("reconnect attempts failed"), "{error}");
        w.update_buffering();
        assert!(!w.buffering, "what is left plays out");
        // A lost connection is not the end of the film: the place is kept.
        for _ in 0..20 {
            pump(w);
        }
        assert!(w.halted && w.clock.is_paused());
        w.refresh_state();
        assert!(!w.state.ended);
        assert!((w.state.position_secs - position).abs() < 0.5);
    }

    /// Regression: a network that was gone for a quarter of a minute ended
    /// the film with an error.
    #[test]
    fn a_network_that_is_down_is_waited_for() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        w.reopen = Some(Arc::new(|_, _| {
            Err(PlayerError::Network("connect: no route".into()))
        }));
        w.connection_lost(&PlayerError::Network("connection reset".into()));
        let try_now = |w: &mut Worker| {
            w.reconnect.as_mut().unwrap().next_at = Instant::now();
            assert!(w.try_reconnect());
        };
        for _ in 0..RECONNECT_BACKOFF.len() * 3 {
            try_now(w);
            assert_eq!(w.reconnect.expect("goes on").attempts, 0);
        }
        assert!(w.buffering && w.state.error.is_none());
        w.refresh_state();
        assert!(w.state.offline, "the host can say so");
        // Not for ever.
        let long_ago = Instant::now().checked_sub(OFFLINE_PATIENCE);
        for _ in 0..RECONNECT_BACKOFF.len() {
            let r = w.reconnect.as_mut().unwrap();
            r.offline_since = Some(long_ago.expect("up for two minutes"));
            try_now(w);
        }
        assert!(w.reconnect.is_none() && w.state.error.is_some());
        assert!(server_answered(&PlayerError::Network(
            "a GET: HTTP 403 Forbidden".into()
        )));
        assert!(server_answered(&PlayerError::Demux("bad header".into())));
    }

    /// Regression: three seconds of film waited in the queues while the start
    /// waited for one and a half more.
    #[test]
    fn what_was_read_counts_for_a_start_and_not_after_a_stop() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        w.seek_to(2.0);
        assert_eq!(w.read_ahead_secs(), 0.0);
        w.last_video_read_pts = Some(1.5);
        assert_eq!(w.read_ahead_secs(), 0.0, "still on the way there");
        w.last_video_read_pts = Some(3.25);
        assert!((w.read_ahead_secs() - 1.25).abs() < 1e-6);
        w.rebuffering = true;
        assert_eq!(w.read_ahead_secs(), 0.0, "a reserve is waited for");
        (w.rebuffering, w.duration) = (false, 0.0);
        assert_eq!(w.read_ahead_secs(), 0.0, "a live stream");
    }

    /// Regression: on a line slower than the film every block that came was
    /// played at once, so the picture stopped every second or two.
    #[test]
    fn a_film_the_network_stopped_waits_for_more_each_time() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        w.start_lead_secs = 1.5;
        let stop = |w: &mut Worker| {
            w.buffering = false;
            w.rebuffering = false;
            w.apply_clock();
            let mut demuxer = FakeDemuxer::new(10.0, Arc::default());
            demuxer.slow_read = Some(crate::io::net::READ_STALL);
            w.demuxer = Box::new(demuxer);
            let at = w.position();
            w.read_packet();
            assert!(w.buffering && w.rebuffering && w.position() - at < 0.1);
            w.last_stall = Some(Instant::now());
            w.wanted_lead().0
        };
        assert_eq!(w.wanted_lead(), (1.5, START_LEAD_MAX_WAIT), "the start");
        assert_eq!(
            [stop(w), stop(w), stop(w), stop(w)],
            [4.0, 10.0, 20.0, 20.0]
        );
        // A seek is no stop, and a long good stretch is forgiven.
        w.seek_to(2.0);
        assert_eq!(w.wanted_lead().0, 1.5);
        w.last_stall = Instant::now().checked_sub(STALL_MEMORY);
        w.buffering = false;
        w.start_rebuffering(RebufferCause::VideoStarved);
        assert_eq!(w.wanted_lead().0, 4.0);
    }

    /// Has every reopen of `w` deliver a fake 10 s clip changed by `with`;
    /// counts them.
    fn reopen_as(
        w: &mut Worker,
        with: impl Fn(&mut FakeDemuxer) + Send + Sync + 'static,
    ) -> Arc<AtomicUsize> {
        let reopens = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&reopens);
        w.reopen = Some(Arc::new(move |_, _| {
            count.fetch_add(1, Ordering::SeqCst);
            let mut d = FakeDemuxer::new(10.0, Arc::default());
            with(&mut d);
            Ok((Box::new(d) as Box<dyn Demuxer>, None))
        }));
        reopens
    }

    /// [`pump_until`], with no wait before reconnects.
    fn pump_reconnecting(w: &mut Worker, what: &str, mut done: impl FnMut(&Worker) -> bool) {
        pump_until(w, what, |w| done(w) || w.reconnect.is_some());
        for _ in 0..20 {
            if done(w) {
                return;
            }
            if let Some(r) = w.reconnect.as_mut() {
                r.next_at = Instant::now();
            }
            pump(w);
            pump_until(w, what, |w| done(w) || w.reconnect.is_some());
        }
        panic!("{what} never happened: reconnecting without end");
    }

    /// Regression: a server that opens and seeks but cannot deliver one part
    /// of the file was reconnected to for ever, and its error then counted
    /// as the end of the film.
    #[test]
    fn a_place_that_never_loads_ends_in_an_error_with_the_position_kept() {
        let mut demuxer = FakeDemuxer::new(10.0, Arc::default());
        demuxer.fail_after = Some(40);
        let decoder = Some(fake_decoder() as Box<dyn VideoDecoder>);
        let mut b = build_worker(plain_config(), Box::new(demuxer), decoder, None).expect("build");
        let w = &mut b.worker;
        let reopens = reopen_as(w, |d| d.fail_after = Some(40));
        pump_reconnecting(w, "the error", |w| w.state.error.is_some());
        assert_eq!(reopens.load(Ordering::SeqCst), RECONNECT_BACKOFF.len());
        let deadline = Instant::now() + TIMEOUT;
        while !w.halted && Instant::now() < deadline {
            pump(w);
            thread::sleep(Duration::from_millis(1));
        }
        assert!(w.halted, "what was read plays out, then the clock waits");
        w.refresh_state();
        assert!(!w.state.ended, "not the end of the film");
        let at = w.state.position_secs;
        assert!((1.0..2.5).contains(&at), "{at}");

        // A seek past it plays on.
        w.demuxer = Box::new(FakeDemuxer::new(10.0, Arc::default()));
        assert!(w.seek_to(6.0));
        pump_until(w, "a picture past the bad place", |w| {
            w.last_delivered_pts.is_some()
        });
        assert_eq!(w.state.error, None);
        assert!(!w.halted && !w.cut_short);
    }

    /// A connection that keeps dropping but brings the film forward each
    /// time is reconnected to as often as it takes.
    #[test]
    fn drops_with_progress_in_between_keep_their_attempts() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        w.reopen = Some(Arc::new(|_, _| Err(PlayerError::Network("offline".into()))));
        let lost = PlayerError::Network("connection reset".into());
        for n in 1..=5 {
            w.last_video_read_pts = Some(f64::from(n) * 1.5);
            w.connection_lost(&lost);
            assert_eq!(w.reconnect.take().expect("reconnects").attempts, 0);
            w.outage.as_mut().unwrap().attempts = 2;
        }
        w.connection_lost(&lost);
        assert_eq!(w.reconnect.expect("the last attempt").attempts, 2);
        assert_eq!(w.state.error, None);
    }

    /// Regression: a live channel opened again starts at 0, and everything
    /// before the old position (an hour in: an hour) was not shown.
    #[test]
    fn a_live_stream_goes_on_from_its_new_start_after_a_reconnect() {
        let live = |d: &mut FakeDemuxer| {
            d.live = true;
            d.info.duration_secs = 0.0;
        };
        let mut demuxer = FakeDemuxer::new(10.0, Arc::default());
        live(&mut demuxer);
        demuxer.fail_after = Some(40);
        let decoder = Some(fake_decoder() as Box<dyn VideoDecoder>);
        let mut b = build_worker(plain_config(), Box::new(demuxer), decoder, None).expect("build");
        let w = &mut b.worker;
        reopen_as(w, live);
        pump_until(w, "playback", |w| !w.buffering);
        // An hour into the channel.
        w.clock.set_time(3600.0);
        pump_reconnecting(w, "the new connection", |w| w.position() < 1.0);
        pump_until(w, "a picture", |w| w.last_delivered_pts.is_some());
        assert!(w.last_delivered_pts.unwrap() < 1.0);
        assert!(!w.buffering);
    }

    /// Regression: HLS and DASH tell a track's real format only once it is
    /// selected; its decoder was built from the guess in the list: silence.
    #[test]
    fn a_track_whose_format_is_learned_on_selection_is_heard() {
        let guess = AudioTrackInfo {
            sample_rate: 0,
            channels: 0,
            ..audio_track(4, AudioCodec::Aac)
        };
        let real = audio_track(4, AudioCodec::Pcm);
        let teach = {
            let (guess, real) = (guess.clone(), real.clone());
            move |d: &mut FakeDemuxer| {
                d.info.audio_tracks[1] = guess.clone();
                d.learns = Some(real.clone());
            }
        };
        let mut demuxer = FakeDemuxer::new(10.0, Arc::default());
        teach(&mut demuxer);
        // As the engine sees an HEVC stream.
        let demuxer = crate::demux::dovi_probe::DoviProbe::around(Box::new(demuxer));
        let decoder = Some(fake_decoder() as Box<dyn VideoDecoder>);
        let mut b = build_worker(plain_config(), demuxer, decoder, None).expect("build");
        let w = &mut b.worker;
        w.audio_output_enabled = true;
        #[cfg(not(target_os = "android"))]
        {
            w.test_deviceless_audio = true;
        }
        assert_eq!(w.audio_tracks[1], guess);
        w.select_audio_index(1);
        assert!(w.audio_dec.is_some(), "{:?}", w.state.audio_error);
        assert_eq!(w.audio_tracks[1], real);
        assert_eq!(w.state.audio_tracks[1], real, "the host sees it too");

        // The other host of a reconnect may have it in another format.
        let other = AudioTrackInfo {
            channels: 1,
            ..real.clone()
        };
        let mut again = FakeDemuxer::new(10.0, Arc::default());
        teach(&mut again);
        again.learns = Some(other.clone());
        w.demuxer = Box::new(again);
        w.restore_tracks();
        assert_eq!(w.audio_tracks[1], other);
        assert!(w.audio_dec.is_some());

        // Chosen at the start because the default track has no decoder.
        let mut demuxer = FakeDemuxer::new(10.0, Arc::default());
        demuxer.learns = Some(real.clone());
        let mut tracks = [undecodable(2), audio_track(4, AudioCodec::Aac)];
        let clock = Arc::new(MasterClock::new());
        let output = AudioOutputConfig::default();
        let dsp = AudioDspSettings::default();
        let opened = open_audio(&mut tracks, Some(0), &mut demuxer, &clock, output, dsp).unwrap();
        assert_eq!(opened.index, Some(1));
        assert_eq!(tracks[1], real);
    }

    /// Regression: Pause while a title opened left the spinner until Play.
    #[test]
    fn pausing_before_the_first_picture_still_shows_it() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        assert!(w.last_delivered_pts.is_none());
        w.set_paused(true);
        pump_until(w, "the first picture", |w| {
            w.last_delivered_pts.is_some() && !w.buffering
        });
        assert!(w.paused && w.clock.is_paused());
        assert!(!w.preview_pending);
    }

    /// Regression: choosing the subtitle track already on dropped the lines
    /// read so far.
    #[test]
    fn choosing_the_same_subtitles_again_keeps_the_line_on_screen() {
        let (mut b, seeks, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        assert_eq!(w.subtitle_source, SubtitleSource::Track(0));
        pump_until(w, "the line", |w| {
            w.active_subtitle_all(0.5).0.as_deref() == Some("Embedded line")
        });
        w.set_subtitle_source(SubtitleSource::Track(0), true);
        let shown = w.active_subtitle_all(0.5).0;
        assert_eq!(shown.as_deref(), Some("Embedded line"));
        assert!(take(&seeks).is_empty());
    }

    const TALK_TRACK: u32 = 8;

    /// The fake clip, in which somebody speaks: at 2, 4, 5.5 and 9 s.
    fn talking_clip() -> FakeDemuxer {
        let mut clip = FakeDemuxer::new(20.0, Arc::default());
        let track = sub_track(TALK_TRACK, SubtitleCodec::Srt, &[]);
        clip.info.subtitle_tracks.push(track);
        for (id, from, lasts, text) in [
            (TALK_TRACK, 2.0, 1.0, "First"),
            (SUB_TRACK, 3.2, 0.6, "Chosen"),
            (TALK_TRACK, 4.0, 1.0, "Second"),
            (SUB_TRACK, 5.1, 0.3, "Chosen too"),
            (TALK_TRACK, 5.5, 2.0, "Third"),
            (TALK_TRACK, 9.0, 1.0, "Fourth"),
        ] {
            let at = clip.packets.partition_point(|p| p.pts_secs < from);
            let line = sub_packet(id, from, lasts, text.into());
            clip.packets.insert(at, line);
        }
        clip
    }

    /// A worker on it that has come to 4.6 s, with no subtitles or the other track `chosen`.
    fn talking_worker(chosen: bool) -> (BuiltWorker, Seeks, Arc<Mutex<Vec<Option<u32>>>>) {
        talking_worker_on(talking_clip(), chosen)
    }

    fn talking_worker_on(
        clip: FakeDemuxer,
        chosen: bool,
    ) -> (BuiltWorker, Seeks, Arc<Mutex<Vec<Option<u32>>>>) {
        let (seeks, besides) = (Arc::clone(&clip.seeks), Arc::clone(&clip.besides));
        let decoder = Box::new(FakeDecoder {
            dmabuf: false,
            fail: None,
            fail_msg: "",
            decodes: Arc::default(),
            floors: Arc::default(),
        });
        let config = Fake::new(20.0).config;
        let mut b = build_worker(config, Box::new(clip), Some(decoder), None).expect("build");
        if !chosen {
            b.worker.set_subtitle_source(SubtitleSource::Off, false);
        }
        let line = chosen.then(|| "Embedded line".to_owned());
        assert_eq!(said_at(&mut b.worker, 4.6), line);
        take(&seeks);
        (b, seeks, besides)
    }

    /// What is on screen once the film has come to `at`.
    fn said_at(w: &mut Worker, at: f64) -> Option<String> {
        pump_until(w, "the start", |w| !w.buffering);
        w.clock.set_time(at);
        pump_until(w, "the pictures there", |w| {
            w.last_video_read_pts.is_some_and(|p| p >= at)
        });
        w.refresh_state();
        w.state.subtitle_text.clone()
    }

    fn ask(b: &mut BuiltWorker, cmd: EngineCommand) {
        b.cmd_tx.send(cmd).unwrap();
        assert!(matches!(b.worker.poll_commands(), Flow::Continue));
    }

    fn again(from: Option<f64>, lines: Lines) -> EngineCommand {
        EngineCommand::Again(Again {
            from,
            until: 4.6,
            lines,
        })
    }

    #[test]
    fn what_was_said_is_said_again_with_its_lines_and_then_they_are_gone() {
        let (mut b, seeks, _) = talking_worker(false);
        ask(&mut b, again(Some(1.9), Lines::Track(TALK_TRACK)));
        assert_eq!(take(&seeks), [1.9]);
        let w = &mut b.worker;
        assert_eq!(said_at(w, 2.5).as_deref(), Some("First"));
        assert!(w.state.saying_again);
        assert_eq!(w.state.selected_subtitle_id, None, "nobody chose them");
        assert_eq!(said_at(w, 3.5), None);
        assert!(w.state.saying_again);
        let last = said_at(w, 4.8);
        assert_eq!(last.as_deref(), Some("Second"), "to the end of the line");
        assert_eq!(said_at(w, 5.2), None);
        assert!(!w.state.saying_again);
        assert_eq!(said_at(w, 6.0), None);
        assert!(take(&seeks).is_empty(), "the film was not read again");
    }

    /// Blu-ray subtitles: one packet shows a line, another takes it away.
    #[test]
    fn lines_that_are_pictures_are_said_again_too() {
        use crate::subs::pgs::tests::{clear_display_set, white_display_set};
        const PICTURES: u32 = 9;
        let mut clip = talking_clip();
        let track = sub_track(PICTURES, SubtitleCodec::Pgs, &[]);
        clip.info.subtitle_tracks.push(track);
        for (at, set) in [
            (2.0, white_display_set()),
            (3.0, clear_display_set()),
            (4.0, white_display_set()),
            (5.0, clear_display_set()),
            (5.5, white_display_set()),
        ] {
            let i = clip.packets.partition_point(|p| p.pts_secs < at);
            clip.packets.insert(i, sub_packet(PICTURES, at, 0.0, set));
        }
        let (mut b, seeks, _) = talking_worker_on(clip, false);
        ask(&mut b, again(Some(1.9), Lines::Track(PICTURES)));
        let mut shown = |at| {
            said_at(&mut b.worker, at);
            let s = &b.worker.state;
            (s.subtitle_bitmap_id != 0, s.saying_again)
        };
        assert_eq!(shown(2.5), (true, true));
        assert_eq!(shown(3.5), (false, true));
        assert_eq!(shown(4.8), (true, true), "to the end of the line");
        assert_eq!(shown(5.2), (false, false));
        assert_eq!(shown(6.0), (false, false));
        assert_eq!(take(&seeks), [1.9]);
    }

    #[test]
    fn the_subtitles_that_were_on_are_there_again_after_the_last_lines() {
        let (mut b, seeks, _) = talking_worker(true);
        ask(&mut b, again(Some(1.9), Lines::Track(TALK_TRACK)));
        let w = &mut b.worker;
        assert_eq!(said_at(w, 2.5).as_deref(), Some("First"));
        assert_eq!(w.state.selected_subtitle_id, Some(SUB_TRACK));
        assert_eq!(said_at(w, 3.5), None, "one or the other");
        assert_eq!(said_at(w, 5.2).as_deref(), Some("Chosen too"));
        assert_eq!(take(&seeks), [1.9]);
    }

    #[test]
    fn the_last_lines_stay_for_a_step_and_go_with_a_jump() {
        let (mut b, seeks, besides) = talking_worker(false);
        ask(&mut b, again(Some(3.9), Lines::Track(TALK_TRACK)));
        // Further back once more: the same end.
        ask(&mut b, again(Some(1.9), Lines::Track(TALK_TRACK)));
        assert_eq!(said_at(&mut b.worker, 2.5).as_deref(), Some("First"));
        // Within them, and the lines are read from there.
        ask(&mut b, EngineCommand::SeekAbsolute(3.8));
        assert_eq!(said_at(&mut b.worker, 4.2).as_deref(), Some("Second"));
        assert_eq!(take(&besides), [Some(TALK_TRACK); 2]);
        ask(&mut b, EngineCommand::SeekAbsolute(5.4));
        assert_eq!(said_at(&mut b.worker, 6.0), None);
        assert!(!b.worker.state.saying_again);
        assert_eq!(take(&besides), [None], "nobody reads them any more");
        assert_eq!(take(&seeks), [3.9, 1.9, 3.8, 5.4]);
    }

    #[test]
    fn choosing_subtitles_ends_the_last_lines() {
        let (mut b, _, _) = talking_worker(false);
        for choice in [
            EngineCommand::SelectSubtitle(None),
            EngineCommand::SetSubtitleEnabled(true),
            EngineCommand::ToggleSubtitles,
        ] {
            ask(&mut b, again(Some(1.9), Lines::Track(TALK_TRACK)));
            assert_eq!(said_at(&mut b.worker, 2.5).as_deref(), Some("First"));
            ask(&mut b, choice.clone());
            assert_eq!(said_at(&mut b.worker, 2.6), None, "{choice:?}");
            assert!(!b.worker.state.saying_again);
        }
    }

    #[test]
    fn lines_that_came_late_are_shown_from_where_the_film_is() {
        let name = format!("veylo-lines-{}.srt", std::process::id());
        let file = std::env::temp_dir().join(name);
        std::fs::write(&file, "1\n00:00:02,000 --> 00:00:03,000\nFrom a file\n").unwrap();
        let (mut b, seeks, besides) = talking_worker(false);
        ask(&mut b, EngineCommand::SeekAbsolute(1.0));
        assert_eq!(said_at(&mut b.worker, 1.2), None);
        take(&seeks);
        // (Made for a copy that begins half a second later.)
        let pace = Pace {
            rate: 1.0,
            shift: 0.5,
        };
        let path = file.clone();
        ask(
            &mut b,
            again(None, Lines::File(SubtitleFile { path, pace })),
        );
        assert_eq!(said_at(&mut b.worker, 2.3), None);
        let said = said_at(&mut b.worker, 3.3);
        assert_eq!(said.as_deref(), Some("From a file"));
        assert_eq!(said_at(&mut b.worker, 4.7), None);
        assert!(!b.worker.state.saying_again);
        assert!(!b.worker.state.has_external_subtitle, "for this once");
        assert!(take(&seeks).is_empty() && take(&besides).is_empty());
        // One that cannot be read costs nothing but its lines.
        let missing = Lines::File(PathBuf::from("no such.srt").into());
        ask(&mut b, again(Some(1.9), missing));
        assert_eq!(take(&seeks), [1.9]);
        assert_eq!(said_at(&mut b.worker, 2.5), None);
        // The file loaded before, though it is off.
        let loaded = EngineCommand::LoadExternalSubtitle(file.clone().into());
        ask(&mut b, loaded);
        while b.worker.external_load.is_some() {
            b.worker.poll_external_load();
        }
        ask(&mut b, EngineCommand::SetSubtitleEnabled(false));
        ask(&mut b, again(Some(1.9), Lines::Loaded));
        let said = said_at(&mut b.worker, 2.5);
        assert_eq!(said.as_deref(), Some("From a file"));
        assert!(!b.worker.state.subtitle_enabled);
        let _ = std::fs::remove_file(file);
    }

    #[test]
    fn the_last_lines_outlive_a_lost_connection() {
        let (mut b, _, _) = talking_worker(false);
        ask(&mut b, again(Some(1.9), Lines::Track(TALK_TRACK)));
        assert_eq!(said_at(&mut b.worker, 2.5).as_deref(), Some("First"));
        let w = &mut b.worker;
        w.reopen = Some(Arc::new(|_, _| Ok((Box::new(talking_clip()) as _, None))));
        w.connection_lost(&PlayerError::Network("connection reset".into()));
        w.reconnect.as_mut().expect("reconnecting").next_at = Instant::now();
        assert!(w.try_reconnect());
        assert_eq!(said_at(w, 4.3).as_deref(), Some("Second"));
    }

    /// Regression: the clip a service answers with while it is busy took the
    /// film's place after a break, was at its end at once, and the next
    /// episode began.
    #[test]
    fn a_far_shorter_file_is_not_the_film_that_broke_off() {
        let (mut b, _, _, selects) = manual_worker(3000.0);
        let w = &mut b.worker;
        pump_until(w, "playback", |w| !w.buffering);
        w.reopen = Some(Arc::new(move |_, _| {
            let clip = FakeDemuxer::new(10.0, Arc::clone(&selects));
            Ok((Box::new(clip) as Box<dyn Demuxer>, None))
        }));
        w.connection_lost(&PlayerError::Network("connection reset".into()));
        let position = w.position();
        for _ in 0..RECONNECT_BACKOFF.len() {
            w.reconnect.as_mut().expect("reconnecting").next_at = Instant::now();
            assert!(w.try_reconnect());
        }
        w.refresh_state();
        assert!(!w.state.ended, "that was not the end of the film");
        assert!(w.state.error.is_some());
        assert!((w.state.position_secs - position).abs() < 0.5);
        assert!(same_film(3000.0, 2990.0) && same_film(0.0, 10.0) && same_film(3000.0, 0.0));
        assert!(!same_film(3000.0, 10.0));
    }

    /// The fake clip with each packet's bytes read from a server first, the
    /// way a container demuxer does.
    struct NetDemuxer {
        clip: FakeDemuxer,
        net: crate::io::http::HttpRangeReader,
    }

    /// Bytes per packet of [`NetDemuxer`].
    const NET_PACKET: usize = 4096;

    impl Demuxer for NetDemuxer {
        fn info(&self) -> &MediaInfo {
            self.clip.info()
        }
        fn next_packet(&mut self) -> Result<Option<Packet>> {
            let at = (self.clip.pos * NET_PACKET) as u64;
            // Past the sample whatever comes of it, like the MP4 demuxer.
            let packet = self.clip.next_packet()?;
            std::io::Seek::seek(&mut self.net, std::io::SeekFrom::Start(at))?;
            std::io::Read::read_exact(&mut self.net, &mut [0; NET_PACKET])?;
            Ok(packet)
        }
        fn seek(&mut self, time_secs: f64) -> Result<()> {
            self.clip.seek(time_secs)
        }
    }

    /// Regression: while a read hung, seek and pause were ignored for up to
    /// a minute and nothing said that playback was waiting.
    #[test]
    fn a_silent_server_shows_buffering_and_leaves_the_controls_working() {
        use crate::io::test_server::{ServerOptions, TestServer};
        let clip = FakeDemuxer::new(10.0, Arc::default());
        let bytes = vec![0; clip.packets.len() * NET_PACKET];
        let server = TestServer::start(vec![("/v", bytes)], ServerOptions::default());
        // Every answer stops after 2 s of film, for longer than the test.
        let state = &server.state;
        state.stall_after.store(50 * NET_PACKET, Ordering::SeqCst);
        state.stall_secs.store(60, Ordering::SeqCst);
        let config = plain_config();
        let http = crate::io::http::HttpConfig {
            block_size: NET_PACKET,
            cancel: Some(config.cancel.clone()),
            ..Default::default()
        };
        let net = crate::io::http::HttpRangeReader::open(&server.url("/v"), http).unwrap();
        let demuxer = Box::new(NetDemuxer { clip, net });
        let (handle, frames, _states) =
            launch(config, demuxer, Some(fake_decoder()), None).expect("launch");
        frame_where(&frames, "the first picture", |_| true);
        let st = wait_for(&handle, "buffering", |s| s.buffering);
        assert_eq!(st.error, None);

        // What is loaded can still be watched.
        let asked = Instant::now();
        handle.send(EngineCommand::SeekAbsolute(0.4)).unwrap();
        frame_where(&frames, "the seek", |f| (0.39..0.6).contains(&f.pts_secs()));
        assert!(
            asked.elapsed() < Duration::from_secs(1),
            "{:?}",
            asked.elapsed()
        );
        // Again in the silence: pause, then back once more.
        wait_for(&handle, "buffering again", |s| s.buffering);
        thread::sleep(Duration::from_millis(800));
        let asked = Instant::now();
        handle.set_paused(true).unwrap();
        let st = wait_for(&handle, "the pause", |s| s.paused);
        assert!(asked.elapsed() < Duration::from_secs(1));
        // The clock did not run on in the silence.
        assert!((0.4..1.0).contains(&st.position_secs), "{st:?}");
        assert_eq!((st.error, st.warning), (None, None));
        let asked = Instant::now();
        drop(handle);
        assert!(asked.elapsed() < Duration::from_secs(1));
    }

    /// Regression: with the reading on the engine's thread a line slower than
    /// the film held up the pictures that were there already, 4K at half its
    /// rate.
    #[test]
    fn a_read_that_waits_does_not_hold_the_pictures_up() {
        /// Its 40th read takes long; when it did.
        struct Waits(FakeDemuxer, usize, Arc<Mutex<Option<(Instant, Instant)>>>);
        impl Demuxer for Waits {
            fn info(&self) -> &MediaInfo {
                self.0.info()
            }
            fn next_packet(&mut self) -> Result<Option<Packet>> {
                self.1 += 1;
                if self.1 == 40 {
                    let began = Instant::now();
                    thread::sleep(Duration::from_millis(1500));
                    *self.2.lock().unwrap() = Some((began, Instant::now()));
                }
                self.0.next_packet()
            }
            fn seek(&mut self, time_secs: f64) -> Result<()> {
                self.0.seek(time_secs)
            }
        }
        // (Nothing is there; it is what a stream from the network gets.)
        let config = EngineConfig {
            source: "http://127.0.0.1:9/film.mkv".into(),
            ..plain_config()
        };
        let wait = Arc::default();
        let clip = Waits(FakeDemuxer::new(20.0, Arc::default()), 0, Arc::clone(&wait));
        let (handle, frames, _states) =
            launch(config, Box::new(clip), Some(fake_decoder()), None).expect("launch");
        let mut shown = Vec::new();
        while wait.lock().unwrap().is_none() {
            if frames.recv_timeout(Duration::from_millis(20)).is_ok() {
                shown.push(Instant::now());
            }
            assert!(shown.len() < 100, "the read never waited");
        }
        let (began, ended) = wait.lock().unwrap().unwrap();
        // A few were on their way to the host before.
        let meanwhile = shown.iter().filter(|t| (began..ended).contains(t)).count();
        assert!(meanwhile > FRAME_CHANNEL_DEPTH + 6, "{meanwhile}");
        drop(handle);
    }

    #[test]
    fn a_packet_that_arrives_wakes_the_engine() {
        let (mut b, _, _, _) = manual_worker(2.0);
        let w = &mut b.worker;
        let mut clip = FakeDemuxer::new(2.0, Arc::default());
        clip.slow_read = Some(Duration::from_millis(80));
        w.demuxer = ReadAhead::around(Box::new(clip), CancelToken::new(), Most::NETWORK);
        let began = Instant::now();
        assert!(!w.read_packet(), "none ready");
        assert!(w.packet_awaited && w.pending_video.is_empty());
        let woken = w.sleep_for(Duration::from_secs(20));
        assert!(matches!(woken, Err(RecvTimeoutError::Timeout)));
        assert!(began.elapsed() < Duration::from_secs(10));
        assert!(w.read_packet());
        assert!(!w.packet_awaited);
        assert!(!w.queue.is_empty() || !w.pending_video.is_empty());
        // A command does too.
        b.cmd_tx.send(EngineCommand::Pause).unwrap();
        w.packet_awaited = true;
        assert!(w.sleep_for(Duration::from_secs(20)).is_ok());
    }

    #[test]
    fn a_read_given_up_half_way_is_followed_by_a_seek_to_the_same_place() {
        struct Lost(FakeDemuxer, bool);
        impl Demuxer for Lost {
            fn info(&self) -> &MediaInfo {
                self.0.info()
            }
            fn next_packet(&mut self) -> Result<Option<Packet>> {
                assert!(!self.1, "read from nowhere");
                self.0.next_packet()
            }
            fn needs_seek(&self) -> bool {
                self.1
            }
            fn seek(&mut self, time_secs: f64) -> Result<()> {
                self.1 = false;
                self.0.seek(time_secs)
            }
        }
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        w.seek_to(4.5);
        let clip = FakeDemuxer::new(10.0, Arc::default());
        let seeks = Arc::clone(&clip.seeks);
        w.demuxer = Box::new(Lost(clip, true));
        assert!(w.read_packet());
        let sought = take(&seeks);
        assert!(
            matches!(sought[..], [at] if (at - 4.5).abs() < 0.01),
            "{sought:?}"
        );
        assert!(w.read_packet());
        assert!(take(&seeks).is_empty(), "once");
    }

    #[test]
    fn with_no_packet_on_its_way_the_film_waits_at_once() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        pump_until(w, "a picture", |w| {
            !w.buffering && w.last_delivered_pts.is_some()
        });
        w.queue.clear();
        w.pending_video.clear();
        let last = w.last_delivered_pts.unwrap();
        // (By hand, however long the machine takes.)
        w.clock.set_paused(true);
        w.clock.set_time(last + 0.1);
        assert!(w.starving_cause().is_none(), "it may be a slow decoder");
        w.packet_awaited = true;
        assert!(w.starving_cause().is_some());
        w.clock.set_time(last + 0.01);
        assert!(w.starving_cause().is_none(), "the last one is on");
        w.packet_awaited = false;
        w.clock.set_time(last + 0.4);
        assert!(w.starving_cause().is_some());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn a_film_does_not_jump_to_where_its_sound_begins() {
        let mut b = worker_with_audio(60.0);
        let w = &mut b.worker;
        pump_until(w, "a picture", |w| w.last_delivered_pts.is_some());
        w.clock.set_paused(true);
        let at = w.position();
        for (n, late) in [12.0, 12.1].into_iter().enumerate() {
            w.play_audio_packet(&Packet {
                track_id: 4,
                kind: TrackKind::Audio,
                pts_secs: at + late,
                dts_secs: at + late,
                duration_secs: 0.1,
                is_keyframe: true,
                data: vec![0; 4 * 4800],
            });
            let queued = w.audio_out.as_ref().unwrap().buffered_secs();
            assert!((queued - late - 0.1).abs() < 0.2, "{n}: {queued}");
        }
    }

    #[test]
    fn local_demux_errors_still_end_the_stream() {
        let (mut b, _, _, _) = manual_worker(2.0);
        let w = &mut b.worker;
        assert!(w.reopen.is_none(), "local sources do not reconnect");
        w.demuxer = {
            let mut d = FakeDemuxer::new(2.0, Arc::new(AtomicUsize::new(0)));
            d.fail_after = Some(0);
            Box::new(d)
        };
        w.read_packet();
        assert!(w.demux_eos);
        assert!(w.reconnect.is_none());
        assert!(w
            .state
            .error
            .as_deref()
            .unwrap_or("")
            .contains("connection reset"));
        assert!(is_network_error(&PlayerError::Network(String::new())));
        assert!(!is_network_error(&PlayerError::Demux(String::new())));
    }

    #[test]
    fn undecodable_audio_selection_sets_audio_error() {
        let (mut b, _, _, _) = manual_worker(2.0);
        let w = &mut b.worker;
        assert_eq!(w.state.audio_error, None);
        w.audio_output_enabled = true;
        w.audio_tracks[1] = undecodable(4);
        w.select_audio_index(1);
        let audio_error = w.state.audio_error.clone().expect("audio error");
        assert!(audio_error.contains("cannot be decoded"), "{audio_error}");
        assert_eq!(w.state.error, None, "audio trouble is not fatal");
        assert!(w.audio_dec.is_none());
        w.refresh_state();
        assert!(
            w.state.audio_error.is_some(),
            "kept until audio works again"
        );
    }

    #[test]
    fn external_sup_bitmaps_are_shown() {
        let (mut b, _, _, _) = manual_worker(30.0);
        let w = &mut b.worker;
        let engine =
            SubtitleEngine::from_file_bytes(crate::subs::pgs::tests::sample_sup(), Some("sup"))
                .expect("sup");
        w.external_subs = Some(engine);
        w.set_subtitle_source(SubtitleSource::External, false);
        assert!(w.active_subtitle_bitmap(5.0).is_none());
        let bitmap = w.active_subtitle_bitmap(10.5).expect("external PGS bitmap");
        assert_eq!((bitmap.x, bitmap.y), (100, 900));
        assert!(w.active_subtitle_bitmap(12.5).is_none());
        // Shared with the handle like an embedded track's.
        w.clock.set_time(10.5);
        w.refresh_state();
        assert_ne!(w.state.subtitle_bitmap_id, 0);
        assert!(lock_state(&b.bitmap).is_some());
        // The handle shares the cached picture: no pixel copy.
        let shared = w.active_subtitle_bitmap_arc(10.5).expect("shared bitmap");
        assert_eq!(shared.id, w.state.subtitle_bitmap_id);
        let published = lock_state(&b.bitmap).clone().expect("published bitmap");
        assert!(Arc::ptr_eq(&published, &shared));
        assert!(w.active_subtitle_bitmap_arc(12.5).is_none());
    }

    #[test]
    fn decode_guard_uses_the_p95_and_keeps_hardware_guarded_with_one_picture() {
        let stats = |p50: f32, p95: f32| crate::diag::WindowStats {
            p50,
            p95,
            max: p95,
            mean: p50,
            n: 30,
        };
        let close = |d: Duration, want_ms: f64| {
            let got = d.as_secs_f64() * 1000.0;
            assert!((got - want_ms).abs() < 0.01, "{got} ms, want {want_ms} ms");
        };
        let slow_tail = stats(3.0, 9.0);
        // The p95 (not the median) plus the spin, within 35 % of a 24p frame.
        close(decode_guard_for(3, false, false, 41.7, &slow_tail), 11.0);
        close(
            decode_guard_for(3, false, false, 41.7, &stats(3.0, 30.0)),
            41.7 * 0.35,
        );
        close(
            decode_guard_for(3, false, false, 16.7, &slow_tail),
            16.7 * 0.35,
        );
        close(
            decode_guard_for(3, false, false, f32::NAN, &stats(3.0, 40.0)),
            25.0,
        );
        // Software with one picture: decoding is what keeps the queue fed.
        assert_eq!(
            decode_guard_for(1, false, false, 41.7, &slow_tail),
            PRESENT_SPIN
        );
        // Hardware only hands the packet over: the guard stays.
        close(decode_guard_for(1, false, true, 41.7, &slow_tail), 11.0);
        // ... but not without headroom (one 60p picture), frozen, or blind.
        assert_eq!(
            decode_guard_for(1, false, true, 16.7, &slow_tail),
            PRESENT_SPIN
        );
        assert_eq!(
            decode_guard_for(3, true, true, 41.7, &slow_tail),
            PRESENT_SPIN
        );
        let none = crate::diag::WindowStats {
            n: 0,
            ..stats(0.0, 0.0)
        };
        assert_eq!(decode_guard_for(3, false, true, 41.7, &none), PRESENT_SPIN);
        assert_eq!(
            decode_guard_for(3, false, true, 41.7, &stats(3.0, f32::NAN)),
            PRESENT_SPIN
        );
    }

    #[test]
    fn container_frame_rate_is_reported_for_display_matching() {
        let (b, _, _, _) = manual_worker(2.0);
        assert_eq!(b.worker.state.video_fps, FPS);
        assert_eq!(EngineState::default().video_fps, 0.0);
        assert_eq!(nominal_fps(23.976), 23.976);
        for junk in [0.0, -24.0, f64::NAN, f64::INFINITY, 5000.0] {
            assert_eq!(nominal_fps(junk), 0.0, "{junk}");
        }
    }

    /// Turns the first `busy` packets away (no free input buffer), then
    /// decodes one picture per packet, logging their times.
    struct BusyDecoder {
        busy: usize,
        decoded: Arc<Mutex<Vec<f64>>>,
    }

    impl VideoDecoder for BusyDecoder {
        fn name(&self) -> &str {
            "busy"
        }
        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            if self.busy > 0 {
                self.busy -= 1;
                return Err(PlayerError::Io(std::io::ErrorKind::WouldBlock.into()));
            }
            self.decoded.lock().unwrap().push(packet.pts_secs);
            Ok(vec![cpu_frame(packet.pts_secs)])
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn turned_away_packets_are_retried_first_without_errors() {
        let decoded: Arc<Mutex<Vec<f64>>> = Arc::default();
        let decoder = Box::new(BusyDecoder {
            busy: 3,
            decoded: Arc::clone(&decoded),
        });
        let config = EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: false,
            ..EngineConfig::default()
        };
        let demuxer = FakeDemuxer::new(2.0, Arc::default());
        let mut b =
            build_worker_with(config, Box::new(demuxer), Some(decoder), true, None).expect("build");
        let w = &mut b.worker;
        pump_until(w, "a turned-away packet", |w| {
            w.video_input_retry_at.is_some()
        });
        assert!(w.video_input_waiting());
        let first = w.pending_video.packets.front().expect("kept").pts_secs;
        assert!(
            w.idle_timeout(Duration::from_secs(1)) <= VIDEO_INPUT_RETRY,
            "the worker wakes for the retry"
        );
        for _ in 0..1000 {
            if decoded.lock().unwrap().len() >= 6 {
                break;
            }
            pump(w);
            std::thread::sleep(Duration::from_micros(500));
        }
        let decoded = decoded.lock().unwrap().clone();
        assert!(decoded.len() >= 6, "{decoded:?}");
        assert_eq!(decoded[0], first, "the turned-away packet goes first");
        assert!(
            decoded.windows(2).all(|p| p[0] < p[1]),
            "in order, none twice: {decoded:?}"
        );
        let d = w.diag.snap;
        assert_eq!(d.drops.decode_error, 0);
        assert_eq!(d.decoder.hw_faults, 0);
        assert!(w.using_hwdec);
        assert_eq!(w.state.error, None);
        assert_eq!(w.video_input_retry_at, None);
        // A seek forgets the wait along with the packets.
        w.video_input_retry_at = Some(Instant::now() + Duration::from_secs(5));
        w.seek_to(1.0);
        assert_eq!(w.video_input_retry_at, None);
    }

    #[test]
    fn step_frame_backward_pauses_and_seeks_back() {
        let (mut b, seeks, _, _) = manual_worker(4.0);
        let w = &mut b.worker;
        w.seek_to(2.0);
        seeks.lock().unwrap().clear();

        w.handle_command(EngineCommand::StepFrameBackward);
        assert!(w.paused, "stepping backward pauses");
        let last_seek = *seeks.lock().unwrap().last().expect("seek backward");
        assert!((0.0..2.0).contains(&last_seek), "seeked to {last_seek}");

        // Clamps cleanly to 0.0 near start.
        w.seek_to(0.01);
        seeks.lock().unwrap().clear();
        w.handle_command(EngineCommand::StepFrameBackward);
        assert_eq!(*seeks.lock().unwrap().last().expect("clamped seek"), 0.0);
    }

    // -- recoverable errors, pause, panics, steps, end of stream -------------

    #[test]
    fn recoverable_errors_are_warnings_never_the_fatal_error() {
        let selects = Arc::new(AtomicUsize::new(0));
        let mut demuxer = FakeDemuxer::new(4.0, selects);
        demuxer.seek_fail = Some(SeekFail::Unseekable);
        let mut b = build_worker(
            plain_config(),
            Box::new(demuxer),
            Some(fake_decoder()),
            None,
        )
        .expect("build");
        let w = &mut b.worker;
        pump_until(w, "playback", |w| !w.buffering);
        assert!(!w.seek_to(2.0), "the seek failed");
        assert!(w.state.warning.as_deref().unwrap_or("").contains("seek"));
        assert_eq!(w.state.error, None);
        assert!(w.state.loaded);
        assert!(w.position() < 1.0, "playback goes on where it was");
    }

    #[test]
    fn an_unreachable_resume_position_plays_from_the_start() {
        let mut fake = Fake::new(1.0);
        fake.config.start_secs = 0.6;
        fake.seek_fail = Some(SeekFail::Unseekable);
        let ((handle, frames, _), _) = fake.start();
        let first = frame_where(&frames, "first picture", |_| true);
        assert!(first.pts_secs() < 0.05, "from {}", first.pts_secs());
        let st = wait_for(&handle, "end", |s| s.ended);
        assert!(st.warning.as_deref().unwrap_or("").contains("seek"));
        assert_eq!(st.error, None, "a host would give up on the source");
        assert!(st.loaded);
        drop(handle);
    }

    fn plain_config() -> EngineConfig {
        EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: false,
            ..EngineConfig::default()
        }
    }

    fn fake_decoder() -> Box<FakeDecoder> {
        Box::new(FakeDecoder {
            dmabuf: false,
            fail: None,
            fail_msg: "",
            decodes: Arc::new(AtomicUsize::new(0)),
            floors: Arc::default(),
        })
    }

    #[test]
    fn a_seek_that_loses_the_connection_reconnects_to_its_target() {
        let selects = Arc::new(AtomicUsize::new(0));
        let mut demuxer = FakeDemuxer::new(10.0, Arc::clone(&selects));
        demuxer.seek_fail = Some(SeekFail::Network);
        let mut b = build_worker(
            plain_config(),
            Box::new(demuxer),
            Some(fake_decoder()),
            None,
        )
        .expect("build");
        let w = &mut b.worker;
        // The first new connection drops again under its seek; the second holds.
        let reopened: Arc<Mutex<Vec<Seeks>>> = Arc::default();
        {
            let reopened = Arc::clone(&reopened);
            w.reopen = Some(Arc::new(move |_, _| {
                let mut d = FakeDemuxer::new(10.0, Arc::default());
                let mut log = reopened.lock().unwrap();
                if log.is_empty() {
                    d.seek_fail = Some(SeekFail::Network);
                }
                log.push(Arc::clone(&d.seeks));
                Ok((Box::new(d) as Box<dyn Demuxer>, None))
            }));
        }
        pump_until(w, "playback", |w| !w.buffering);
        assert!(w.seek_to(6.0), "a reconnect is under way");
        assert!(w.reconnect.is_some(), "the network error reconnects");
        assert!(w.buffering && w.clock.is_paused());
        assert!(
            (w.position() - 6.0).abs() < 1e-6,
            "the clock waits at the target"
        );
        assert!(w.queue.is_empty() && w.pending_video.is_empty());
        assert_eq!(w.state.error, None);
        assert_eq!(w.state.warning, None);
        // Attempt 1: connected, but the seek failed on the network again.
        w.reconnect.as_mut().unwrap().next_at = Instant::now();
        assert!(w.try_reconnect());
        let again = w.reconnect.expect("still reconnecting");
        assert_eq!(
            again.attempts, 1,
            "counted as an attempt, not a fresh start"
        );
        // Attempt 2 lands on the target.
        w.reconnect.as_mut().unwrap().next_at = Instant::now();
        assert!(w.try_reconnect());
        assert!(w.reconnect.is_none());
        let seeks = take(&reopened.lock().unwrap()[1]);
        assert_eq!(seeks, vec![6.0]);
        pump_until(w, "a picture after the reconnect", |w| {
            w.last_delivered_pts.is_some()
        });
        assert!(w.last_delivered_pts.unwrap() >= 6.0 - 1e-9);
        assert_eq!(w.state.error, None);
    }

    #[test]
    fn toggle_pause_freezes_the_clock_before_a_busy_worker_gets_to_it() {
        let mut b = playing_worker(10.0);
        b.worker.publish(Instant::now());
        assert!(!b.clock.is_paused());
        // The worker never runs here: it is as busy as a slow decode.
        let handle = PlayerHandle {
            cmd_tx: b.cmd_tx.clone(),
            clock: Arc::clone(&b.clock),
            state: Arc::clone(&b.shared),
            diagnostics: Arc::clone(&b.diagnostics),
            subtitle_bitmap: Arc::clone(&b.bitmap),
            state_rev: Arc::clone(&b.state_rev),
            meta_rev: Arc::clone(&b.meta_rev),
            stopped: Arc::new(AtomicBool::new(false)),
            cancel: CancelToken::new(),
            index: Arc::new(FilmIndex::nothing()),
            file: None,
            worker: None,
        };
        assert!(!handle.state_arc().paused);
        handle.send(EngineCommand::TogglePause).unwrap();
        assert!(b.clock.is_paused(), "a toggle from playing freezes at once");
        assert!(matches!(b.worker.poll_commands(), Flow::Continue));
        assert!(b.worker.paused);
        b.worker.publish(Instant::now());
        // From paused the toggle resumes, through the worker.
        handle.send(EngineCommand::TogglePause).unwrap();
        assert!(matches!(b.worker.poll_commands(), Flow::Continue));
        assert!(!b.worker.paused);
        assert!(!b.clock.is_paused());
        // The system asks too (headphones gone, a call), by way of the watch.
        let watch = handle.state_watch();
        watch.set_paused(true);
        assert!(b.clock.is_paused(), "at once");
        assert!(matches!(b.worker.poll_commands(), Flow::Continue));
        assert!(b.worker.paused);
        watch.set_paused(false);
        assert!(matches!(b.worker.poll_commands(), Flow::Continue));
        assert!(!b.worker.paused && !b.clock.is_paused());
    }

    /// Blocks in its first decode until released, then panics.
    struct PanicDecoder {
        entered: Sender<()>,
        release: Receiver<()>,
    }

    impl VideoDecoder for PanicDecoder {
        fn name(&self) -> &str {
            "panics"
        }

        fn decode(&mut self, _packet: &Packet) -> Result<Vec<VideoFrame>> {
            let _ = self.entered.send(());
            let _ = self.release.recv();
            panic!("decoder bug (expected by the test)");
        }

        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }

        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_worker_panic_publishes_a_final_state() {
        let (entered_tx, entered) = channel::unbounded();
        let (release, release_rx) = channel::unbounded();
        let decoder = Box::new(PanicDecoder {
            entered: entered_tx,
            release: release_rx,
        });
        let demuxer = FakeDemuxer::new(1.0, Arc::default());
        let (handle, _frames, states) =
            launch(plain_config(), Box::new(demuxer), Some(decoder), None).expect("launch");
        entered.recv_timeout(TIMEOUT).expect("decoding");
        // The worker is held inside the decode: nothing else publishes.
        let rev = handle.state_rev();
        while states.try_recv().is_ok() {}
        release.send(()).unwrap();
        let st = wait_for(&handle, "panic reported", |s| !s.loaded);
        assert_eq!(st.error.as_deref(), Some("playback thread panicked"));
        let deadline = Instant::now() + TIMEOUT;
        while handle.state_rev() == rev {
            assert!(Instant::now() < deadline, "no new state revision");
            thread::sleep(Duration::from_millis(1));
        }
        let last = states.recv_timeout(TIMEOUT).expect("final state sent");
        assert!(!last.loaded);
        assert_eq!(last.error.as_deref(), Some("playback thread panicked"));
        assert!(handle.clock.is_paused(), "the clock stopped");
        drop(handle);
    }

    /// The fake clip with its pictures not evenly spaced: 25 fps up to
    /// 1.00 s, which is held for 0.2 s, then 25 fps again from 1.20 s.
    fn variable_rate_worker() -> BuiltWorker {
        let mut demuxer = FakeDemuxer::new(4.0, Arc::default());
        demuxer
            .packets
            .retain(|p| p.kind != TrackKind::Video || !(p.pts_secs > 1.001 && p.pts_secs < 1.199));
        build_worker(
            plain_config(),
            Box::new(demuxer),
            Some(fake_decoder()),
            None,
        )
        .expect("build")
    }

    #[test]
    fn step_frame_backward_on_a_variable_rate_reaches_the_previous_picture() {
        let mut b = variable_rate_worker();
        let frames = b.frame_rx.clone();
        let w = &mut b.worker;
        w.handle_command(EngineCommand::Pause);
        w.handle_command(EngineCommand::SeekAbsolute(1.2));
        pump_until(w, "paused seek preview", |w| w.last_delivered_pts.is_some());
        let shown: Vec<f64> = frames.try_iter().map(|f| f.pts_secs()).collect();
        assert_eq!(shown.last().copied(), Some(1.2), "{shown:?}");
        let mut steps = Vec::new();
        for step in 0..3 {
            w.handle_command(EngineCommand::StepFrameBackward);
            pump_until(w, "a step backward shown", |w| {
                !w.step_pending && !w.preview_pending
            });
            let got: Vec<f64> = frames.try_iter().map(|f| f.pts_secs()).collect();
            assert_eq!(got.len(), 1, "step {step}: one picture: {got:?}");
            assert!(
                (w.position() - got[0]).abs() < 1e-9,
                "step {step}: the position follows"
            );
            steps.push(got[0]);
        }
        // 1.20 -> 1.00 (0.2 s back, five nominal frames), then 0.96, 0.92.
        let want = [1.0, 0.96, 0.92];
        for (got, want) in steps.iter().zip(want) {
            assert!((got - want).abs() < 1e-9, "{steps:?}");
        }
        assert!(w.paused);
    }

    #[test]
    fn tight_surfaces_hold_no_zero_copy_picture_back_at_a_seek() {
        let (mut b, _, _, _) = manual_worker(4.0);
        let w = &mut b.worker;
        w.seek_floor = Some(1.0);
        w.zc_allocation_tight = true;
        w.enqueue(vec![EngineFrame::ZeroCopy(zero_copy_frame(0.5))]);
        assert!(w.floor_holdback.is_none(), "the surface goes back at once");
        w.enqueue(vec![EngineFrame::Cpu(cpu_frame(0.6))]);
        assert!(w.floor_holdback.is_some(), "memory pictures are still kept");
        w.enqueue(vec![EngineFrame::ZeroCopy(zero_copy_frame(0.7))]);
        assert!(w.floor_holdback.is_none());
        w.zc_allocation_tight = false;
        w.enqueue(vec![EngineFrame::ZeroCopy(zero_copy_frame(0.8))]);
        assert!(w.floor_holdback.is_some());
    }

    #[cfg(not(target_os = "android"))]
    #[test]
    fn audio_only_playback_rebuffers_after_a_seek() {
        let mut b = worker_with_audio(30.0);
        let w = &mut b.worker;
        // No picture decoder: only the audio reaches a seek's target.
        w.video_dec = None;
        w.seek_to(5.0);
        assert_eq!(w.seek_floor, Some(5.0));
        let track = w.audio_tracks[1].track_id;
        let packet = Packet {
            track_id: track,
            kind: TrackKind::Audio,
            pts_secs: 5.0,
            dts_secs: 5.0,
            duration_secs: 0.1,
            is_keyframe: true,
            data: vec![0; 19_200],
        };
        w.play_audio_packet(&packet);
        assert_eq!(w.seek_floor, None, "the audio reached the target");
        // Later the device runs dry while playing: that is a re-buffer.
        w.last_audio_read_pts = Some(5.1);
        w.buffering = false;
        w.audio_out.as_ref().unwrap().clear();
        assert_eq!(w.starving_cause(), Some(RebufferCause::AudioStarved));
        w.update_buffering();
        assert!(w.buffering && w.rebuffering);
    }

    /// Always says it holds more pictures, and never hands any out.
    struct StuckFlushDecoder {
        flush_fails: bool,
    }

    impl VideoDecoder for StuckFlushDecoder {
        fn name(&self) -> &str {
            "stuck-flush"
        }

        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            Ok(vec![cpu_frame(packet.pts_secs)])
        }

        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            if self.flush_fails {
                return Err(PlayerError::HwDec("flush failed".into()));
            }
            Ok(Vec::new())
        }

        fn reset(&mut self) -> Result<()> {
            Ok(())
        }

        fn has_pending_output(&self) -> bool {
            true
        }
    }

    #[test]
    fn pending_decoder_output_at_the_end_cannot_hold_the_end_off_for_ever() {
        for flush_fails in [false, true] {
            let demuxer = FakeDemuxer::new(0.4, Arc::default());
            let decoder = Box::new(StuckFlushDecoder { flush_fails });
            let mut b = build_worker(plain_config(), Box::new(demuxer), Some(decoder), None)
                .expect("build");
            let w = &mut b.worker;
            pump_until(w, "playback", |w| !w.buffering);
            // Every picture late: the queue drains at once.
            w.clock.set_time(30.0);
            pump_until(w, "end of stream", |w| w.eos && w.queue.is_empty());
            if !flush_fails {
                w.check_ended();
                assert!(!w.ended, "the decoder's last pictures are waited for");
                w.eos_flush_stalled_since = Some(Instant::now() - EOS_FLUSH_GIVE_UP);
            }
            pump_until(w, "ended", |w| w.ended);
            assert_eq!(w.state.error, None, "flush_fails {flush_fails}");
        }
    }

    #[test]
    fn captures_nobody_waits_for_expire() {
        let (mut b, _, _, _) = manual_worker(4.0);
        let w = &mut b.worker;
        w.last_cpu_missed = true;
        let mut keep = Vec::new();
        for _ in 0..3 {
            let (tx, rx) = channel::bounded(1);
            keep.push(rx);
            w.handle_command(EngineCommand::CaptureCpuFrame(FrameReply(tx)));
        }
        assert_eq!(w.pending_captures.len(), 3);
        assert!(w.capture_armed);
        // The first two timed out on the host's side.
        for at in w.capture_stamps.iter_mut().take(2) {
            *at -= CAPTURE_TIMEOUT;
        }
        w.maybe_publish();
        assert_eq!(w.pending_captures.len(), 1);
        assert!(w.capture_armed, "one is still waited for");
        w.capture_stamps[0] -= CAPTURE_TIMEOUT;
        w.maybe_publish();
        assert!(w.pending_captures.is_empty() && w.capture_stamps.is_empty());
        assert!(!w.capture_armed, "no more copying for nobody");
    }

    #[test]
    fn timestamp_jumps_are_told_from_still_pictures() {
        // Backwards: a wrap or a discontinuity.
        assert!(pts_jumped(0.5, 95_000.0, 95_000.1, 0.0));
        assert!(pts_jumped(3.0, 600.0, 600.0, 7200.0));
        // A small step back is a reorder or a seek, not a jump.
        assert!(!pts_jumped(9.0, 10.0, 10.0, 7200.0));
        // Forwards inside the media: a long still picture.
        assert!(!pts_jumped(40.0, 30.0, 31.0, 7200.0));
        // Forwards past its end: a jump.
        assert!(pts_jumped(9000.0, 30.0, 31.0, 7200.0));
        // Live (no duration): only a very long gap.
        assert!(!pts_jumped(40.0, 30.0, 31.0, 0.0));
        assert!(pts_jumped(500.0, 30.0, 31.0, 0.0));
    }

    #[test]
    fn video_only_playback_follows_a_timestamp_jump() {
        let mut b = playing_worker(10.0);
        let w = &mut b.worker;
        pump_until(w, "a picture and more queued", |w| {
            w.last_delivered_pts.is_some() && !w.queue.is_empty()
        });
        // The pictures still to come are far behind the one shown and the
        // clock (a backward timestamp jump): the clock follows them.
        w.last_delivered_pts = Some(500.0);
        w.clock.set_time(500.0);
        let next = w.queue.front().map(EngineFrame::pts_secs).expect("queued");
        let dropped = w.state.dropped_frames;
        w.present_due();
        assert!(
            w.clock.current_time() < next + 1.0,
            "{}",
            w.clock.current_time()
        );
        assert_eq!(w.state.dropped_frames, dropped, "nothing dropped as late");
    }

    #[test]
    fn step_frame_pauses_and_advances_one_picture() {
        let (mut b, seeks, _, _) = manual_worker(4.0);
        let frames = b.frame_rx.clone();
        let w = &mut b.worker;
        while w.last_delivered_pts.is_none() {
            pump(w);
        }
        while frames.try_recv().is_ok() {}
        let start = w.position();

        b.cmd_tx.send(EngineCommand::StepFrame).unwrap();
        assert!(matches!(w.poll_commands(), Flow::Continue));
        assert!(w.paused, "stepping pauses");
        let mut shown = Vec::new();
        for step in 0..6 {
            if step > 0 {
                w.handle_command(EngineCommand::StepFrame);
            }
            for _ in 0..20 {
                pump(w);
                if !w.step_pending {
                    break;
                }
            }
            assert!(!w.step_pending, "step {step} showed a picture");
            let got: Vec<f64> = frames.try_iter().map(|f| f.pts_secs()).collect();
            assert_eq!(got.len(), 1, "exactly one picture per step: {got:?}");
            assert!(
                (w.position() - got[0]).abs() < 1e-9,
                "position follows the step"
            );
            shown.push(got[0]);
            // Nothing more while paused.
            for _ in 0..5 {
                pump(w);
            }
            assert!(frames.try_recv().is_err());
        }
        for pair in shown.windows(2) {
            assert!((pair[1] - pair[0] - 1.0 / FPS).abs() < 1e-9, "{shown:?}");
        }
        assert!(shown[0] > start);
        w.refresh_state();
        assert!((w.state.position_secs - shown[5]).abs() < 1e-9);
        assert!(w.state.paused);

        // Playing again re-syncs from the stepped-to position.
        take(&seeks);
        w.handle_command(EngineCommand::Play);
        assert!(!w.paused);
        let resumed = take(&seeks);
        assert_eq!(resumed.len(), 1);
        assert!((resumed[0] - shown[5]).abs() < 1e-9);
    }

    #[test]
    fn decoded_frames_inherit_container_metadata() {
        let track = VideoTrackInfo {
            track_id: 1,
            codec: VideoCodec::Hevc,
            width: 720,
            height: 576,
            fps: 25.0,
            timescale: 1000,
            duration_secs: 1.0,
            extra_data: Vec::new(),
            nal_length_size: 4,
            color_space: Some(ColorSpace::Bt2020),
            color_range: Some(crate::ColorRange::Full),
            transfer: Some(TransferFunction::Pq),
            hdr_metadata: crate::HdrMetadata {
                max_cll: Some(1000),
                mastering_max_luminance: Some(4000.0),
                ..Default::default()
            },
            sar: (64, 45),
            rotation_deg: 90,
            dolby_vision_profile: None,
            dolby_vision_base: None,
        };
        let mut plain = cpu_frame(0.0);
        plain.color_range = crate::ColorRange::Limited;
        let mut frame = EngineFrame::Cpu(plain);
        apply_track_fallback(&mut frame, &track);
        let EngineFrame::Cpu(f) = &frame else {
            unreachable!()
        };
        assert_eq!(f.sar, (64, 45));
        assert_eq!(f.rotation_deg, 90);
        assert_eq!(f.hdr_metadata.max_cll, Some(1000));
        assert_eq!(f.transfer, TransferFunction::Pq);
        assert_eq!(f.color_space, ColorSpace::Bt2020);
        assert_eq!(f.color_range, crate::ColorRange::Full);

        // What the bitstream says wins.
        let mut zc = zero_copy_frame(0.0);
        zc.sar = (4, 3);
        zc.rotation_deg = 180;
        zc.hdr_metadata.max_cll = Some(600);
        let mut frame = EngineFrame::ZeroCopy(zc);
        apply_track_fallback(&mut frame, &track);
        let EngineFrame::ZeroCopy(f) = &frame else {
            unreachable!()
        };
        assert_eq!(f.sar, (4, 3));
        assert_eq!(f.rotation_deg, 180);
        assert_eq!(f.hdr_metadata.max_cll, Some(600));
        assert_eq!(f.hdr_metadata.mastering_max_luminance, Some(4000.0));
    }

    #[test]
    fn audio_well_before_the_seek_floor_is_not_decoded() {
        assert!(!skip_pre_floor_audio(1.0, None));
        assert!(skip_pre_floor_audio(9.0, Some(10.0)));
        assert!(skip_pre_floor_audio(9.89, Some(10.0)));
        // Close to the floor it is decoded (warm-up), and trimmed per frame.
        assert!(!skip_pre_floor_audio(9.95, Some(10.0)));
        assert!(!skip_pre_floor_audio(10.0, Some(10.0)));
        assert!(!skip_pre_floor_audio(f64::NAN, Some(10.0)));
    }

    // -- audio track choice ---------------------------------------------------

    fn audio_track(id: u32, codec: AudioCodec) -> AudioTrackInfo {
        AudioTrackInfo {
            track_id: id,
            codec,
            sample_rate: 48_000,
            channels: 2,
            extra_data: Vec::new(),
            duration_secs: 1.0,
            lang: String::new(),
            title: String::new(),
            default: false,
            forced: false,
            pcm_format: None,
        }
    }

    fn undecodable(id: u32) -> AudioTrackInfo {
        audio_track(id, AudioCodec::Unknown("A_VEYLO_TEST".into()))
    }

    #[test]
    fn audio_falls_back_to_a_decodable_track() {
        let tracks = [undecodable(2), audio_track(4, AudioCodec::Aac)];
        let (index, _) = pick_audio_decoder(&tracks, Some(0))
            .expect("one track decodes")
            .expect("a decoder");
        assert_eq!(index, 1);
        // The preferred track wins when it decodes.
        let tracks = [
            audio_track(2, AudioCodec::Aac),
            audio_track(4, AudioCodec::Aac),
        ];
        let (index, _) = pick_audio_decoder(&tracks, Some(1)).unwrap().unwrap();
        assert_eq!(index, 1);
        assert!(pick_audio_decoder(&[], None).unwrap().is_none());
    }

    #[test]
    fn no_decodable_audio_track_fails_the_start() {
        let tracks = [undecodable(2), undecodable(4)];
        let Err(err) = pick_audio_decoder(&tracks, Some(0)) else {
            panic!("no track decodes");
        };
        assert!(matches!(err, PlayerError::UnsupportedCodec(_)), "{err:?}");

        let selects = Arc::new(AtomicUsize::new(0));
        let mut demuxer = FakeDemuxer::new(1.0, Arc::clone(&selects));
        demuxer.info.audio = Some(undecodable(2));
        demuxer.info.audio_tracks = tracks.to_vec();
        let config = EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: true,
            ..EngineConfig::default()
        };
        let decoder = Box::new(FakeDecoder {
            dmabuf: false,
            fail: None,
            fail_msg: "",
            decodes: Arc::new(AtomicUsize::new(0)),
            floors: Arc::default(),
        });
        let Err(err) = launch(config, Box::new(demuxer), Some(decoder), None) else {
            panic!("start must fail");
        };
        assert!(matches!(err, PlayerError::UnsupportedCodec(_)), "{err:?}");
        assert_eq!(selects.load(Ordering::SeqCst), 0);
    }

    // -- configuration and plain types --------------------------------------

    #[test]
    fn config_debug_redacts_secrets() {
        let config = EngineConfig {
            source: "https://user:hunter2@cdn.example.com:8443/v1/sig-abc123/movie.mkv?api_key=KEY123&token=TOK456#t=10".into(),
            headers: vec![
                ("Authorization".into(), "Bearer SECRET-BEARER".into()),
                ("Cookie".into(), "session=COOKIE789".into()),
            ],
            external_sub: Some(PathBuf::from("/home/someone/private/film.en.srt")),
            ..EngineConfig::default()
        };
        let debug = format!("{config:?}");
        let pretty = format!("{config:#?}");
        for text in [&debug, &pretty] {
            for secret in [
                "hunter2",
                "user:",
                "sig-abc123",
                "api_key",
                "KEY123",
                "TOK456",
                "t=10",
                "SECRET-BEARER",
                "Bearer",
                "COOKIE789",
                "session",
                "private",
                "someone",
            ] {
                assert!(!text.contains(secret), "{secret:?} leaked in {text}");
            }
            for shown in [
                "cdn.example.com:8443",
                "movie.mkv",
                "Authorization: <redacted>",
                "Cookie: <redacted>",
                "film.en.srt",
                "enable_audio_output: true",
            ] {
                assert!(text.contains(shown), "{shown:?} missing from {text}");
            }
        }
    }

    #[test]
    fn redacts_every_source_shape() {
        assert_eq!(
            redact_source("http://host.test/a.mp4"),
            "http://host.test/a.mp4"
        );
        assert_eq!(
            redact_source("HTTPS://Host.Test/dir/b.mkv?x=1"),
            "https://host.test/…/b.mkv?<redacted>"
        );
        assert_eq!(
            redact_source("https://host.test/?k=v"),
            "https://host.test/?<redacted>"
        );
        assert_eq!(redact_source("file:///srv/media/c.mkv"), "file:///…/c.mkv");
        assert_eq!(redact_source("http://[::1"), "<unparsable url>");
        assert_eq!(redact_source("/srv/media/d.mp4"), "…/d.mp4");
        assert_eq!(redact_source("e.mp4"), "e.mp4");
        assert_eq!(redact_source(""), "<empty>");
        assert_eq!(redact_source("/"), "<path>");
    }

    fn sub_packet(track_id: u32, pts: f64, duration: f64, data: Vec<u8>) -> Packet {
        Packet {
            track_id,
            kind: TrackKind::Subtitle,
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: duration,
            is_keyframe: true,
            data,
        }
    }

    fn sub_track(track_id: u32, codec: SubtitleCodec, extra_data: &[u8]) -> SubtitleTrackInfo {
        SubtitleTrackInfo {
            track_id,
            codec,
            lang: "eng".into(),
            title: String::new(),
            default: false,
            forced: false,
            extra_data: extra_data.to_vec(),
        }
    }

    #[test]
    fn fake_engine_audio_delay_and_dsp() {
        let ((handle, _frames, _states), _) = Fake::new(2.0).start();
        let st = handle.state();
        assert_eq!(st.audio_delay_secs, 0.0);
        assert_eq!(st.audio_dsp, AudioDspSettings::default());
        assert_eq!(st.audio_sync_offset_ms, 0.0, "no audio output");

        handle
            .send(EngineCommand::SetAudioDelay(0.25))
            .expect("delay");
        wait_for(&handle, "delay", |s| s.audio_delay_secs == 0.25);
        handle
            .send(EngineCommand::SetAudioDelay(f64::NAN))
            .expect("nan");
        handle
            .send(EngineCommand::SetAudioDelay(-99.0))
            .expect("clamp");
        wait_for(&handle, "clamped delay", |s| {
            s.audio_delay_secs == -crate::audio::MAX_AUDIO_DELAY_SECS
        });

        handle
            .send(EngineCommand::SetAudioDsp(AudioDspSettings {
                dialogue_boost_db: 40.0,
                night_mode: true,
                spatial_audio: true,
                ..Default::default()
            }))
            .expect("dsp");
        let st = wait_for(&handle, "dsp", |s| s.audio_dsp.night_mode);
        assert_eq!(
            st.audio_dsp.dialogue_boost_db,
            crate::audio::dsp::MAX_DIALOGUE_BOOST_DB
        );
        assert!(st.audio_dsp.spatial_audio);
        handle
            .send(EngineCommand::SetAudioDsp(AudioDspSettings {
                dialogue_boost_db: f32::NAN,
                ..AudioDspSettings::default()
            }))
            .expect("dsp off");
        wait_for(&handle, "dsp off", |s| {
            s.audio_dsp == AudioDspSettings::default()
        });
        assert!(handle.state().http_stats.is_none(), "not an HTTP source");
    }

    #[test]
    fn fake_engine_measures_fps() {
        let ((handle, frames, _states), _) = Fake::new(4.0).start();
        frame_where(&frames, "first frame", |_| true);
        let st = wait_for(&handle, "fps", |s| s.fps > 0.0);
        assert!(st.fps > 5.0 && st.fps < 100.0, "fps {}", st.fps);
    }

    #[test]
    fn fake_engine_styled_ass_track_uses_the_track_header() {
        const ASS_TRACK: u32 = 7;
        let header = "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\
Style: Sign,Arial,20,&H0000FFFF,&H000000FF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,2,2,8,10,10,10,1\n";
        let mut fake = Fake::new(3.0);
        fake.extra_subs.push((
            sub_track(ASS_TRACK, SubtitleCodec::Ass, header.as_bytes()),
            vec![sub_packet(
                ASS_TRACK,
                0.0,
                3.0,
                b"0,0,Sign,,0,0,0,,Top sign".to_vec(),
            )],
        ));
        let ((handle, frames, _states), _) = fake.start();
        frame_where(&frames, "first frame", |_| true);
        // The first track (plain SRT) has no styling beyond the default.
        let st = wait_for(&handle, "srt cue", |s| !s.subtitle_regions.is_empty());
        let styled = &st.subtitle_regions[0];
        assert_eq!(styled.text, "Embedded line");
        assert_eq!(styled.align, crate::SubtitleAlign::Bottom);
        assert_eq!(st.subtitle_bitmap_id, 0);

        handle
            .send(EngineCommand::SelectSubtitle(Some(ASS_TRACK)))
            .expect("ass");
        let st = wait_for(&handle, "ass cue", |s| {
            s.subtitle_text.as_deref() == Some("Top sign")
        });
        let styled = &st.subtitle_regions[0];
        assert_eq!(styled.align, crate::SubtitleAlign::Top);
        assert_eq!(styled.spans.len(), 1);
        assert!(styled.spans[0].bold, "style from the track header");
        assert_eq!(styled.spans[0].color_rgba, Some(0xFFFF00FF));

        handle
            .send(EngineCommand::SelectSubtitle(None))
            .expect("off");
        wait_for(&handle, "off", |s| s.subtitle_regions.is_empty());
    }

    #[test]
    fn fake_engine_pgs_bitmap_is_shared_on_demand() {
        const PGS_TRACK: u32 = 9;
        let mut fake = Fake::new(3.0);
        fake.extra_subs.push((
            sub_track(PGS_TRACK, SubtitleCodec::Pgs, &[]),
            vec![
                sub_packet(
                    PGS_TRACK,
                    0.0,
                    0.0,
                    crate::subs::pgs::tests::white_display_set(),
                ),
                sub_packet(
                    PGS_TRACK,
                    2.0,
                    0.0,
                    crate::subs::pgs::tests::clear_display_set(),
                ),
            ],
        ));
        let ((handle, frames, _states), _) = fake.start();
        frame_where(&frames, "first frame", |_| true);
        assert!(handle.subtitle_bitmap().is_none());
        handle
            .send(EngineCommand::SelectSubtitle(Some(PGS_TRACK)))
            .expect("pgs");
        let st = wait_for(&handle, "bitmap", |s| s.subtitle_bitmap_id != 0);
        assert!(st.subtitle_text.is_none(), "bitmaps carry no text");
        let bitmap = handle.subtitle_bitmap().expect("bitmap pixels");
        assert_eq!(bitmap.id, st.subtitle_bitmap_id);
        assert_eq!((bitmap.width, bitmap.height), (2, 2));
        assert_eq!((bitmap.x, bitmap.y), (100, 900));
        assert_eq!((bitmap.video_width, bitmap.video_height), (1920, 1080));
        assert_eq!(bitmap.rgba.len(), 2 * 2 * 4);

        // The clearing display set at 2 s takes it off screen.
        wait_for(&handle, "cleared", |s| s.subtitle_bitmap_id == 0);
        assert!(handle.subtitle_bitmap().is_none());
    }

    #[test]
    fn http_and_playlist_urls_are_recognised() {
        assert!(is_http("http://h.test/a.mkv"));
        assert!(is_http("HTTPS://h.test/a.mkv"));
        assert!(!is_http("file:///a.mkv"));
        assert!(!is_http("/srv/a.mkv"));
    }

    #[test]
    fn config_defaults() {
        let config = EngineConfig::new("movie.mkv");
        assert_eq!(config.disk_cache_bytes, 0);
        assert_eq!(config.cache_dir, None);
        assert_eq!(config.parallel_connections, 1);
        assert_eq!(config.source, "movie.mkv");
        assert!(config.enable_audio_output);
        assert!(!config.prefer_dmabuf);
        assert!(config.headers.is_empty());
        assert_eq!(config.start_secs, 0.0);
        assert!(!config.prefer_multichannel);
        assert_eq!(config.audio_output_config(), AudioOutputConfig::default());
        let custom = EngineConfig {
            prefer_multichannel: true,
            ..EngineConfig::new("movie.mkv")
        };
        assert_eq!(
            custom.audio_output_config(),
            AudioOutputConfig {
                prefer_multichannel: true,
            }
        );
        let state = EngineState::default();
        assert!(!state.loaded);
        assert_eq!(state.speed, 1.0);
        assert_eq!(state.volume, 1.0);
        assert!(!state.muted);
        assert!(state.subtitle_enabled);
        assert!(state.error.is_none());
    }

    #[test]
    fn frame_accessors() {
        let cpu = EngineFrame::Cpu(cpu_frame(1.25));
        assert_eq!(cpu.pts_secs(), 1.25);
        assert_eq!((cpu.width(), cpu.height()), (16, 8));
        assert_eq!(cpu.format(), PixelFormat::Rgba8);
        assert_eq!(cpu.transfer(), TransferFunction::Sdr);
        assert_eq!(cpu.color_space(), ColorSpace::Bt709);
        assert!(!cpu.is_zero_copy());

        let zc = EngineFrame::ZeroCopy(zero_copy_frame(2.5));
        assert_eq!(zc.pts_secs(), 2.5);
        // The visible size, not the padded surface size.
        assert_eq!((zc.width(), zc.height()), (60, 30));
        assert_eq!(zc.format(), PixelFormat::P010);
        assert_eq!(zc.transfer(), TransferFunction::Pq);
        assert_eq!(zc.color_space(), ColorSpace::Bt2020);
        assert!(zc.is_zero_copy());
    }

    #[test]
    fn subtitle_cycle_order() {
        use SubtitleSource::*;
        assert_eq!(next_subtitle_source(Off, true, 2), External);
        assert_eq!(next_subtitle_source(External, true, 2), Track(0));
        assert_eq!(next_subtitle_source(Track(0), true, 2), Track(1));
        assert_eq!(next_subtitle_source(Track(1), true, 2), Off);
        assert_eq!(next_subtitle_source(Off, false, 1), Track(0));
        assert_eq!(next_subtitle_source(Track(0), false, 1), Off);
        assert_eq!(next_subtitle_source(Off, false, 0), Off);
        // A stale source starts the cycle over.
        assert_eq!(next_subtitle_source(External, false, 1), Track(0));
    }

    #[test]
    fn newest_items_win_on_full_channels() {
        let (tx, rx) = channel::bounded(2);
        assert_eq!(send_newest(&tx, &rx, 1), 0);
        assert_eq!(send_newest(&tx, &rx, 2), 0);
        assert_eq!(send_newest(&tx, &rx, 3), 1);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), vec![2, 3]);
    }

    #[test]
    fn zero_copy_queue_follows_surface_size() {
        assert_eq!(
            zero_copy_queue_limit(1920, 1080, PixelFormat::Nv12, false),
            4
        );
        assert_eq!(
            zero_copy_queue_limit(3840, 2160, PixelFormat::Nv12, false),
            2
        );
        // Big HDR surfaces still queue two, so frame N+1 decodes while
        // frame N waits for its time.
        assert_eq!(
            zero_copy_queue_limit(3840, 1600, PixelFormat::P010, false),
            2
        );
        assert_eq!(
            zero_copy_queue_limit(3840, 2160, PixelFormat::P010, false),
            2
        );
        assert_eq!(
            zero_copy_queue_limit(7680, 4320, PixelFormat::P010, false),
            MIN_ZERO_COPY_QUEUE
        );
        // Surface memory ran out once: back to one, whatever the size.
        assert_eq!(
            zero_copy_queue_limit(3840, 2160, PixelFormat::P010, true),
            1
        );
        assert_eq!(
            zero_copy_queue_limit(1920, 1080, PixelFormat::Nv12, true),
            1
        );
        assert_eq!(zero_copy_queue_limit(0, 0, PixelFormat::Nv12, false), 1);
        assert_eq!(
            zero_copy_queue_limit(320, 240, PixelFormat::Rgba8, false),
            4
        );
    }

    #[test]
    fn allocation_errors_are_recognised() {
        assert!(hwdec_allocation_failed("vaCreateSurfaces: VAStatus 0x2"));
        assert!(hwdec_allocation_failed("resource allocation failed"));
        assert!(hwdec_allocation_failed("Out of memory"));
        assert!(!hwdec_allocation_failed("VAStatus 0x17"));
        assert!(!hwdec_allocation_failed("VAStatus 0x23"));
        assert!(!hwdec_allocation_failed("internal decoding error"));
    }

    #[test]
    fn labels() {
        assert_eq!(codec_label(&VideoCodec::Hevc), "hevc");
        assert_eq!(codec_label(&VideoCodec::Unknown("mpeg2".into())), "mpeg2");
        assert_eq!(pixel_format_label(PixelFormat::P010), "p010");
        assert_eq!(pixel_format_label(PixelFormat::Nv12), "nv12");
    }

    // -- engine on the fake pipeline -------------------------------------------

    #[test]
    fn fake_engine_plays_in_order_and_ends() {
        let ((handle, frames, states), _) = Fake::new(1.0).start();
        let st = handle.state();
        assert!(st.loaded);
        assert_eq!(st.hwdec, "fake");
        assert_eq!(st.codec, "h264");
        assert_eq!(st.duration_secs, 1.0);
        assert_eq!(st.audio_tracks.len(), 2);
        assert_eq!(st.selected_audio_id, Some(2));
        assert_eq!(st.selected_subtitle_id, Some(SUB_TRACK));
        // The initial state is published on the channel too.
        assert!(states.recv_timeout(TIMEOUT).expect("first state").loaded);

        let got = collect_for(&frames, Duration::from_millis(1600));
        // (A busy machine shows some too late, and those are left out.)
        assert!(got.len() >= 12, "only {} frames", got.len());
        assert!(got[0].pts_secs() < 0.05, "first pts {}", got[0].pts_secs());
        assert_increasing(&got);
        assert!(got.iter().all(|f| !f.is_zero_copy()));

        let st = wait_for(&handle, "end", |s| s.ended);
        assert_eq!(st.position_secs, 1.0);
        assert_eq!(st.decoded_frames, 25);
        assert_eq!(st.pixel_format, "rgba8");
        assert_eq!((st.width, st.height), (16, 8));
        assert!(st.error.is_none());

        // Still alive after the end: a backwards seek plays again.
        while frames.try_recv().is_ok() {}
        handle.send(EngineCommand::SeekAbsolute(0.6)).expect("seek");
        let f = frame_where(&frames, "replay", |_| true);
        assert!((f.pts_secs() - 0.6).abs() < 1e-6, "pts {}", f.pts_secs());
        wait_for(&handle, "replay to leave the end", |s| !s.ended);

        let started = Instant::now();
        handle.join();
        assert!(started.elapsed() < Duration::from_secs(1));
        // The final unloaded state was published.
        assert!(states.try_iter().last().is_some_and(|s| !s.loaded));
    }

    #[test]
    fn fake_engine_volume_and_mute() {
        let ((handle, frames, _states), _) = Fake::new(4.0).start();
        frame_where(&frames, "first frame", |_| true);
        let st = handle.state();
        assert_eq!(st.volume, 1.0);
        assert!(!st.muted);

        handle.send(EngineCommand::SetVolume(0.4)).expect("volume");
        wait_for(&handle, "volume", |s| s.volume == 0.4);
        handle
            .send(EngineCommand::SetVolume(f64::NAN))
            .expect("nan volume");
        handle.send(EngineCommand::SetVolume(7.0)).expect("loud");
        wait_for(&handle, "clamped volume", |s| {
            s.volume == crate::audio::MAX_VOLUME
        });
        handle.send(EngineCommand::SetVolume(-1.0)).expect("quiet");
        wait_for(&handle, "volume floor", |s| s.volume == 0.0);
        handle.send(EngineCommand::SetVolume(0.8)).expect("volume");

        handle.send(EngineCommand::SetMuted(true)).expect("mute");
        let st = wait_for(&handle, "muted", |s| s.muted);
        assert_eq!(st.volume, 0.8, "mute keeps the volume");
        handle.send(EngineCommand::ToggleMute).expect("toggle");
        wait_for(&handle, "unmuted", |s| !s.muted);
        handle.send(EngineCommand::ToggleMute).expect("toggle");
        wait_for(&handle, "muted again", |s| s.muted);
        handle.send(EngineCommand::SetMuted(false)).expect("unmute");
        let st = wait_for(&handle, "unmuted again", |s| !s.muted);
        assert_eq!(st.volume, 0.8);
        assert!(!st.paused, "volume changes never pause");
    }

    #[test]
    fn fake_engine_pause_seek_preview_speed_and_subtitles() {
        let ((handle, frames, _states), _) = Fake::new(4.0).start();
        frame_where(&frames, "first frame", |_| true);
        wait_for(&handle, "embedded cue", |s| {
            s.subtitle_text.as_deref() == Some("Embedded line")
        });

        handle.send(EngineCommand::Pause).expect("pause");
        let st = wait_for(&handle, "pause", |s| s.paused);
        while frames.try_recv().is_ok() {}
        thread::sleep(Duration::from_millis(200));
        assert!(frames.try_recv().is_err(), "frame delivered while paused");
        assert_eq!(handle.state().position_secs, st.position_secs);

        // A paused seek shows the picture at the target and stays paused.
        handle.send(EngineCommand::SeekAbsolute(2.4)).expect("seek");
        let f = frame_where(&frames, "preview", |_| true);
        assert!(
            (f.pts_secs() - 2.4).abs() < 1e-6,
            "preview pts {}",
            f.pts_secs()
        );
        let st = wait_for(&handle, "seek position", |s| s.position_secs == 2.4);
        assert!(st.paused);
        thread::sleep(Duration::from_millis(100));
        assert!(frames.try_recv().is_err(), "more than one preview frame");

        handle
            .send(EngineCommand::SeekRelative(-1.0))
            .expect("seek back");
        let f = frame_where(&frames, "relative preview", |_| true);
        assert!(
            (f.pts_secs() - 1.4).abs() < 1e-6,
            "preview pts {}",
            f.pts_secs()
        );

        handle.send(EngineCommand::SetSpeed(1.5)).expect("speed");
        wait_for(&handle, "speed", |s| s.speed == 1.5);
        handle
            .send(EngineCommand::SetSpeed(f64::NAN))
            .expect("nan speed");
        handle.send(EngineCommand::SetSpeed(100.0)).expect("fast");
        wait_for(&handle, "clamped speed", |s| s.speed == 4.0);
        handle.send(EngineCommand::SetSpeed(1.0)).expect("normal");

        handle.send(EngineCommand::Play).expect("play");
        wait_for(&handle, "resume", |s| !s.paused);
        let f = frame_where(&frames, "frame after resume", |f| f.pts_secs() > 1.41);
        assert!(f.pts_secs() < 1.9);
        wait_for(&handle, "position to move", |s| s.position_secs > 1.5);

        // Subtitle delay, toggle and selection. The fake cue starts at 0 s:
        // rewind so it is demuxed again.
        handle
            .send(EngineCommand::SeekAbsolute(0.1))
            .expect("rewind");
        wait_for(&handle, "cue after rewind", |s| s.subtitle_text.is_some());
        handle.send(EngineCommand::Pause).expect("pause");
        handle
            .send(EngineCommand::SetSubtitleDelay(10.0))
            .expect("delay");
        let st = wait_for(&handle, "delayed cue", |s| s.subtitle_text.is_none());
        assert_eq!(st.subtitle_delay_secs, 10.0);
        handle
            .send(EngineCommand::SetSubtitleDelay(0.0))
            .expect("delay");
        wait_for(&handle, "cue back", |s| s.subtitle_text.is_some());
        handle.send(EngineCommand::ToggleSubtitles).expect("toggle");
        wait_for(&handle, "hidden", |s| {
            !s.subtitle_enabled && s.subtitle_text.is_none()
        });
        handle.send(EngineCommand::ToggleSubtitles).expect("toggle");
        wait_for(&handle, "shown", |s| s.subtitle_text.is_some());
        handle
            .send(EngineCommand::SelectSubtitle(None))
            .expect("off");
        wait_for(&handle, "off", |s| {
            s.selected_subtitle_id.is_none() && s.subtitle_text.is_none()
        });
        // Re-selecting the embedded track re-reads its cues from the
        // current position.
        handle
            .send(EngineCommand::SelectSubtitle(Some(SUB_TRACK)))
            .expect("on");
        wait_for(&handle, "embedded again", |s| {
            s.selected_subtitle_id == Some(SUB_TRACK)
                && s.subtitle_text.as_deref() == Some("Embedded line")
        });
        handle.send(EngineCommand::Stop).expect("stop");
        handle.stop();
        assert!(handle.send(EngineCommand::Play).is_err());
        drop(handle);
    }

    #[test]
    fn fake_engine_external_subtitles_and_cycle() {
        let Some(sub) = test_util::write_temp(
            "engine-fake-external.srt",
            "1\n00:00:00,000 --> 00:00:10,000\nExternal line\n\n",
        ) else {
            return;
        };
        let mut fake = Fake::new(3.0);
        fake.config.external_sub = Some(sub.clone());
        let ((handle, _frames, _states), _) = fake.start();
        // The external file wins at start.
        let st = handle.state();
        assert!(st.has_external_subtitle && st.using_external_subtitle);
        assert_eq!(st.selected_subtitle_id, None);
        wait_for(&handle, "external cue", |s| {
            s.subtitle_text.as_deref() == Some("External line")
        });

        // External -> embedded -> off -> external.
        handle.send(EngineCommand::NextSubtitleTrack).expect("next");
        wait_for(&handle, "embedded", |s| {
            !s.using_external_subtitle && s.selected_subtitle_id == Some(SUB_TRACK)
        });
        handle.send(EngineCommand::NextSubtitleTrack).expect("next");
        wait_for(&handle, "off", |s| {
            !s.using_external_subtitle
                && s.selected_subtitle_id.is_none()
                && s.subtitle_text.is_none()
        });
        handle.send(EngineCommand::NextSubtitleTrack).expect("next");
        wait_for(&handle, "external again", |s| {
            s.using_external_subtitle && s.subtitle_text.as_deref() == Some("External line")
        });

        // A bad file is reported, never fatal, and keeps the current one.
        let missing = sub.with_file_name("engine-missing.srt");
        handle
            .send(EngineCommand::LoadExternalSubtitle(missing.into()))
            .expect("load");
        let st = wait_for(&handle, "load warning", |s| s.warning.is_some());
        assert!(st
            .warning
            .as_deref()
            .unwrap_or("")
            .contains("engine-missing.srt"));
        assert_eq!(st.error, None, "not fatal");
        assert!(st.using_external_subtitle && st.loaded);
        drop(handle);
        test_util::remove(&sub);
    }

    /// Regression: a file still being read when the viewer chose "Off" came on afterwards.
    #[test]
    fn a_choice_made_while_a_file_is_read_stands() {
        let Some(sub) = test_util::write_temp(
            "engine-late-external.srt",
            "1\n00:00:00,000 --> 00:00:10,000\nExternal line\n\n",
        ) else {
            return;
        };
        let (mut b, _, _, _) = manual_worker(10.0);
        let load = || EngineCommand::LoadExternalSubtitle(sub.clone().into());
        for choice in [
            EngineCommand::SelectSubtitle(None),
            EngineCommand::SelectSubtitle(Some(SUB_TRACK)),
        ] {
            let _ = b.worker.handle_command(load());
            assert!(b.worker.external_load.is_some());
            let _ = b.worker.handle_command(choice);
            assert!(b.worker.external_load.is_none());
        }
        // Left alone it is shown.
        let _ = b.worker.handle_command(load());
        while b.worker.external_load.is_some() {
            b.worker.poll_external_load();
        }
        assert_eq!(b.worker.subtitle_source, SubtitleSource::External);
        test_util::remove(&sub);
    }

    /// Regression: a file with other than square pixels, or filmed upright, was measured by its
    /// columns and rows alone.
    #[test]
    fn the_shape_of_the_picture_minds_its_pixels_and_its_turn() {
        assert!((shown_aspect(720, 576, (64, 45), 0) - 16.0 / 9.0).abs() < 0.001);
        assert!((shown_aspect(1920, 1080, (1, 1), 90) - 9.0 / 16.0).abs() < 0.001);
        assert_eq!(shown_aspect(0, 0, (1, 1), 0), 0.0);
    }

    /// Regression: whatever subtitles came first in the file were on the picture until the host
    /// had chosen, and for good where it chose nothing.
    #[test]
    fn a_host_that_chooses_the_subtitles_begins_without_any() {
        for first in [true, false] {
            let mut fake = Fake::new(3.0);
            fake.config.first_subtitles = first;
            let ((handle, _frames, _states), _) = fake.start();
            assert_eq!(handle.state().selected_subtitle_id.is_some(), first);
        }
    }

    #[test]
    fn fake_engine_audio_track_switching() {
        let ((handle, _frames, _states), selects) = Fake::new(2.0).start();
        handle.send(EngineCommand::NextAudioTrack).expect("next");
        wait_for(&handle, "second track", |s| s.selected_audio_id == Some(4));
        handle.send(EngineCommand::NextAudioTrack).expect("next");
        wait_for(&handle, "wrap", |s| s.selected_audio_id == Some(2));
        handle.send(EngineCommand::SelectAudio(4)).expect("select");
        wait_for(&handle, "select", |s| s.selected_audio_id == Some(4));
        // Unknown ids and re-selecting the current track change nothing.
        handle
            .send(EngineCommand::SelectAudio(99))
            .expect("unknown");
        handle.send(EngineCommand::SelectAudio(4)).expect("same");
        thread::sleep(Duration::from_millis(50));
        assert_eq!(handle.state().selected_audio_id, Some(4));
        assert_eq!(selects.load(Ordering::SeqCst), 3);
        handle.join();
    }

    #[test]
    fn select_audio_delivers_the_new_track() {
        let selects = Arc::new(AtomicUsize::new(0));
        let mut demuxer = Box::new(FakeDemuxer::new(20.0, Arc::clone(&selects)));
        demuxer.add_audio_packets();
        let delivered = Arc::clone(&demuxer.delivered_audio);
        let decoder = Box::new(FakeDecoder {
            dmabuf: false,
            fail: None,
            fail_msg: "",
            decodes: Arc::new(AtomicUsize::new(0)),
            floors: Arc::default(),
        });
        let config = EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: false,
            ..EngineConfig::default()
        };
        let (handle, _frames, _states) =
            launch(config, demuxer, Some(decoder), None).expect("launch");

        let st = handle.state();
        assert_eq!(st.selected_audio_id, Some(2));
        let langs: Vec<&str> = st.audio_tracks.iter().map(|t| t.lang.as_str()).collect();
        assert_eq!(langs, ["ita", "eng"]);
        assert!(st.audio_tracks[0].default && !st.audio_tracks[1].default);
        let titles: Vec<&str> = st.chapters.iter().map(|c| c.title.as_str()).collect();
        assert_eq!(titles, ["Intro", "Credits"]);
        assert_eq!(st.chapters[1].start_secs, 10.0);

        let deadline = Instant::now() + TIMEOUT;
        while !delivered.lock().unwrap().contains(&2) {
            assert!(Instant::now() < deadline, "no audio from track 2");
            thread::sleep(Duration::from_millis(5));
        }
        handle.send(EngineCommand::SelectAudio(4)).expect("select");
        wait_for(&handle, "track 4", |s| s.selected_audio_id == Some(4));
        let switched_at = delivered.lock().unwrap().len();
        loop {
            let got = delivered.lock().unwrap().clone();
            if got[switched_at..].len() >= 3 {
                assert!(got[switched_at..].iter().all(|&id| id == 4), "{got:?}");
                break;
            }
            assert!(Instant::now() < deadline, "no audio from track 4");
            thread::sleep(Duration::from_millis(5));
        }
        // And back again.
        handle.send(EngineCommand::SelectAudio(2)).expect("select");
        wait_for(&handle, "track 2", |s| s.selected_audio_id == Some(2));
        let switched_at = delivered.lock().unwrap().len();
        loop {
            let got = delivered.lock().unwrap().clone();
            if got[switched_at..].len() >= 3 {
                assert!(got[switched_at..].iter().all(|&id| id == 2), "{got:?}");
                break;
            }
            assert!(Instant::now() < deadline, "no audio from track 2 again");
            thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(selects.load(Ordering::SeqCst), 2);
        handle.join();
    }

    #[test]
    fn fake_engine_prefers_dmabuf_and_falls_back() {
        let mut fake = Fake::new(1.0);
        fake.dmabuf = true;
        fake.config.prefer_dmabuf = true;
        let ((handle, frames, _), _) = fake.start();
        let f = frame_where(&frames, "zero-copy frame", |_| true);
        assert!(f.is_zero_copy());
        let st = wait_for(&handle, "zero-copy state", |s| s.zero_copy_active);
        assert_eq!(st.pixel_format, "p010");
        assert_eq!((st.width, st.height), (60, 30));
        assert_eq!(st.transfer, TransferFunction::Pq);
        drop(handle);

        // The backend cannot export: CPU frames from the same engine path.
        let mut fake = Fake::new(1.0);
        fake.config.prefer_dmabuf = true;
        let ((handle, frames, _), _) = fake.start();
        let got = collect_for(&frames, Duration::from_millis(300));
        assert!(!got.is_empty());
        assert!(got.iter().all(|f| !f.is_zero_copy()));
        assert!(!handle.state().zero_copy_active);
        drop(handle);

        // Not preferred: never asks for DMA-BUFs even when available.
        let mut fake = Fake::new(1.0);
        fake.dmabuf = true;
        let ((handle, frames, _), _) = fake.start();
        assert!(!frame_where(&frames, "cpu frame", |_| true).is_zero_copy());
        drop(handle);
    }

    fn inputs(queued: usize, max_queued: usize, pending: usize, audio_low: bool) -> ReadInputs {
        ReadInputs {
            has_video: true,
            paused: false,
            preview_pending: false,
            queued,
            max_queued,
            pending,
            pending_bytes: 0,
            max_pending: MAX_PENDING_VIDEO_PACKETS,
            max_pending_bytes: MAX_PENDING_VIDEO_BYTES,
            audio_low,
            waiting_for_video: false,
        }
    }

    #[test]
    fn starving_audio_is_read_past_a_full_one_picture_queue() {
        // Regression (frozen 4K P010 playback): one picture queued with a
        // one-picture limit while the audio output has drained. The old rule
        // (`audio_low && video_room`) stopped reading here, so the clock that
        // only audio moves never reached the queued picture: livelock.
        assert!(read_decision(&inputs(1, 1, 0, true)));
        // Video packets read meanwhile wait in `pending_video`, up to a cap.
        assert!(read_decision(&inputs(
            1,
            1,
            MAX_PENDING_VIDEO_PACKETS - 1,
            true
        )));
        assert!(!read_decision(&inputs(
            1,
            1,
            MAX_PENDING_VIDEO_PACKETS,
            true
        )));
        // Audio full and the picture queue full: nothing to do.
        assert!(!read_decision(&inputs(1, 1, 0, false)));
        // Room for pictures: read, unless packets already wait to be decoded.
        assert!(read_decision(&inputs(1, 4, 0, false)));
        assert!(!read_decision(&inputs(1, 4, 3, false)));
        // An empty picture queue reads at once.
        assert!(read_decision(&inputs(0, 1, 0, false)));
        assert!(
            !read_decision(&inputs(0, 1, 2, false)),
            "decode pending first"
        );

        // Audio only: throttled by the audio buffer alone.
        let audio_only = |audio_low| ReadInputs {
            has_video: false,
            ..inputs(0, 4, 0, audio_low)
        };
        assert!(read_decision(&audio_only(true)));
        assert!(!read_decision(&audio_only(false)));

        // Paused: only a paused-seek preview reads, and only when nothing
        // is queued or pending.
        let paused = |preview_pending, queued, pending| ReadInputs {
            paused: true,
            preview_pending,
            ..inputs(queued, 1, pending, true)
        };
        assert!(read_decision(&paused(true, 0, 0)));
        assert!(!read_decision(&paused(true, 0, 1)));
        assert!(!read_decision(&paused(true, 1, 0)));
        assert!(!read_decision(&paused(false, 0, 0)));

        // Buffering for pictures: a full audio buffer does not stop the
        // reads (interleaving, deep decoder output delay), up to the cap.
        let waiting = |queued, pending| ReadInputs {
            waiting_for_video: true,
            ..inputs(queued, 4, pending, false)
        };
        assert!(read_decision(&waiting(1, 0)));
        assert!(read_decision(&waiting(0, 3)));
        assert!(read_decision(&waiting(1, MAX_PENDING_VIDEO_PACKETS - 1)));
        assert!(!read_decision(&waiting(1, MAX_PENDING_VIDEO_PACKETS)));
        // The packets' bytes are capped too.
        let heavy = |audio_low, waiting_for_video, pending_bytes| ReadInputs {
            pending_bytes,
            waiting_for_video,
            ..inputs(1, 1, 4, audio_low)
        };
        assert!(read_decision(&heavy(
            true,
            false,
            MAX_PENDING_VIDEO_BYTES - 1
        )));
        assert!(!read_decision(&heavy(true, false, MAX_PENDING_VIDEO_BYTES)));
        assert!(read_decision(&heavy(
            false,
            true,
            MAX_PENDING_VIDEO_BYTES - 1
        )));
        assert!(!read_decision(&heavy(false, true, MAX_PENDING_VIDEO_BYTES)));
        // ... but never while paused (no preview), nor without video.
        assert!(!read_decision(&ReadInputs {
            paused: true,
            ..waiting(0, 0)
        }));
    }

    #[test]
    fn fake_engine_plays_through_a_one_picture_queue() {
        // A surface-allocation failure on the first packet drops the
        // zero-copy queue to one picture; the rest is read ahead into
        // `pending_video` and still plays in order to the end.
        let mut fake = Fake::new(1.0);
        fake.dmabuf = true;
        fake.config.prefer_dmabuf = true;
        fake.fail = Some((0.0, 0.01));
        fake.fail_msg = "VA surface allocation failed";
        let ((handle, frames, _), _) = fake.start();
        let got = collect_for(&frames, Duration::from_millis(1600));
        // (A busy machine shows some too late, and those are left out.)
        assert!(got.len() >= 12, "only {} frames", got.len());
        assert_increasing(&got);
        assert!(got.iter().all(|f| f.is_zero_copy()));
        let st = wait_for(&handle, "end", |s| s.ended);
        assert_eq!(st.decoded_frames, 24);
        assert!(st.loaded);
        drop(handle);
    }

    #[test]
    fn fake_engine_survives_decode_errors() {
        let mut fake = Fake::new(1.0);
        fake.fail = Some((0.2, 0.4));
        let ((handle, frames, _), _) = fake.start();
        let after = frame_where(&frames, "frame after errors", |f| f.pts_secs() >= 0.4);
        assert!(after.pts_secs() < 0.6);
        let st = wait_for(&handle, "end", |s| s.ended);
        // Recoverable mid-stream: a `warning`, never the fatal `error`.
        assert!(st
            .warning
            .as_deref()
            .unwrap_or("")
            .contains("corrupt slice"));
        assert_eq!(st.error, None);
        assert_eq!(st.decoded_frames, 20);
        assert!(st.loaded);
        drop(handle);
    }

    #[test]
    fn fake_engine_recovers_from_one_bad_first_packet() {
        let mut fake = Fake::new(1.0);
        fake.fail = Some((0.0, 0.01));
        let ((handle, frames, _), _) = fake.start();
        frame_where(&frames, "frame after the bad first packet", |_| true);
        let st = wait_for(&handle, "end", |s| s.ended);
        // Recovered before the first picture: never a fatal `error` (hosts
        // fall back to another player on one), only the diagnostics.
        assert_eq!(st.error, None);
        assert!(handle.diagnostics().drops.decode_error >= 1);
        assert_eq!(st.decoded_frames, 24);
        assert!(st.loaded);
        drop(handle);
    }

    #[test]
    fn fake_engine_stops_on_repeated_errors_before_the_first_picture() {
        let mut fake = Fake::new(1.0);
        fake.fail = Some((0.0, 10.0));
        let decodes = Arc::clone(&fake.decodes);
        let ((handle, _frames, _), _) = fake.start();
        let st = wait_for(&handle, "fatal stop", |s| !s.loaded);
        assert!(st.error.as_deref().unwrap_or("").contains("corrupt slice"));
        assert_eq!(st.decoded_frames, 0);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(decodes.load(Ordering::SeqCst), 3);
        drop(handle);
    }

    #[test]
    fn fake_engine_stops_at_once_on_a_dead_hardware_session() {
        let mut fake = Fake::new(1.0);
        fake.fail = Some((0.0, 10.0));
        fake.fail_msg = "vaSyncSurface failed: internal decoding error (VAStatus 0x17)";
        let decodes = Arc::clone(&fake.decodes);
        let ((handle, _frames, _), _) = fake.start();
        let st = wait_for(&handle, "fatal stop", |s| !s.loaded);
        assert!(st.error.as_deref().unwrap_or("").contains("VAStatus 0x17"));
        assert_eq!(st.decoded_frames, 0);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(decodes.load(Ordering::SeqCst), 1);
        assert!(hwdec_session_dead("Internal Decoding Error"));
        assert!(!hwdec_session_dead("corrupt slice"));
        drop(handle);
    }

    #[test]
    fn fake_engine_start_position_and_seek_clamping() {
        let mut fake = Fake::new(2.0);
        fake.config.start_secs = 1.2;
        let ((handle, frames, _), _) = fake.start();
        let first = frame_where(&frames, "first frame", |_| true);
        assert!(
            (first.pts_secs() - 1.2).abs() < 1e-6,
            "pts {}",
            first.pts_secs()
        );

        // Past the end: clamps to the duration, shows the last picture, ends.
        handle.send(EngineCommand::Pause).expect("pause");
        handle
            .send(EngineCommand::SeekAbsolute(99.0))
            .expect("seek");
        let last = frame_where(&frames, "last picture", |f| f.pts_secs() > 1.9);
        assert!(
            (last.pts_secs() - 1.96).abs() < 1e-6,
            "pts {}",
            last.pts_secs()
        );
        let st = wait_for(&handle, "end", |s| s.ended);
        assert_eq!(st.position_secs, 2.0);
        // Before the start: clamps to 0.
        handle
            .send(EngineCommand::SeekRelative(-99.0))
            .expect("seek");
        let f = frame_where(&frames, "start picture", |f| f.pts_secs() < 0.01);
        assert_eq!(f.pts_secs(), 0.0);
        let st = wait_for(&handle, "rewound", |s| !s.ended);
        assert_eq!(st.position_secs, 0.0);
        // Non-finite seeks are ignored.
        handle
            .send(EngineCommand::SeekAbsolute(f64::NAN))
            .expect("nan");
        handle
            .send(EngineCommand::SeekRelative(f64::INFINITY))
            .expect("inf");
        thread::sleep(Duration::from_millis(50));
        assert_eq!(handle.state().position_secs, 0.0);
        drop(handle);
    }

    #[test]
    fn stop_is_idempotent_and_drop_joins() {
        let ((handle, frames, states), _) = Fake::new(30.0).start();
        handle.stop();
        handle.stop();
        assert!(handle.send(EngineCommand::Pause).is_err());
        let started = Instant::now();
        drop(handle);
        assert!(started.elapsed() < Duration::from_secs(1));
        // The worker is gone: both channels disconnect once drained.
        while frames.try_recv().is_ok() {}
        assert!(matches!(
            frames.recv_timeout(Duration::from_millis(200)),
            Err(channel::RecvTimeoutError::Disconnected)
        ));
        let last = states.try_iter().last().expect("final state");
        assert!(!last.loaded);
    }

    #[test]
    fn start_reports_unopenable_sources() {
        let err = PlayerEngine::start(EngineConfig::new("/nonexistent/veylo/engine.mkv"))
            .expect_err("missing file");
        assert!(matches!(err, PlayerError::Io(_)), "{err}");
    }

    // -- real clips: ffmpeg + VA-API -----------------------------------------------

    fn require_vaapi() -> bool {
        std::env::var("VEYLO_REQUIRE_VAAPI").is_ok_and(|v| v == "1")
    }

    fn skip(why: &str) {
        assert!(
            !require_vaapi(),
            "VA-API engine test required but unavailable: {why}"
        );
        eprintln!("skipping engine VA-API test: {why}");
    }

    #[cfg(not(target_os = "linux"))]
    fn vaapi_h264_ready() -> bool {
        skip("VA-API is Linux-only");
        false
    }

    #[cfg(target_os = "linux")]
    fn vaapi_h264_ready() -> bool {
        match crate::hwdec::probe_vaapi() {
            Ok(info) if info.profiles.iter().any(|p| p.starts_with("VAProfileH264")) => true,
            Ok(info) => {
                skip(&format!("{} has no H.264 profiles", info.device_path));
                false
            }
            Err(e) => {
                skip(&e.to_string());
                false
            }
        }
    }

    /// 3 s 320x240 H.264 (B-frames) + AAC + an embedded SRT track in MKV.
    fn make_mkv(name: &str) -> Option<PathBuf> {
        let srt = test_util::write_temp(
            &format!("{name}.srt"),
            "1\n00:00:00,000 --> 00:00:03,000\nEmbedded line\n\n",
        )?;
        let srt_arg = srt.to_string_lossy().into_owned();
        let args = [
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=25:duration=3",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=3",
            "-i",
            &srt_arg,
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:s",
            "-c:v",
            "libx264",
            "-g",
            "10",
            "-keyint_min",
            "10",
            "-sc_threshold",
            "0",
            "-bf",
            "2",
            "-pix_fmt",
            "yuv420p",
            "-c:a",
            "aac",
            "-ac",
            "2",
            "-c:s",
            "srt",
            "-shortest",
        ];
        let out = test_util::ffmpeg_sample(&format!("{name}.mkv"), &args);
        test_util::remove(&srt);
        if out.is_none() {
            skip("ffmpeg could not make the H.264/AAC/SRT clip");
        }
        out
    }

    fn real_config(path: &Path) -> EngineConfig {
        EngineConfig {
            source: path.to_string_lossy().into_owned(),
            enable_audio_output: false,
            ..EngineConfig::default()
        }
    }

    #[test]
    fn real_clip_full_session() {
        if !vaapi_h264_ready() {
            return;
        }
        let Some(clip) = make_mkv("engine-session") else {
            return;
        };
        let Some(ext) = test_util::write_temp(
            "engine-session-external.srt",
            "1\n00:00:00,000 --> 00:00:10,000\nExternal line\n\n",
        ) else {
            return;
        };
        let (handle, frames, _states) = PlayerEngine::start(real_config(&clip)).expect("start");

        let st = handle.state();
        assert!(st.loaded);
        assert_eq!(st.codec, "h264");
        assert!(!st.hwdec.is_empty());
        assert_eq!((st.width, st.height), (320, 240));
        assert!(
            (st.duration_secs - 3.0).abs() < 0.1,
            "duration {}",
            st.duration_secs
        );
        assert_eq!(st.audio_tracks.len(), 1);
        assert_eq!(st.subtitle_tracks.len(), 1);
        assert!(st.selected_subtitle_id.is_some());

        // Frames arrive in presentation order, B-frames reordered.
        let got = collect_for(&frames, Duration::from_millis(800));
        assert!(got.len() >= 10, "only {} frames", got.len());
        assert!(got[0].pts_secs() < 0.2, "first pts {}", got[0].pts_secs());
        assert_increasing(&got);
        assert!(got.iter().all(|f| (f.width(), f.height()) == (320, 240)));
        // (A state from before the last of them were counted may still be the newest.)
        let st = wait_for(&handle, "embedded subtitle", |s| {
            s.subtitle_text.as_deref() == Some("Embedded line")
                && s.decoded_frames >= got.len() as u64
        });
        assert_eq!(st.pixel_format, "nv12");

        // Pause freezes the clock and the frames.
        handle.send(EngineCommand::Pause).expect("pause");
        let st = wait_for(&handle, "pause", |s| s.paused);
        while frames.try_recv().is_ok() {}
        thread::sleep(Duration::from_millis(300));
        assert!(frames.try_recv().is_err(), "frame delivered while paused");
        assert_eq!(handle.state().position_secs, st.position_secs);

        // A paused seek still shows the picture at the target.
        handle.send(EngineCommand::SeekAbsolute(2.0)).expect("seek");
        let f = frame_where(&frames, "preview", |_| true);
        assert!(
            (f.pts_secs() - 2.0).abs() < 0.02,
            "preview pts {}",
            f.pts_secs()
        );
        let st = wait_for(&handle, "seek position", |s| {
            (s.position_secs - 2.0).abs() < 1e-6
        });
        assert!(st.paused);

        handle.send(EngineCommand::SetSpeed(1.5)).expect("speed");
        wait_for(&handle, "speed", |s| s.speed == 1.5);

        handle.send(EngineCommand::Play).expect("play");
        wait_for(&handle, "resume", |s| !s.paused);
        let f = frame_where(&frames, "frame after resume", |f| f.pts_secs() > 2.0);
        assert!(f.pts_secs() < 2.5, "pts {}", f.pts_secs());

        handle
            .send(EngineCommand::LoadExternalSubtitle(ext.clone().into()))
            .expect("external");
        wait_for(&handle, "external subtitle", |s| {
            s.has_external_subtitle
                && s.using_external_subtitle
                && s.subtitle_text.as_deref() == Some("External line")
        });
        handle
            .send(EngineCommand::SetSubtitleEnabled(false))
            .expect("hide");
        wait_for(&handle, "hidden subtitle", |s| {
            !s.subtitle_enabled && s.subtitle_text.is_none()
        });

        let st = wait_for(&handle, "end", |s| s.ended);
        assert!((st.position_secs - st.duration_secs).abs() < 1e-9);
        assert!(st.error.is_none(), "error: {:?}", st.error);

        // Backwards seek after the end plays again. Nothing is produced
        // once ended, so pictures still queued for us are all stale.
        while frames.try_recv().is_ok() {}
        handle.send(EngineCommand::SeekAbsolute(0.4)).expect("seek");
        let f = frame_where(&frames, "replay", |_| true);
        assert!((f.pts_secs() - 0.4).abs() < 0.02, "pts {}", f.pts_secs());

        let started = Instant::now();
        handle.join();
        assert!(started.elapsed() < Duration::from_secs(2));
        test_util::remove(&clip);
        test_util::remove(&ext);
    }

    #[test]
    fn real_clip_start_offset_dmabuf_preference_and_drop() {
        if !vaapi_h264_ready() {
            return;
        }
        let Some(clip) = make_mkv("engine-offset") else {
            return;
        };
        let mut config = real_config(&clip);
        config.start_secs = 1.0;
        config.prefer_dmabuf = true;
        let (handle, frames, _states) = PlayerEngine::start(config).expect("start");
        let first = frame_where(&frames, "first frame", |_| true);
        assert!(
            (first.pts_secs() - 1.0).abs() < 0.02,
            "first pts {}",
            first.pts_secs()
        );
        let more = collect_for(&frames, Duration::from_millis(300));
        assert!(!more.is_empty());
        // Whichever path the backend took, the state reports it.
        let st = handle.state();
        assert_eq!(
            st.zero_copy_active,
            more.last().is_some_and(EngineFrame::is_zero_copy)
        );
        let started = Instant::now();
        drop(handle);
        assert!(started.elapsed() < Duration::from_secs(2));
        test_util::remove(&clip);
    }

    #[test]
    fn real_clip_over_http_with_secret_headers() {
        use crate::io::test_server::{ServerOptions, TestServer};
        if !vaapi_h264_ready() {
            return;
        }
        let Some(clip) = make_mkv("engine-http") else {
            return;
        };
        let bytes = std::fs::read(&clip).expect("read clip");
        test_util::remove(&clip);
        let server = TestServer::start(
            vec![("/media/clip.mkv", bytes)],
            ServerOptions {
                required_header: Some(("authorization".into(), "Bearer s3cr3t".into())),
                ..ServerOptions::default()
            },
        );
        let url = format!("{}?token=s3cr3t", server.url("/media/clip.mkv"));

        // Without the header the server refuses; the error names no secret.
        let err = PlayerEngine::start(real_config(Path::new(&url))).expect_err("403");
        assert!(!err.to_string().contains("s3cr3t"), "{err}");

        let config = EngineConfig {
            source: url,
            headers: vec![("Authorization".into(), "Bearer s3cr3t".into())],
            enable_audio_output: false,
            ..EngineConfig::default()
        };
        assert!(!format!("{config:?}").contains("s3cr3t"));
        let (handle, frames, _) = PlayerEngine::start(config).expect("start over http");
        let got = collect_for(&frames, Duration::from_millis(500));
        assert!(got.len() >= 5, "only {} frames", got.len());
        assert_increasing(&got);
        let st = handle.state();
        assert!(st.error.is_none());
        let stats = st.http_stats.expect("http stats");
        assert!(
            stats.http_requests > 0 && stats.total_downloaded_bytes > 0,
            "{stats:?}"
        );
        handle.join();
    }

    // -- subtitle regions and frame capture ------------------------------------

    #[test]
    fn fake_engine_subtitle_regions_split_top_signs_and_bottom_dialogue() {
        const ASS_TRACK: u32 = 11;
        let header = "[Script Info]\nScriptType: v4.00+\n\n[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,Arial,20,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,2,2,10,10,10,1\n\
Style: Sign,Arial,20,&H0000FFFF,&H000000FF,&H00000000,&H00000000,-1,0,0,0,100,100,0,0,1,2,2,8,10,10,10,1\n";
        let mut fake = Fake::new(3.0);
        fake.extra_subs.push((
            sub_track(ASS_TRACK, SubtitleCodec::Ass, header.as_bytes()),
            vec![
                sub_packet(ASS_TRACK, 0.0, 3.0, b"0,0,Sign,,0,0,0,,Top sign".to_vec()),
                sub_packet(
                    ASS_TRACK,
                    0.0,
                    3.0,
                    b"1,0,Default,,0,0,0,,Dialogue line".to_vec(),
                ),
            ],
        ));
        let ((handle, frames, _states), _) = fake.start();
        frame_where(&frames, "first frame", |_| true);
        // The plain SRT track: one bottom region.
        let st = wait_for(&handle, "srt region", |s| !s.subtitle_regions.is_empty());
        assert_eq!(st.subtitle_regions.len(), 1);
        assert_eq!(st.subtitle_regions[0].align, crate::SubtitleAlign::Bottom);
        assert_eq!(st.subtitle_regions[0].text, "Embedded line");

        handle
            .send(EngineCommand::SelectSubtitle(Some(ASS_TRACK)))
            .expect("ass");
        let st = wait_for(&handle, "two regions", |s| s.subtitle_regions.len() == 2);
        let [top, bottom] = &st.subtitle_regions[..] else {
            unreachable!()
        };
        assert_eq!(top.align, crate::SubtitleAlign::Top);
        assert_eq!(top.text, "Top sign");
        assert!(top.spans.iter().all(|s| s.bold), "sign style");
        assert_eq!(bottom.align, crate::SubtitleAlign::Bottom);
        assert_eq!(bottom.text, "Dialogue line");
        // The merged text has both cues in one block.
        let text = st.subtitle_text.expect("merged text");
        assert!(
            text.contains("Top sign") && text.contains("Dialogue line"),
            "{text}"
        );

        handle
            .send(EngineCommand::SetSubtitleEnabled(false))
            .expect("hide");
        wait_for(&handle, "hidden", |s| s.subtitle_regions.is_empty());
        handle
            .send(EngineCommand::SetSubtitleEnabled(true))
            .expect("show");
        wait_for(&handle, "shown", |s| s.subtitle_regions.len() == 2);
        handle
            .send(EngineCommand::SelectSubtitle(None))
            .expect("off");
        let st = wait_for(&handle, "off", |s| s.subtitle_regions.is_empty());
        assert!(st.subtitle_text.is_none());
    }

    #[test]
    fn fake_engine_captures_the_newest_cpu_frame() {
        let ((handle, frames, _states), _) = Fake::new(3.0).start();
        let shown = frame_where(&frames, "first frame", |_| true);
        assert!(!shown.is_zero_copy());
        let captured = handle
            .capture_cpu_frame()
            .expect("capture")
            .expect("a CPU frame was shown");
        assert_eq!((captured.width, captured.height), (16, 8));
        assert_eq!(captured.format, PixelFormat::Rgba8);
        assert_eq!(captured.y_plane.len(), 16 * 8 * 4);

        // Paused: the picture on screen stays the one captured.
        handle.send(EngineCommand::Pause).expect("pause");
        wait_for(&handle, "paused", |s| s.paused);
        let a = handle.capture_frame().expect("capture").expect("frame");
        let b = handle.capture_frame().expect("capture").expect("frame");
        assert_eq!(a, b, "same picture while paused");
        assert!(a.pts_secs >= captured.pts_secs);

        handle.stop();
        assert!(handle.capture_cpu_frame().is_err(), "stopped engine");
        handle.join();
    }

    #[test]
    fn fake_engine_capture_is_none_for_zero_copy_frames() {
        let mut fake = Fake::new(3.0);
        fake.dmabuf = true;
        fake.config.prefer_dmabuf = true;
        let ((handle, frames, _states), _) = fake.start();
        frame_where(&frames, "zero-copy frame", EngineFrame::is_zero_copy);
        assert_eq!(handle.capture_cpu_frame().expect("capture"), None);
        handle.join();
    }

    fn capture(w: &mut Worker) -> Receiver<Option<VideoFrame>> {
        let (tx, rx) = channel::bounded(1);
        let _ = w.handle_command(EngineCommand::CaptureCpuFrame(FrameReply(tx)));
        rx
    }

    #[test]
    fn playback_copies_pictures_only_once_a_capture_was_asked_for() {
        let mut b = playing_worker(10.0);
        let w = &mut b.worker;
        assert!(!w.clock_frozen());
        w.deliver(EngineFrame::Cpu(cpu_frame(1.0)));
        assert!(w.last_cpu_frame.is_none(), "no copy while playing");
        assert!(w.last_cpu_missed);
        // While playing, a capture gets the next picture shown.
        let rx = capture(w);
        assert!(rx.try_recv().is_err(), "waits for the next picture");
        w.deliver(EngineFrame::Cpu(cpu_frame(1.04)));
        let got = rx.try_recv().expect("answered").expect("a CPU picture");
        assert_eq!(got.pts_secs, 1.04);
        // Answered: copying stops again (a one-off screenshot must not
        // leave a copy per picture switched on).
        assert!(!w.capture_armed);
        w.deliver(EngineFrame::Cpu(cpu_frame(1.08)));
        assert!(w.last_cpu_frame.is_none(), "no copy after the capture");
        assert!(w.last_cpu_missed);
        // The next capture gets the next picture shown again.
        let rx = capture(w);
        assert!(rx.try_recv().is_err(), "waits for the next picture");
        w.deliver(EngineFrame::Cpu(cpu_frame(1.12)));
        let got = rx.try_recv().expect("answered").expect("a CPU picture");
        assert_eq!(got.pts_secs, 1.12);
        assert!(!w.capture_armed);
        // Zero-copy pictures: none, also for a waiting capture.
        w.deliver(EngineFrame::ZeroCopy(zero_copy_frame(1.16)));
        assert_eq!(capture(w).try_recv().expect("answered"), None);
    }

    #[test]
    fn first_capture_after_pausing_playback_takes_the_next_queued_picture() {
        let mut b = playing_worker(10.0);
        let w = &mut b.worker;
        w.queue.clear();
        w.pending_video.clear();
        w.deliver(EngineFrame::Cpu(cpu_frame(1.0)));
        w.queue.push_back(EngineFrame::Cpu(cpu_frame(1.04)));
        // Asked while playing, then paused before the next picture.
        let waiting = capture(w);
        assert!(waiting.try_recv().is_err());
        let _ = w.handle_command(EngineCommand::Pause);
        let a = waiting
            .try_recv()
            .expect("answered")
            .expect("a CPU picture");
        assert_eq!(a.pts_secs, 1.04);
        // Asked while paused: the same picture, at once.
        let b = capture(w)
            .try_recv()
            .expect("answered")
            .expect("a CPU picture");
        assert_eq!(a, b);
        // Paused seek previews (scrubbing) are not copied one by one.
        w.deliver(EngineFrame::Cpu(cpu_frame(2.0)));
        assert!(w.last_cpu_frame.is_none(), "no copy per scrubbed picture");
        assert!(w.last_cpu_missed);
        // A capture there, with nothing queued, re-shows the picture on
        // screen through the paused preview path and waits for it.
        w.queue.clear();
        w.preview_pending = false;
        let waiting = capture(w);
        assert!(
            waiting.try_recv().is_err(),
            "waits for the re-shown picture"
        );
        assert!(w.capture_armed && w.preview_pending);
        w.deliver(EngineFrame::Cpu(cpu_frame(2.0)));
        let got = waiting
            .try_recv()
            .expect("answered")
            .expect("a CPU picture");
        assert_eq!(got.pts_secs, 2.0);
        assert!(!w.capture_armed);
    }

    #[test]
    fn frame_copies_reuse_buffers_and_replies_compare_by_channel() {
        let mut slot = None;
        let first = cpu_frame(1.0);
        copy_frame_into(&mut slot, &first);
        assert_eq!(slot.as_ref(), Some(&first));
        let ptr = slot.as_ref().unwrap().y_plane.as_ptr();
        let mut second = cpu_frame(2.0);
        second.y_plane.iter_mut().for_each(|b| *b = 7);
        second.rotation_deg = 90;
        copy_frame_into(&mut slot, &second);
        assert_eq!(slot.as_ref(), Some(&second));
        assert_eq!(
            slot.as_ref().unwrap().y_plane.as_ptr(),
            ptr,
            "buffer reused"
        );

        let (tx, _rx) = channel::bounded(1);
        let (other, _orx) = channel::bounded(1);
        let reply = FrameReply(tx);
        assert_eq!(reply, reply.clone());
        assert_ne!(reply, FrameReply(other));
    }

    // -- software decoding, hardware-to-software switch, separate audio --------

    #[test]
    fn config_defaults_prefer_hwdec_and_redact_audio_url() {
        let config = EngineConfig::new("movie.mkv");
        assert!(config.prefer_hwdec);
        assert!(config.audio_url.is_none());
        assert!(config.audio_url().is_none());
        let config = EngineConfig {
            audio_url: Some("https://user:pw@cdn.test/a/b/audio.m4a?token=AUDIOSECRET#f".into()),
            ..EngineConfig::new("https://cdn.test/v/video.mp4?token=VIDEOSECRET")
        };
        let debug = format!("{config:?}");
        for secret in ["AUDIOSECRET", "VIDEOSECRET", "user", "pw@"] {
            assert!(!debug.contains(secret), "{secret} leaked: {debug}");
        }
        assert!(debug.contains("audio.m4a"), "{debug}");
        assert!(debug.contains("prefer_hwdec: true"), "{debug}");
        // A blank audio source counts as none.
        let blank = EngineConfig {
            audio_url: Some("   ".into()),
            ..EngineConfig::new("movie.mkv")
        };
        assert!(blank.audio_url().is_none());
    }

    fn track(codec: VideoCodec) -> VideoTrackInfo {
        VideoTrackInfo {
            track_id: 1,
            codec,
            width: 160,
            height: 120,
            fps: 25.0,
            timescale: 1000,
            duration_secs: 1.0,
            extra_data: Vec::new(),
            nal_length_size: 4,
            color_space: None,
            color_range: None,
            transfer: None,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            dolby_vision_profile: None,
            dolby_vision_base: None,
        }
    }

    #[test]
    fn prefer_hwdec_false_opens_the_software_decoder() {
        for codec in [
            VideoCodec::H264,
            VideoCodec::Hevc,
            VideoCodec::Vp9,
            VideoCodec::Av1,
        ] {
            let (dec, hardware) = open_video(&track(codec), false).expect("ours is everywhere");
            assert!(!hardware && dec.name().starts_with("sw-"), "{}", dec.name());
        }
        // Neither path decodes an unknown codec; the error names both.
        let unknown = track(VideoCodec::Unknown("mpeg1".into()));
        assert!(open_video(&unknown, false).is_err());
        let Err(e) = open_video(&unknown, true) else {
            panic!("an unknown codec opened");
        };
        assert!(e.to_string().contains("software decoder"), "{e}");
    }

    #[test]
    fn software_engine_plays_a_real_clip() {
        let Some(path) = test_util::ffmpeg_sample("engine_sw.mkv", &test_util::h264_aac_args())
        else {
            return;
        };
        let config = EngineConfig {
            prefer_hwdec: false,
            prefer_dmabuf: true,
            enable_audio_output: false,
            ..EngineConfig::new(path.to_string_lossy())
        };
        let (handle, frames, _) = PlayerEngine::start(config).expect("start");
        let frame = frame_where(&frames, "software picture", |_| true);
        assert!(
            matches!(frame, EngineFrame::Cpu(_)),
            "software frames are CPU frames"
        );
        let st = wait_for(&handle, "decoded frames", |s| s.decoded_frames > 3);
        assert!(st.hwdec.starts_with("sw-"), "{}", st.hwdec);
        assert!(!st.zero_copy_active);
        drop(handle);
        test_util::remove(&path);
    }

    /// Stand-in for a software decoder after a hardware-to-software switch.
    struct SwFake;

    impl VideoDecoder for SwFake {
        fn name(&self) -> &str {
            "sw-fake"
        }
        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            Ok(vec![cpu_frame(packet.pts_secs)])
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn open_sw_fake(_: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
        Ok(Box::new(SwFake))
    }

    fn no_software(_: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
        Err(PlayerError::UnsupportedCodec("no software decoder".into()))
    }

    /// A just-opened "hardware" decoder that may ask for software instead.
    struct SlowCopyHw {
        prefers_software: bool,
    }

    impl VideoDecoder for SlowCopyHw {
        fn name(&self) -> &str {
            "hw-fake"
        }
        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            Ok(vec![cpu_frame(packet.pts_secs)])
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
        fn prefer_software_for_cpu_frames(&self) -> bool {
            self.prefers_software
        }
    }

    fn slow_copy_hw(prefers_software: bool) -> Box<dyn VideoDecoder> {
        Box::new(SlowCopyHw { prefers_software })
    }

    fn software_never_asked(_: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
        panic!("the software decoder must not be opened");
    }

    #[test]
    fn slow_copy_hardware_starts_in_software_for_cpu_pictures() {
        let t = track(VideoCodec::Hevc);
        let (dec, hw) = prefer_software_start(&t, slow_copy_hw(true), true, false, open_sw_fake);
        assert!(!hw);
        assert_eq!(dec.name(), "sw-fake");
    }

    #[test]
    fn slow_copy_hardware_is_kept_without_a_software_decoder() {
        let t = track(VideoCodec::Hevc);
        let (dec, hw) = prefer_software_start(&t, slow_copy_hw(true), true, false, no_software);
        assert!(hw);
        assert_eq!(dec.name(), "hw-fake");
    }

    #[test]
    fn start_keeps_its_decoder_unless_slow_copy_hardware_feeds_cpu_pictures() {
        let t = track(VideoCodec::Hevc);
        // Zero-copy output skips the CPU copy.
        let (dec, hw) =
            prefer_software_start(&t, slow_copy_hw(true), true, true, software_never_asked);
        assert!(hw);
        assert_eq!(dec.name(), "hw-fake");
        // Other hardware decoders copy out fast enough.
        let (dec, hw) =
            prefer_software_start(&t, slow_copy_hw(false), true, false, software_never_asked);
        assert!(hw);
        assert_eq!(dec.name(), "hw-fake");
        // A software decoder (forced or a fallback) is never reopened.
        let (dec, hw) =
            prefer_software_start(&t, Box::new(SwFake), false, false, software_never_asked);
        assert!(!hw);
        assert_eq!(dec.name(), "sw-fake");
    }

    /// A hand-driven worker whose "hardware" decoder fails with `fail_msg`
    /// for packets in `fail` and whose software opener is `sw_open`.
    fn hw_worker(fail: (f64, f64), fail_msg: &'static str, sw_open: SoftwareOpener) -> BuiltWorker {
        let demuxer = FakeDemuxer::new(2.0, Arc::default());
        let decoder = Box::new(FakeDecoder {
            dmabuf: true,
            fail: Some(fail),
            fail_msg,
            decodes: Arc::default(),
            floors: Arc::default(),
        });
        let config = EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: false,
            prefer_dmabuf: true,
            ..EngineConfig::default()
        };
        let mut b =
            build_worker_with(config, Box::new(demuxer), Some(decoder), true, None).expect("build");
        b.worker.sw_open = sw_open;
        b
    }

    fn pump_until(w: &mut Worker, what: &str, mut done: impl FnMut(&Worker) -> bool) {
        let until = Instant::now() + Duration::from_secs(20);
        let mut steps = 0;
        while steps < 2000 {
            if done(w) {
                return;
            }
            pump(w);
            if w.packet_awaited && Instant::now() < until {
                // (The thread that reads the file has not had its turn: that is no step.)
                std::thread::sleep(Duration::from_millis(1));
            } else {
                steps += 1;
            }
        }
        panic!("{what} never happened");
    }

    #[test]
    fn dead_hardware_session_switches_to_software_and_resumes() {
        let mut b = hw_worker(
            (0.0, 10.0),
            "vaSyncSurface failed: internal decoding error (VAStatus 0x17)",
            open_sw_fake,
        );
        let w = &mut b.worker;
        assert!(w.using_hwdec);
        assert_eq!(w.state.hwdec, "fake");
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        assert!(!w.fatal);
        assert!(!w.prefer_dmabuf);
        assert!(!w.state.zero_copy_active);
        assert_eq!(w.state.error, None);
        assert_eq!(w.state.hwdec, "sw-fake");
        assert_eq!(w.initial_hwdec_failures, 0);
        assert!(w.video_dec.is_some());
        // Playback goes on in software with CPU pictures.
        pump_until(w, "a software picture", |w| !w.queue.is_empty());
        assert!(matches!(w.queue[0], EngineFrame::Cpu(_)));
        assert!(w.state.loaded);
    }

    #[test]
    fn weak_processors_never_decode_4k_or_10_bit_hevc_above_1080p() {
        let mut t = track(VideoCodec::Hevc);
        (t.width, t.height) = (3840, 2160);
        assert!(software_decode_hopeless(true, &t));
        assert!(
            !software_decode_hopeless(false, &t),
            "desktops still fall back"
        );
        (t.width, t.height) = (3840, 1600);
        assert!(software_decode_hopeless(true, &t));
        // 8-bit HEVC at 1440p is still worth a software decoder.
        (t.width, t.height) = (2560, 1440);
        assert!(!software_decode_hopeless(true, &t));
        t.transfer = Some(TransferFunction::Pq);
        assert!(software_decode_hopeless(true, &t));
        (t.width, t.height) = (1920, 1080);
        assert!(!software_decode_hopeless(true, &t));
        // 10-bit H.264 above 1080p is rare and not HEVC: left alone.
        let mut h = track(VideoCodec::H264);
        (h.width, h.height, h.transfer) = (2560, 1440, Some(TransferFunction::Hlg));
        assert!(!software_decode_hopeless(true, &h));
    }

    #[test]
    fn repeated_hardware_errors_switch_to_software() {
        let mut b = hw_worker((0.0, 10.0), "corrupt slice", open_sw_fake);
        let w = &mut b.worker;
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        assert!(!w.fatal);
        assert_eq!(w.state.hwdec, "sw-fake");
        pump_until(w, "a software picture", |w| !w.queue.is_empty());
    }

    #[test]
    fn mid_stream_hardware_crash_switches_to_software() {
        // Pictures first, then the session dies at 1 s.
        let mut b = hw_worker((1.0, 10.0), "VAStatus 0x17", open_sw_fake);
        let w = &mut b.worker;
        pump_until(w, "hardware pictures", |w| !w.queue.is_empty());
        assert!(matches!(w.queue[0], EngineFrame::ZeroCopy(_)));
        assert!(w.state.decoded_frames > 0);
        // Jump to the failing part.
        w.seek_to(1.0);
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        assert!(!w.fatal);
        assert!(w.queue.iter().all(|f| matches!(f, EngineFrame::Cpu(_))));
    }

    #[test]
    fn hardware_crash_without_software_stops() {
        let mut b = hw_worker((0.0, 10.0), "VAStatus 0x17", no_software);
        let w = &mut b.worker;
        pump_until(w, "the fatal stop", |w| w.fatal);
        assert!(w.video_dec.is_none());
        assert!(!w.state.loaded);
        // A software decoder is never swapped.
        assert!(!w.switch_to_software(FallbackReason::SessionDead));
    }

    const AVD_LIMIT_MSG: &str =
        "avd-bitstream-limit: HEVC frame slice data (4500000 B) exceeds Apple AVD 4 MiB limit";

    fn video_packet(pts: f64) -> Packet {
        Packet {
            track_id: 1,
            kind: TrackKind::Video,
            pts_secs: pts,
            dts_secs: pts,
            duration_secs: 1.0 / FPS,
            is_keyframe: false,
            data: vec![0],
        }
    }

    #[test]
    fn dolby_vision_frames_get_the_reshaping_of_their_packets_rpu() {
        let mut demuxer = FakeDemuxer::new(1.0, Arc::default());
        let video = demuxer.info.video.as_mut().unwrap();
        video.codec = VideoCodec::Hevc;
        video.nal_length_size = 0;
        video.dolby_vision_profile = Some(5);
        let mut b = build_worker(
            plain_config(),
            Box::new(demuxer),
            Some(fake_decoder()),
            None,
        )
        .expect("build");
        let w = &mut b.worker;
        let mut au = vec![0, 0, 0, 1, 0x26, 0x01, 0xaf];
        au.extend([0, 0, 0, 1]);
        au.extend(crate::bitstream::dovi_rpu::tests::p5_rpu_nal());
        let with_rpu = Packet {
            data: au,
            ..video_packet(0.5)
        };
        w.decode_video(&with_rpu);
        let frame = w.queue.back().expect("a picture");
        let reshape = Arc::clone(frame.dovi().expect("its RPU"));
        assert_eq!(reshape.profile, 5);
        assert!(reshape.l1.is_some());
        // The next picture has no RPU of its own: the last one carries on.
        w.decode_video(&video_packet(0.54));
        let next = w.queue.back().unwrap().dovi().expect("the last RPU");
        assert!(Arc::ptr_eq(next, &reshape));

        // Not Dolby Vision: no tracker, no reshaping.
        let mut b = build_worker(
            plain_config(),
            Box::new(FakeDemuxer::new(1.0, Arc::default())),
            Some(fake_decoder()),
            None,
        )
        .expect("build");
        assert!(b.worker.dovi.is_none());
        b.worker.decode_video(&with_rpu);
        assert!(b.worker.queue.back().unwrap().dovi().is_none());
    }

    #[test]
    fn avd_bitstream_limit_is_a_dead_session() {
        assert!(hwdec_session_dead(AVD_LIMIT_MSG));
        assert!(!hwdec_session_dead("vaEndPicture failed (VAStatus 0x1)"));
    }

    #[test]
    fn avd_bitstream_limit_switches_at_once_and_for_good() {
        // The first over-sized picture is at 1 s, after hardware pictures.
        let mut b = hw_worker((1.0, 10.0), AVD_LIMIT_MSG, open_sw_fake);
        let w = &mut b.worker;
        pump_until(w, "hardware pictures", |w| w.state.decoded_frames > 0);
        w.seek_to(1.0);
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        let d = w.diag.snap;
        assert_eq!(d.decoder.hw_faults, 1, "one refused picture, no retries");
        assert_eq!(d.drops.decode_error, 1);
        assert_eq!(d.decoder.fallback_reason, FallbackReason::SessionDead);
        assert!(!w.fatal);
        // Seeks (also back into the over-sized part) stay in software.
        for target in [0.0, 1.2, 0.4, 1.6] {
            w.seek_to(target);
            pump_until(w, "software pictures", |w| !w.queue.is_empty());
            assert!(!w.using_hwdec);
            assert_eq!(w.state.hwdec, "sw-fake");
            assert!(w.queue.iter().all(|f| matches!(f, EngineFrame::Cpu(_))));
        }
        assert_eq!(w.diag.snap.decoder.hw_faults, 1);
        assert_eq!(w.diag.snap.drops.decode_error, 1);

        // Over-sized from the very first picture: the same, at once.
        let mut b = hw_worker((0.0, 10.0), AVD_LIMIT_MSG, open_sw_fake);
        let w = &mut b.worker;
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        assert_eq!(w.diag.snap.decoder.hw_faults, 1);
        assert_eq!(
            w.diag.snap.decoder.fallback_reason,
            FallbackReason::SessionDead
        );
        pump_until(w, "a software picture", |w| !w.queue.is_empty());
    }

    #[test]
    fn repeated_mid_stream_hardware_errors_switch_to_software() {
        let mut b = hw_worker(
            (1.0, 10.0),
            "vaEndPicture failed (VAStatus 0x1)",
            open_sw_fake,
        );
        let w = &mut b.worker;
        pump_until(w, "hardware pictures", |w| w.state.decoded_frames > 0);
        for _ in 1..MAX_MID_STREAM_HWDEC_FAILURES {
            w.decode_video(&video_packet(1.5));
        }
        assert!(w.using_hwdec);
        // A picture in between: the count starts over.
        w.decode_video(&video_packet(0.5));
        assert_eq!(w.mid_stream_hwdec_failures, 0);
        for _ in 1..MAX_MID_STREAM_HWDEC_FAILURES {
            w.decode_video(&video_packet(1.5));
        }
        assert!(
            w.using_hwdec,
            "never {MAX_MID_STREAM_HWDEC_FAILURES} in a row yet"
        );
        w.decode_video(&video_packet(1.5));
        assert!(!w.using_hwdec);
        assert!(!w.fatal);
        assert_eq!(w.state.hwdec, "sw-fake");
        assert_eq!(w.mid_stream_hwdec_failures, 0);
        assert_eq!(
            w.diag.snap.decoder.fallback_reason,
            FallbackReason::SessionDead
        );
        pump_until(w, "a software picture", |w| {
            w.queue.iter().any(|f| matches!(f, EngineFrame::Cpu(_)))
        });
    }

    #[test]
    fn repeated_mid_stream_errors_without_software_keep_the_hardware() {
        let mut b = hw_worker(
            (1.0, 10.0),
            "vaEndPicture failed (VAStatus 0x1)",
            no_software,
        );
        let w = &mut b.worker;
        pump_until(w, "hardware pictures", |w| w.state.decoded_frames > 0);
        for _ in 0..MAX_MID_STREAM_HWDEC_FAILURES {
            w.decode_video(&video_packet(1.5));
        }
        // Nothing to switch to: not fatal, the next keyframe may recover.
        assert!(w.using_hwdec);
        assert!(!w.fatal);
        assert!(w.video_dec.is_some());
        assert_eq!(w.mid_stream_hwdec_failures, 0);
    }

    // -- decoders that take packets and give nothing ---------------------------

    /// A "hardware" decoder that answers each packet with `answer`.
    struct ScriptedHw<F> {
        answer: F,
        floor: Option<f64>,
    }

    impl<F> VideoDecoder for ScriptedHw<F>
    where
        F: FnMut(&Packet, Option<f64>) -> Result<Vec<VideoFrame>> + Send,
    {
        fn name(&self) -> &str {
            "scripted"
        }
        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            (self.answer)(packet, self.floor)
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
        fn set_seek_floor(&mut self, floor_secs: Option<f64>) {
            self.floor = floor_secs;
        }
    }

    fn scripted_worker(
        secs: f64,
        sw_open: SoftwareOpener,
        answer: impl FnMut(&Packet, Option<f64>) -> Result<Vec<VideoFrame>> + Send + 'static,
    ) -> BuiltWorker {
        let demuxer = FakeDemuxer::new(secs, Arc::default());
        let decoder = Box::new(ScriptedHw {
            answer,
            floor: None,
        });
        let mut b = build_worker_with(plain_config(), Box::new(demuxer), Some(decoder), true, None)
            .expect("build");
        b.worker.sw_open = sw_open;
        // The packet count alone, whatever the platform the test runs on.
        b.worker.silent_hw = SilentHwWatch::new(true);
        b
    }

    /// VA-API with interlaced H.264: every keyframe fails, everything after
    /// it is skipped for want of a reference.
    fn keyframes_fail(p: &Packet, _: Option<f64>) -> Result<Vec<VideoFrame>> {
        if p.is_keyframe {
            Err(PlayerError::HwDec(
                "vaEndPicture failed (VAStatus 0x1)".into(),
            ))
        } else {
            Ok(Vec::new())
        }
    }

    #[test]
    fn hardware_that_never_gives_a_picture_is_replaced() {
        let mut b = scripted_worker(20.0, open_sw_fake, keyframes_fail);
        let w = &mut b.worker;
        if !HWDEC_SILENT_FOR.is_zero() {
            // Elsewhere the switch waits a few seconds (or for the end).
            return;
        }
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        let read = w.last_video_read_pts.unwrap_or(0.0);
        assert!(read < 4.0, "not the whole file first: {read:.2} s");
        assert_eq!(
            w.diag.snap.decoder.fallback_reason,
            FallbackReason::InitialFailures
        );
        assert_eq!(w.state.error, None);
        pump_until(w, "a software picture", |w| !w.queue.is_empty());
        assert!(
            w.queue[0].pts_secs() < 0.001,
            "nothing of the film is skipped"
        );
    }

    #[test]
    fn hardware_silent_to_the_end_of_a_short_clip_is_replaced_there() {
        // Whatever the time it took: the decoder was drained.
        let mut b = scripted_worker(3.0, open_sw_fake, |_, _| Ok(Vec::new()));
        let w = &mut b.worker;
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        assert!(!w.ended);
        pump_until(w, "a software picture", |w| !w.queue.is_empty());
        assert!(w.queue[0].pts_secs() < 0.001);
    }

    #[test]
    fn hardware_silent_after_a_seek_is_replaced_at_the_target() {
        // Intra refresh: no intra picture to start from but the first.
        let mut b = scripted_worker(20.0, open_sw_fake, |p, floor| {
            Ok(if floor.is_none() && p.pts_secs < 5.0 {
                vec![cpu_frame(p.pts_secs)]
            } else {
                Vec::new()
            })
        });
        let w = &mut b.worker;
        pump_until(w, "hardware pictures", |w| w.state.decoded_frames > 0);
        w.seek_to(15.5);
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        pump_until(w, "a software picture", |w| !w.queue.is_empty());
        assert!((w.queue[0].pts_secs() - 15.5).abs() < 0.05);
    }

    #[test]
    fn stuck_hardware_without_software_ends_playback_only_before_the_first_picture() {
        let mut b = scripted_worker(3.0, no_software, keyframes_fail);
        let w = &mut b.worker;
        pump_until(w, "the fatal stop", |w| w.fatal);
        assert!(w.state.error.is_some());

        let mut b = scripted_worker(20.0, no_software, |p, floor| {
            Ok(if floor.is_none() && p.pts_secs < 1.0 {
                vec![cpu_frame(p.pts_secs)]
            } else {
                Vec::new()
            })
        });
        let w = &mut b.worker;
        pump_until(w, "hardware pictures", |w| w.state.decoded_frames > 0);
        w.seek_to(10.0);
        for _ in 0..200 {
            pump(w);
        }
        assert!(!w.fatal && w.using_hwdec, "a later keyframe may recover it");
    }

    #[test]
    fn the_silence_watch_leaves_healthy_decoders_alone() {
        let now = Instant::now();
        let later = now + Duration::from_secs(60);
        let mut watch = SilentHwWatch::new(true);
        // Landed in the middle of a long GOP: skipped up to the keyframe.
        for _ in 0..1000 {
            assert!(!watch.on_silent_packet(false, true, later, HWDEC_SILENT_FOR));
        }
        // A seek's pre-roll of ten seconds before the target.
        assert!(!watch.on_silent_packet(true, false, now, HWDEC_SILENT_FOR));
        for _ in 0..240 {
            assert!(!watch.on_silent_packet(false, false, later, HWDEC_SILENT_FOR));
        }
        // The deepest reordering, twice over, then a picture.
        for _ in 0..32 {
            assert!(!watch.on_silent_packet(false, true, later, HWDEC_SILENT_FOR));
        }
        watch.restart();
        for _ in 0..32 {
            assert!(!watch.on_silent_packet(true, true, later, HWDEC_SILENT_FOR));
        }
        // Off (Android): never.
        let mut off = SilentHwWatch::new(false);
        for _ in 0..1000 {
            assert!(!off.on_silent_packet(true, true, later, HWDEC_SILENT_FOR));
        }
        assert!(!off.silent_long_enough());
        // Stuck: enough packets, and enough time where that counts.
        watch.restart();
        for _ in 1..HWDEC_SILENT_PACKETS {
            assert!(!watch.on_silent_packet(true, true, now, HWDEC_SILENT_FOR));
        }
        assert!(watch.on_silent_packet(false, true, now + HWDEC_SILENT_FOR, HWDEC_SILENT_FOR));
    }

    #[test]
    fn a_healthy_decoder_with_a_deep_delay_stays_after_seeks() {
        // 16 pictures of delay, and pre-roll that is never handed out.
        let mut held: VecDeque<f64> = VecDeque::new();
        let mut b = scripted_worker(20.0, software_never_asked, move |p, floor| {
            if held.back().is_some_and(|&last| last > p.pts_secs) || p.pts_secs == 0.0 {
                held.clear();
            }
            held.push_back(p.pts_secs);
            if held.len() <= 16 {
                return Ok(Vec::new());
            }
            let pts = held.pop_front().expect("held");
            Ok(if floor.is_some_and(|f| pts < f - 0.001) {
                Vec::new()
            } else {
                vec![cpu_frame(pts)]
            })
        });
        let w = &mut b.worker;
        for target in [0.0, 12.7, 3.3, 18.0] {
            w.seek_to(target);
            pump_until(w, "a picture at the target", |w| !w.queue.is_empty());
            assert!((w.queue[0].pts_secs() - target).abs() < 0.05);
            assert!(w.using_hwdec);
        }
    }

    #[test]
    fn field_pictures_between_frames_switch_to_software() {
        // Every other picture is a field pair the decoder cannot take: the
        // frames in between never let the errors add up.
        let mut n = 0;
        let alternating = move |p: &Packet, _: Option<f64>| {
            n += 1;
            if n % 2 == 0 {
                Err(PlayerError::UnsupportedCodec("field pictures".into()))
            } else {
                Ok(vec![cpu_frame(p.pts_secs)])
            }
        };
        let mut b = scripted_worker(4.0, open_sw_fake, alternating);
        let w = &mut b.worker;
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        assert_eq!(w.diag.snap.drops.decode_error, 1, "at the first of them");
        assert!(!w.fatal);

        // Nothing to switch to: the frames go on, and software is asked
        // for once only.
        static ASKED: AtomicUsize = AtomicUsize::new(0);
        fn none(_: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
            ASKED.fetch_add(1, Ordering::SeqCst);
            Err(PlayerError::UnsupportedCodec("none".into()))
        }
        let mut b = scripted_worker(4.0, none, alternating);
        let w = &mut b.worker;
        for i in 0..40 {
            w.decode_video(&video_packet(f64::from(i) / FPS));
        }
        assert!(w.using_hwdec && !w.fatal);
        assert!(w.diag.snap.drops.decode_error > 10);
        assert_eq!(ASKED.load(Ordering::SeqCst), 1);
    }

    // -- a display window that goes away, buffers that are lent -----------------

    /// Direct output as the engine sees it: pictures up to `gone_at`, then
    /// every packet is turned away until the window is back.
    struct WindowedDecoder {
        gone_at: f64,
        back: Arc<AtomicBool>,
        calls: Arc<AtomicUsize>,
        held: bool,
    }

    impl VideoDecoder for WindowedDecoder {
        fn name(&self) -> &str {
            "windowed"
        }
        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.held = packet.pts_secs >= self.gone_at && !self.back.load(Ordering::SeqCst);
            if self.held {
                return Err(PlayerError::Io(std::io::ErrorKind::WouldBlock.into()));
            }
            Ok(vec![cpu_frame(packet.pts_secs)])
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
        fn held_retry(&self) -> Option<Duration> {
            self.held.then_some(Duration::from_millis(100))
        }
    }

    #[test]
    fn a_window_that_goes_away_holds_playback_and_reads_no_further() {
        for secs in [60.0, 1.5] {
            // The short clip is read to its end before the window goes.
            let back = Arc::new(AtomicBool::new(false));
            let calls = Arc::new(AtomicUsize::new(0));
            let decoder = Box::new(WindowedDecoder {
                gone_at: 0.4,
                back: Arc::clone(&back),
                calls: Arc::clone(&calls),
                held: false,
            });
            let demuxer = FakeDemuxer::new(secs, Arc::default());
            let mut b =
                build_worker_with(plain_config(), Box::new(demuxer), Some(decoder), true, None)
                    .expect("build");
            let w = &mut b.worker;
            let run_for = |w: &mut Worker, t: Duration| {
                let end = Instant::now() + t;
                while Instant::now() < end {
                    pump(w);
                    while w.frame_drain.try_recv().is_ok() {}
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            run_for(w, Duration::from_millis(1200));
            assert!(w.video_held && w.buffering);
            let at = w.position();
            assert!(at < 1.0, "the clock waits: {at:.2} s");
            let read = w.last_video_read_pts.expect("read");
            assert!(
                read <= 0.4 + (MAX_PENDING_VIDEO_PACKETS + 1) as f64 / FPS,
                "read ahead to {read:.2} s"
            );
            calls.store(0, Ordering::SeqCst);
            let rebuffers = w.diag.snap.rebuffer.count;
            run_for(w, Duration::from_millis(500));
            assert!(calls.load(Ordering::SeqCst) <= 6, "asked now and then");
            assert_eq!(w.diag.snap.rebuffer.count, rebuffers, "no flapping");
            assert_eq!(w.position(), at);
            assert!(!w.ended && w.using_hwdec);
            // Back: playback goes on where it was.
            back.store(true, Ordering::SeqCst);
            run_for(w, Duration::from_millis(400));
            assert!(!w.video_held && !w.buffering);
            assert!(w.position() > at);
        }
    }

    /// A codec the system takes back, or that is let go: what became of it.
    #[derive(Default)]
    struct Fate {
        decoded: Mutex<Vec<f64>>,
        rests: AtomicUsize,
        /// The next packet finds the codec gone, and a new one opened.
        taken_back: AtomicBool,
    }

    struct FatedDecoder {
        fate: Arc<Fate>,
        restarted: bool,
        /// Nothing comes before a keyframe (the fake film has one a second).
        lost: bool,
    }

    impl VideoDecoder for FatedDecoder {
        fn name(&self) -> &str {
            "fated"
        }
        fn decode(&mut self, packet: &Packet) -> Result<Vec<VideoFrame>> {
            if self.fate.taken_back.swap(false, Ordering::SeqCst) {
                (self.restarted, self.lost) = (true, true);
                return Ok(Vec::new());
            }
            self.lost &= !packet.is_keyframe;
            if self.lost {
                return Ok(Vec::new());
            }
            self.fate.decoded.lock().unwrap().push(packet.pts_secs);
            Ok(vec![cpu_frame(packet.pts_secs)])
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
        fn restarted(&mut self) -> bool {
            std::mem::take(&mut self.restarted)
        }
        fn rest(&mut self) {
            self.fate.rests.fetch_add(1, Ordering::SeqCst);
            self.lost = true;
        }
    }

    fn fated(at_rest: bool) -> (BuiltWorker, Arc<Fate>) {
        let fate = Arc::new(Fate::default());
        let decoder = Box::new(FatedDecoder {
            fate: Arc::clone(&fate),
            restarted: false,
            lost: false,
        });
        let config = EngineConfig {
            at_rest,
            ..plain_config()
        };
        let demuxer = FakeDemuxer::new(20.0, Arc::default());
        let b = build_worker_with(config, Box::new(demuxer), Some(decoder), true, None);
        (b.expect("build"), fate)
    }

    /// The pictures that reach the host in the next `ms`.
    fn seen_in(w: &mut Worker, ms: u64) -> Vec<f64> {
        let mut seen = Vec::new();
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            pump(w);
            seen.extend(w.frame_drain.try_iter().map(|f| f.pts_secs()));
            std::thread::sleep(Duration::from_millis(1));
        }
        seen
    }

    #[test]
    fn a_film_nobody_sees_lets_its_decoder_go() {
        let (mut b, fate) = fated(false);
        let w = &mut b.worker;
        assert!(seen_in(w, 500).len() > 3);
        w.handle_command(EngineCommand::Rest(true));
        let at = w.position();
        assert_eq!(fate.rests.load(Ordering::SeqCst), 1);
        assert!(w.paused && w.queue.is_empty());
        // Nothing is decoded behind another app, whatever is asked for.
        fate.decoded.lock().unwrap().clear();
        w.handle_command(EngineCommand::Play);
        w.handle_command(EngineCommand::TogglePause);
        assert!(w.paused);
        assert!(seen_in(w, 200).is_empty());
        assert!(fate.decoded.lock().unwrap().is_empty());
        w.handle_command(EngineCommand::Rest(true));
        assert_eq!(fate.rests.load(Ordering::SeqCst), 1, "once");
        // Back: its picture, where it was, and it waits to be played.
        w.handle_command(EngineCommand::Rest(false));
        let seen = seen_in(w, 200);
        assert_eq!(seen.len(), 1, "{seen:?}");
        assert!((seen[0] - at).abs() < 0.1, "{} for {at}", seen[0]);
        assert!(w.paused);
        w.handle_command(EngineCommand::Play);
        assert!(seen_in(w, 300).len() > 3);
        assert!(w.position() > at);
    }

    #[test]
    fn a_film_that_begins_at_rest_touches_no_decoder_before_its_turn() {
        let (mut b, fate) = fated(true);
        let w = &mut b.worker;
        assert!(w.state.paused, "and says so");
        assert!(seen_in(w, 200).is_empty());
        assert!(fate.decoded.lock().unwrap().is_empty());
        assert!(w.position() < 0.01);
        // Its turn: the first picture, then the film.
        w.handle_command(EngineCommand::Rest(false));
        assert_eq!(seen_in(w, 200), [0.0]);
        assert_eq!(fate.rests.load(Ordering::SeqCst), 0);
        w.handle_command(EngineCommand::Play);
        assert!(seen_in(w, 300).len() > 3);
    }

    #[test]
    fn a_decoder_opened_again_goes_on_where_the_film_is() {
        let (mut b, fate) = fated(false);
        let w = &mut b.worker;
        seen_in(w, 400);
        let at = w.position();
        fate.taken_back.store(true, Ordering::SeqCst);
        let seen = seen_in(w, 400);
        // Not from the next keyframe, up to a second away.
        assert!(seen[0] < at + 0.3, "{seen:?} after {at}");
        assert!(seen.windows(2).all(|p| p[1] - p[0] < 0.1), "{seen:?}");
        assert_eq!(w.diag.snap.drops.decode_error, 0);
    }

    /// Lends out at most three pictures and has six input slots: a codec
    /// rendering into a window. A slot frees up when a picture leaves.
    struct LendingDecoder {
        inputs: VecDeque<f64>,
        lent: Arc<Mutex<usize>>,
        calls: Arc<AtomicUsize>,
        limit: Option<usize>,
    }

    impl VideoDecoder for LendingDecoder {
        fn name(&self) -> &str {
            "lending"
        }
        fn decode(&mut self, _: &Packet) -> Result<Vec<VideoFrame>> {
            unreachable!("zero-copy only")
        }
        fn decode_dmabuf(&mut self, packet: &Packet) -> Result<Option<Vec<ZeroCopyFrame>>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let mut out = Vec::new();
            if self.inputs.len() >= 6 {
                if *self.lent.lock().unwrap() >= 3 {
                    return Err(PlayerError::Io(std::io::ErrorKind::WouldBlock.into()));
                }
                *self.lent.lock().unwrap() += 1;
                out.push(zero_copy_frame(self.inputs.pop_front().expect("full")));
            }
            self.inputs.push_back(packet.pts_secs);
            Ok(Some(out))
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
        fn picture_queue_limit(&self) -> Option<usize> {
            self.limit
        }
    }

    #[test]
    fn lent_out_pictures_are_not_asked_for_in_a_busy_loop() {
        let calls_per_picture = |limit: Option<usize>| {
            let calls = Arc::new(AtomicUsize::new(0));
            let lent = Arc::new(Mutex::new(0));
            let decoder = Box::new(LendingDecoder {
                inputs: VecDeque::new(),
                lent: Arc::clone(&lent),
                calls: Arc::clone(&calls),
                limit,
            });
            let config = EngineConfig {
                prefer_dmabuf: true,
                ..plain_config()
            };
            let demuxer = FakeDemuxer::new(20.0, Arc::default());
            let mut b = build_worker_with(config, Box::new(demuxer), Some(decoder), true, None)
                .expect("build");
            let w = &mut b.worker;
            let mut shown = 0;
            let end = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < end {
                pump(w);
                while w.frame_drain.try_recv().is_ok() {
                    // The display takes it: its buffer goes back.
                    *lent.lock().unwrap() -= 1;
                    shown += 1;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            assert!(shown > 20, "it played: {shown}");
            calls.load(Ordering::SeqCst) as f64 / f64::from(shown)
        };
        let capped = calls_per_picture(Some(2));
        assert!(capped < 3.0, "{capped:.1} calls per picture");
        // The queue alone (more than is ever lent) polls all the time.
        let uncapped = calls_per_picture(None);
        assert!(uncapped > capped * 2.0, "{uncapped:.1} calls per picture");
    }

    // -- slow hardware CPU pictures -------------------------------------------

    /// 41.7 ms: a 23.976 fps remux.
    const REMUX_BUDGET_MS: f32 = 41.7;

    /// A watch past its warm-up.
    fn warm_watch() -> SlowHwWatch {
        SlowHwWatch {
            warmup_left: 0,
            ..SlowHwWatch::new(true)
        }
    }

    /// `n` decodes of one picture each in `ms`, each followed by `drops`
    /// late drops; whether any asked for the switch.
    fn feed(watch: &mut SlowHwWatch, n: u32, ms: f32, drops: u32) -> bool {
        let mut switch = false;
        for _ in 0..n {
            for _ in 0..drops {
                watch.on_late_drop(true);
            }
            switch |= watch.on_decode(ms, 1, REMUX_BUDGET_MS, true);
        }
        switch
    }

    #[test]
    fn slow_hw_watch_switches_on_sustained_slow_pictures_with_late_drops() {
        // The measured remux: ~130 ms per P010 picture, nearly all dropped.
        let mut w = SlowHwWatch::new(true);
        // The readback trial's eight pictures (and drops then) are left out.
        assert!(!feed(&mut w, SLOW_HW_WARMUP_PICTURES, 500.0, 3));
        assert_eq!((w.decodes, w.slow, w.late_drops), (0, 0, 0));
        assert!(!feed(&mut w, SLOW_HW_DECODES_TO_SWITCH - 1, 130.0, 1));
        assert!(feed(&mut w, 1, 130.0, 1), "{w:?}");
        // Decodes without a picture are no samples.
        let mut w = warm_watch();
        for _ in 0..20 {
            w.on_late_drop(true);
            assert!(!w.on_decode(0.0, 0, REMUX_BUDGET_MS, true));
        }
        assert_eq!(w.decodes, 0);
        // Two pictures from one decode share its time.
        for _ in 0..30 {
            w.on_late_drop(true);
            assert!(
                !w.on_decode(130.0, 2, REMUX_BUDGET_MS, true),
                "65 ms a picture"
            );
        }
        // Decodes without a picture (catch-up skips, references) between
        // the slow ones change nothing.
        let mut w = warm_watch();
        for _ in 0..SLOW_HW_DECODES_TO_SWITCH - 1 {
            assert!(!w.on_decode(0.1, 0, REMUX_BUDGET_MS, true));
            w.on_late_drop(true);
            assert!(!w.on_decode(130.0, 1, REMUX_BUDGET_MS, true));
        }
        w.on_late_drop(true);
        assert!(w.on_decode(130.0, 1, REMUX_BUDGET_MS, true));
    }

    #[test]
    fn slow_hw_watch_keeps_hardware_that_keeps_up_or_recovers() {
        // Slow pictures but nothing dropped late (a deep queue absorbs
        // them): the hardware keeps up.
        let mut w = warm_watch();
        assert!(!feed(&mut w, 100, 130.0, 0));
        // Late drops with fast decodes: the data, not the decoder, was late
        // (a network wait).
        let mut w = warm_watch();
        assert!(!feed(&mut w, 100, 20.0, 3));
        // Isolated spikes among pictures in time never switch.
        let mut w = warm_watch();
        for _ in 0..50 {
            assert!(!feed(&mut w, 1, 200.0, 4));
            assert!(!feed(&mut w, SLOW_HW_RECOVERED_AFTER - 1, 30.0, 0));
        }
        // One slow picture in three, in a single long run: under half.
        let mut w = warm_watch();
        for _ in 0..50 {
            assert!(!feed(&mut w, 1, 130.0, 2));
            assert!(!feed(&mut w, 2, 20.0, 0));
        }
        // A slow stretch that recovers starts over.
        let mut w = warm_watch();
        assert!(!feed(&mut w, SLOW_HW_DECODES_TO_SWITCH - 1, 130.0, 2));
        assert!(!feed(&mut w, SLOW_HW_RECOVERED_AFTER, 20.0, 0));
        assert_eq!((w.decodes, w.slow, w.late_drops), (0, 0, 0));
        assert!(!feed(&mut w, SLOW_HW_DECODES_TO_SWITCH - 1, 130.0, 2));
        assert!(feed(&mut w, 1, 130.0, 2));
        // Twice the frame time exactly is not slow yet.
        let mut w = warm_watch();
        assert!(!feed(
            &mut w,
            100,
            REMUX_BUDGET_MS * SLOW_HW_DECODE_FACTOR,
            2
        ));
    }

    #[test]
    fn slow_hw_watch_ignores_abnormal_playback_and_stays_off() {
        // Outside normal playback (pause, seek, re-buffer, speed): no
        // samples, and the run starts over.
        let mut w = warm_watch();
        assert!(!feed(&mut w, SLOW_HW_DECODES_TO_SWITCH - 1, 130.0, 2));
        assert!(!w.on_decode(130.0, 1, REMUX_BUDGET_MS, false));
        assert_eq!((w.decodes, w.slow, w.late_drops), (0, 0, 0));
        for _ in 0..50 {
            w.on_late_drop(false);
            assert!(!w.on_decode(130.0, 1, REMUX_BUDGET_MS, false));
        }
        // No frame time known yet: no samples.
        let mut w = warm_watch();
        for _ in 0..50 {
            w.on_late_drop(true);
            assert!(!w.on_decode(130.0, 1, 0.0, true));
            assert!(!w.on_decode(f32::NAN, 1, REMUX_BUDGET_MS, true));
        }
        // Off (Android, or after the switch): never.
        let mut w = SlowHwWatch {
            enabled: false,
            ..warm_watch()
        };
        assert!(!feed(&mut w, 100, 500.0, 5));
        let mut w = warm_watch();
        assert!(feed(&mut w, SLOW_HW_DECODES_TO_SWITCH, 130.0, 1));
        w.disable();
        assert!(!feed(&mut w, 100, 500.0, 5));
    }

    /// A hand-driven worker whose "hardware" decoder hands out CPU pictures
    /// (no zero-copy), past its first picture and warm-up, with the clock
    /// stopped at 5 s so queued pictures from 1 s on are late.
    fn hw_cpu_worker(sw_open: SoftwareOpener) -> BuiltWorker {
        let demuxer = FakeDemuxer::new(10.0, Arc::default());
        let decoder = Box::new(FakeDecoder {
            dmabuf: false,
            fail: None,
            fail_msg: "",
            decodes: Arc::default(),
            floors: Arc::default(),
        });
        let config = EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: false,
            ..EngineConfig::default()
        };
        let mut b =
            build_worker_with(config, Box::new(demuxer), Some(decoder), true, None).expect("build");
        b.worker.sw_open = sw_open;
        assert_eq!(b.worker.slow_hw.enabled, !cfg!(target_os = "android"));
        pump_until(&mut b.worker, "playing", |w| {
            !w.buffering && w.last_delivered_pts.is_some()
        });
        while b.frame_rx.try_recv().is_ok() {}
        let w = &mut b.worker;
        w.slow_hw = warm_watch();
        w.queue.clear();
        w.pending_video.clear();
        w.clock.set_time(5.0);
        w.clock.set_paused(true);
        b
    }

    /// One slow hardware decode (130 ms for a 40 ms picture) and one late
    /// picture dropped by the presenter.
    fn slow_hw_step(w: &mut Worker) {
        let late = w.diag.snap.drops.late_sync;
        w.queue.push_back(EngineFrame::Cpu(cpu_frame(1.0)));
        w.present_due();
        assert_eq!(w.diag.snap.drops.late_sync, late + 1);
        let watching = w.slow_hw_watching();
        w.note_hw_cpu_decode(130.0, 1, watching);
    }

    #[test]
    fn slow_hardware_cpu_pictures_switch_to_software_once() {
        let mut b = hw_cpu_worker(open_sw_fake);
        let w = &mut b.worker;
        assert!(w.slow_hw_watching());
        for _ in 1..SLOW_HW_DECODES_TO_SWITCH {
            slow_hw_step(w);
            assert!(w.using_hwdec);
        }
        slow_hw_step(w);
        assert!(!w.using_hwdec);
        assert!(!w.fatal);
        assert_eq!(w.state.hwdec, "sw-fake");
        assert!(!w.slow_hw.enabled);
        let d = w.diag.snap.decoder;
        assert_eq!(d.fallback_reason, FallbackReason::HwReadbackTooSlow);
        assert_eq!(d.fallback_reason.as_str(), "hw_readback_too_slow");
        assert!(
            (d.fallback_at_secs - 5.0).abs() < 0.01,
            "{}",
            d.fallback_at_secs
        );
        assert_eq!(d.hw_faults, 0);
        assert_eq!(w.state.error, None);
        // Resumed at the current position, in software.
        assert_eq!(w.seek_floor, Some(d.fallback_at_secs));
        pump_until(w, "a software picture", |w| !w.queue.is_empty());
        assert!(w.queue.iter().all(|f| matches!(f, EngineFrame::Cpu(_))));
        assert!(!w.switch_to_software(FallbackReason::HwReadbackTooSlow));
    }

    static NO_SOFTWARE_OPENS: AtomicUsize = AtomicUsize::new(0);

    fn counted_no_software(_: &VideoTrackInfo) -> Result<Box<dyn VideoDecoder>> {
        NO_SOFTWARE_OPENS.fetch_add(1, Ordering::SeqCst);
        Err(PlayerError::UnsupportedCodec("no software decoder".into()))
    }

    #[test]
    fn slow_hardware_without_software_keeps_the_hardware_without_retries() {
        let mut b = hw_cpu_worker(counted_no_software);
        let w = &mut b.worker;
        let opens = NO_SOFTWARE_OPENS.load(Ordering::SeqCst);
        for _ in 0..SLOW_HW_DECODES_TO_SWITCH {
            slow_hw_step(w);
        }
        assert_eq!(NO_SOFTWARE_OPENS.load(Ordering::SeqCst), opens + 1);
        assert!(w.using_hwdec);
        assert!(!w.fatal);
        assert!(w.video_dec.is_some());
        assert!(w.state.loaded);
        assert_eq!(w.state.error, None);
        assert_eq!(w.diag.snap.decoder.fallback_reason, FallbackReason::None);
        assert!(!w.slow_hw.enabled);
        // Gave up for good: no further attempts.
        for _ in 0..3 * SLOW_HW_DECODES_TO_SWITCH {
            slow_hw_step(w);
        }
        assert_eq!(NO_SOFTWARE_OPENS.load(Ordering::SeqCst), opens + 1);
        assert!(w.using_hwdec);
    }

    #[test]
    fn slow_hardware_watch_skips_seeks_pauses_speed_and_rebuffers() {
        let mut b = hw_cpu_worker(open_sw_fake);
        let w = &mut b.worker;
        let run = |w: &mut Worker| {
            for _ in 1..SLOW_HW_DECODES_TO_SWITCH {
                slow_hw_step(w);
            }
            assert!(w.slow_hw.slow > 0);
        };
        // Paused by the host.
        run(w);
        w.paused = true;
        assert!(!w.slow_hw_watching());
        w.note_hw_cpu_decode(130.0, 1, false);
        assert_eq!(w.slow_hw.slow, 0, "the run starts over");
        w.paused = false;
        // Faster than 1x.
        run(w);
        w.clock.set_speed(2.0);
        assert!(!w.slow_hw_watching());
        w.clock.set_speed(1.0);
        assert!(w.slow_hw_watching());
        // A re-buffer (waiting on data) ends the run.
        w.start_rebuffering(RebufferCause::Network);
        assert_eq!(w.slow_hw.slow, 0);
        assert!(!w.slow_hw_watching());
        w.buffering = false;
        w.rebuffering = false;
        w.reconnect = None;
        // A seek ends the run; its preroll and first picture are skipped.
        run(w);
        w.seek_to(5.0);
        assert_eq!(w.slow_hw.slow, 0);
        assert!(!w.slow_hw_watching());
        w.buffering = false;
        assert!(w.seek_floor.is_some());
        assert!(!w.slow_hw_watching(), "preroll");
        w.seek_floor = None;
        assert!(!w.slow_hw_watching(), "nothing shown since the seek");
        w.last_delivered_pts = Some(5.0);
        assert!(w.slow_hw_watching());
        assert!(w.using_hwdec, "never switched: {:?}", w.slow_hw);
    }

    #[test]
    fn slow_hardware_watch_is_off_for_software_and_zero_copy() {
        // A software decoder is never watched.
        let (b, _, _, _) = manual_worker(2.0);
        assert!(!b.worker.slow_hw.enabled);
        assert!(!b.worker.slow_hw_watching());
        // Zero-copy pictures are no CPU readback.
        let mut b = hw_worker((5.0, 6.0), "unused", open_sw_fake);
        let w = &mut b.worker;
        pump_until(w, "hardware pictures", |w| !w.queue.is_empty());
        assert!(matches!(w.queue[0], EngineFrame::ZeroCopy(_)));
        w.slow_hw = warm_watch();
        for i in 0..20 {
            w.decode_video(&video_packet(0.5 + f64::from(i) * 0.04));
        }
        assert_eq!(w.slow_hw, warm_watch());
    }

    /// A "hardware" decoder that turns the stream down from its first packet.
    struct UnsupportedHw;

    impl VideoDecoder for UnsupportedHw {
        fn name(&self) -> &str {
            "fake"
        }
        fn decode(&mut self, _: &Packet) -> Result<Vec<VideoFrame>> {
            Err(PlayerError::UnsupportedCodec(
                "HEVC profile not supported by this GPU".into(),
            ))
        }
        fn flush(&mut self) -> Result<Vec<VideoFrame>> {
            Ok(Vec::new())
        }
        fn reset(&mut self) -> Result<()> {
            Ok(())
        }
    }

    fn unsupported_hw_worker(sw_open: SoftwareOpener) -> BuiltWorker {
        let config = EngineConfig {
            source: "fake.mkv".into(),
            enable_audio_output: false,
            ..EngineConfig::default()
        };
        let demuxer = FakeDemuxer::new(2.0, Arc::default());
        let mut b = build_worker_with(
            config,
            Box::new(demuxer),
            Some(Box::new(UnsupportedHw)),
            true,
            None,
        )
        .expect("build");
        b.worker.sw_open = sw_open;
        b
    }

    #[test]
    fn hardware_unsupported_before_the_first_picture_switches_to_software() {
        let mut b = unsupported_hw_worker(open_sw_fake);
        let w = &mut b.worker;
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        assert!(!w.fatal);
        assert_eq!(w.state.hwdec, "sw-fake");
        let d = w.diag.snap.decoder;
        assert_eq!(d.fallback_reason, FallbackReason::InitialFailures);
        assert_eq!(d.hw_faults, 1, "switched at the first refusal");
        assert_eq!(d.initial_hw_failures, 1);
        pump_until(w, "a software picture", |w| !w.queue.is_empty());

        // Without a software decoder the engine stops instead of looping.
        let mut b = unsupported_hw_worker(no_software);
        let w = &mut b.worker;
        pump_until(w, "the fatal stop", |w| w.fatal);
        assert!(w.video_dec.is_none());
        assert_eq!(
            w.diag.snap.decoder.fallback_reason,
            FallbackReason::NoSoftwareDecoder
        );
        assert_eq!(w.diag.snap.decoder.hw_faults, 1);
    }

    // -- diagnostics ------------------------------------------------------------

    /// Pumps until start-up buffering is over and drains delivered frames.
    fn playing_worker(secs: f64) -> BuiltWorker {
        let (mut b, _, _, _) = manual_worker(secs);
        while b.worker.buffering {
            pump(&mut b.worker);
        }
        while b.frame_rx.try_recv().is_ok() {}
        b
    }

    #[test]
    fn diagnostics_attribute_late_drops_and_host_overflow() {
        let mut b = playing_worker(10.0);
        let w = &mut b.worker;
        let before = w.diag.snap.drops;
        let late_before = w.diag.snap.spark_late.seq();
        let dropped_before = w.state.dropped_frames;
        // Two pictures far behind the clock, one on time.
        w.queue.clear();
        w.pending_video.clear();
        w.clock.set_time(5.0);
        w.clock.set_paused(true);
        for pts in [1.0, 1.04, 5.0] {
            w.queue.push_back(EngineFrame::Cpu(cpu_frame(pts)));
        }
        w.present_due();
        let d = w.diag.snap.drops;
        assert_eq!(d.late_sync - before.late_sync, 2, "{d:?}");
        assert_eq!(d.host_overflow, before.host_overflow);
        assert_eq!(w.diag.snap.spark_late.seq() - late_before, 1);
        // The on-time picture was handed over; the host takes nothing, so
        // the channel fills and the oldest pictures are discarded.
        for i in 0..(FRAME_CHANNEL_DEPTH + 2) {
            w.deliver(EngineFrame::Cpu(cpu_frame(5.0 + i as f64 * 0.04)));
        }
        let d = w.diag.snap.drops;
        assert_eq!(d.host_overflow - before.host_overflow, 3, "{d:?}");
        assert_eq!(d.late_sync - before.late_sync, 2);
        assert_eq!(
            w.state.dropped_frames - dropped_before,
            (d.late_sync - before.late_sync) + (d.host_overflow - before.host_overflow)
        );
        assert_eq!(d.decode_error, 0);
        // Intervals between those deliveries were measured; start-up too.
        assert!(w.diag.snap.spark_deliver.len() >= FRAME_CHANNEL_DEPTH);
        assert!(w.diag.snap.rebuffer.startup_ms.is_some());
        // Published for the handle.
        w.publish(Instant::now());
        let shared = *lock_state(&b.diagnostics);
        assert_eq!(shared.drops, d);
        assert!(shared.seq > 0);
        assert!(shared.decode_ms.n > 0, "{:?}", shared.decode_ms);
        assert!(
            (shared.content_frame_ms - 40.0).abs() < 0.01,
            "{}",
            shared.content_frame_ms
        );
        assert_eq!(shared.queues.pending_max, MAX_PENDING_VIDEO_PACKETS as u16);
        assert_eq!(shared.queues.frame_channel, FRAME_CHANNEL_DEPTH as u8);
        assert!(!shared.decoder.hw_active);
    }

    #[test]
    fn diagnostics_count_rebuffers_with_their_cause() {
        let mut b = playing_worker(10.0);
        let w = &mut b.worker;
        assert_eq!(w.diag.snap.rebuffer.count, 0, "start-up is no re-buffer");
        w.queue.clear();
        w.pending_video.clear();
        w.last_delivered_pts = Some(0.5);
        w.clock.set_time(1.0);
        assert_eq!(w.starving_cause(), Some(RebufferCause::VideoStarved));
        w.update_buffering();
        assert!(w.rebuffering);
        let r = w.diag.snap.rebuffer;
        assert_eq!((r.count, r.last_cause), (1, RebufferCause::VideoStarved));
        thread::sleep(Duration::from_millis(30));
        let live = w.diag_snapshot(Instant::now()).rebuffer;
        assert!(live.current_ms >= 30, "{live:?}");
        // Refill: the re-buffer ends and its time is added up.
        while w.queue.len() < REBUFFER_VIDEO_WATERMARK_FRAMES {
            w.read_packet();
        }
        w.update_buffering();
        assert!(!w.buffering);
        let r = w.diag_snapshot(Instant::now()).rebuffer;
        assert_eq!(r.count, 1);
        assert!(r.total_ms >= 30, "{r:?}");
        assert_eq!(r.current_ms, 0);
        // A seek is timed to its first picture and is no re-buffer.
        w.seek_to(3.0);
        assert!(w.diag.seek_at.is_some());
        for _ in 0..200 {
            if w.diag.snap.rebuffer.last_seek_ms.is_some() {
                break;
            }
            pump(w);
        }
        let r = w.diag.snap.rebuffer;
        assert!(r.last_seek_ms.is_some(), "{r:?}");
        assert_eq!(r.count, 1);
        assert!(
            w.diag.snap.drops.preroll_discarded > 0,
            "pictures before 3 s"
        );
    }

    #[test]
    fn diagnostics_record_the_software_fallback() {
        let mut b = hw_worker(
            (0.0, 10.0),
            "vaSyncSurface failed: internal decoding error (VAStatus 0x17)",
            open_sw_fake,
        );
        let w = &mut b.worker;
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        let d = w.diag_snapshot(Instant::now());
        assert_eq!(d.decoder.fallback_reason, FallbackReason::SessionDead);
        assert!(!d.decoder.hw_active);
        assert!(d.decoder.hw_faults >= 1);
        assert!(d.drops.decode_error >= 1);
        assert_eq!(d.decoder.initial_hw_failures, 1);

        let mut b = hw_worker((0.0, 10.0), "corrupt slice", open_sw_fake);
        let w = &mut b.worker;
        pump_until(w, "the software switch", |w| !w.using_hwdec);
        let d = w.diag.snap.decoder;
        assert_eq!(d.fallback_reason, FallbackReason::InitialFailures);
        assert_eq!(d.initial_hw_failures, MAX_INITIAL_HWDEC_FAILURES);
        assert_eq!(d.fallback_after_frames, 0);

        let mut b = hw_worker((0.0, 10.0), "VAStatus 0x17", no_software);
        let w = &mut b.worker;
        pump_until(w, "the fatal stop", |w| w.fatal);
        assert_eq!(
            w.diag.snap.decoder.fallback_reason,
            FallbackReason::NoSoftwareDecoder
        );
    }

    #[test]
    fn diagnostics_reach_the_handle() {
        let ((handle, frames, _), _) = Fake::new(3.0).start();
        let deadline = Instant::now() + TIMEOUT;
        loop {
            while frames.try_recv().is_ok() {}
            let d = handle.diagnostics();
            if d.rebuffer.startup_ms.is_some() && d.decode_ms.n > 3 && d.deliver_interval_ms.n > 3 {
                assert!(d.seq > 0);
                assert!(d.uptime_ms > 0);
                assert!(d.content_frame_ms > 0.0);
                assert_eq!(d.source.bit_depth, 8);
                break;
            }
            assert!(Instant::now() < deadline, "no diagnostics: {d:?}");
            thread::sleep(Duration::from_millis(20));
        }
        handle.join();
    }

    #[test]
    fn diagnostics_and_traces_never_carry_source_strings() {
        const SECRET: &str = "https://user:secret_tok@secret.example.com/v?token=abc";
        let selects = Arc::new(AtomicUsize::new(0));
        let demuxer = FakeDemuxer::new(4.0, selects);
        let decoder = Box::new(FakeDecoder {
            dmabuf: false,
            fail: Some((1.0, 1.1)),
            fail_msg: "corrupt slice at https://user:secret_tok@secret.example.com/v?token=abc",
            decodes: Arc::default(),
            floors: Arc::default(),
        });
        let config = EngineConfig {
            source: SECRET.into(),
            headers: vec![("Authorization".into(), "Bearer secret_tok".into())],
            enable_audio_output: false,
            ..EngineConfig::default()
        };
        let mut b = build_worker(config, Box::new(demuxer), Some(decoder), None).expect("build");
        let dir = std::env::temp_dir().join(format!("veylo-engine-trace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("trace.jsonl");
        let _ = std::fs::remove_file(&path);
        let w = &mut b.worker;
        w.trace = Some(TraceSink::open(&path, SECRET).expect("trace"));
        w.state.hwdec = SECRET.into();
        let deadline = Instant::now() + TIMEOUT;
        while w.diag.snap.drops.decode_error == 0 || w.diag.snap.spark_deliver.len() < 3 {
            pump(w);
            while b.frame_rx.try_recv().is_ok() {}
            assert!(Instant::now() < deadline, "playback did not get going");
            if w.queue.len() >= MAX_QUEUED_VIDEO_FRAMES {
                thread::sleep(Duration::from_millis(2));
            }
        }
        w.seek_to(0.5);
        w.publish(Instant::now());
        let snap = w.diag_snapshot(Instant::now());
        let line = format_diag_line(&snap, w.position(), 25.0, &w.state.hwdec, 0);
        drop(b);
        let trace = std::fs::read_to_string(&path).expect("trace file");
        let _ = std::fs::remove_file(&path);
        assert!(trace.contains("\"k\":\"decode\""), "{trace}");
        assert!(trace.contains("\"k\":\"deliver\""), "{trace}");
        assert!(trace.contains("\"k\":\"seek\""), "{trace}");
        for text in [line.as_str(), trace.as_str(), &format!("{snap:?}")] {
            for needle in ["secret", "tok", "example.com", "://", "Bearer"] {
                assert!(!text.contains(needle), "{needle:?} leaked: {text}");
            }
        }
    }

    #[test]
    fn audio_url_opens_a_dual_source_demuxer() {
        let Some(video) = test_util::ffmpeg_sample(
            "engine_dual_video.mkv",
            &[
                "-f",
                "lavfi",
                "-i",
                "testsrc=size=160x120:rate=25:duration=2",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
                "-an",
            ],
        ) else {
            return;
        };
        let Some(audio) = test_util::ffmpeg_sample(
            "engine_dual_audio.m4a",
            &[
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=440:sample_rate=48000:duration=2",
                "-vn",
                "-c:a",
                "aac",
                "-ac",
                "2",
            ],
        ) else {
            test_util::remove(&video);
            return;
        };
        let config = EngineConfig {
            audio_url: Some(audio.to_string_lossy().into_owned()),
            ..EngineConfig::new(video.to_string_lossy())
        };
        let (mut demuxer, stats) = open_source(&config).expect("open");
        assert!(stats.is_none());
        let info = demuxer.info().clone();
        assert!(info.video.is_some());
        let playing = info.audio.as_ref().expect("separate audio is selected");
        assert!(playing.track_id >= crate::demux::dual::AUDIO_TRACK_OFFSET);
        let mut kinds = (false, false);
        while let Some(p) = demuxer.next_packet().unwrap() {
            match p.kind {
                TrackKind::Video => kinds.0 = true,
                TrackKind::Audio => kinds.1 = true,
                TrackKind::Subtitle => {}
            }
        }
        assert_eq!(kinds, (true, true));
        // Without it, the video file plays alone.
        let (alone, _) = open_source(&EngineConfig::new(video.to_string_lossy())).unwrap();
        assert!(alone.info().audio_tracks.is_empty());
        test_util::remove(&video);
        test_util::remove(&audio);
    }

    #[test]
    fn state_outlet_stops_copying_for_a_host_that_never_reads() {
        let (tx, rx) = channel::bounded(STATE_CHANNEL_DEPTH);
        let mut out = StateOutlet::new(tx, rx.clone());
        let t0 = Instant::now();
        let mut made = 0;
        let mut st = |n: u64| {
            made += 1;
            EngineState {
                decoded_frames: n,
                ..EngineState::default()
            }
        };
        // The channel fills; the newest wins.
        for n in 0..4 {
            out.publish(t0, false, || st(n));
        }
        assert!(!out.idle);
        // Nobody reads for longer than the idle window: no more copies.
        let later = t0 + STATE_HOST_IDLE_AFTER + Duration::from_millis(1);
        out.publish(later, false, || st(10));
        assert!(out.idle);
        out.publish(later, false, || st(11));
        assert!(out.behind);
        assert!(!out.wants_catch_up());
        // The host reads again: it catches up with the newest.
        assert_eq!(rx.try_recv().unwrap().decoded_frames, 2);
        assert!(out.wants_catch_up());
        out.publish(later, false, || st(12));
        assert!(!out.idle && !out.behind);
        let got: Vec<u64> = rx.try_iter().map(|s| s.decoded_frames).collect();
        assert_eq!(got, vec![3, 12]);
        // The final state is forced through an idle outlet.
        for n in 20..23 {
            out.publish(later, false, || st(n));
        }
        let much_later = later + STATE_HOST_IDLE_AFTER * 2;
        out.publish(much_later, false, || st(30));
        assert!(out.idle);
        out.publish(much_later, true, || st(31));
        assert_eq!(rx.try_iter().last().unwrap().decoded_frames, 31);
        drop(st);
        // 0..4, the catch-up (12), 20..23 and the forced final state: the
        // idle publishes (10, 11, 30) made no copy.
        assert_eq!(made, 4 + 1 + 3 + 1, "idle publishes made no copy");
    }

    #[test]
    fn published_state_is_shared_without_copies() {
        let mut b = playing_worker(10.0);
        let shared = Arc::clone(&b.shared);
        let w = &mut b.worker;
        w.state.decoded_frames = 7;
        w.publish(Instant::now());
        let a = Arc::clone(&lock_state(&shared));
        assert_eq!(a.decoded_frames, 7);
        // A second reader sees the very same snapshot.
        let again = Arc::clone(&lock_state(&shared));
        assert!(Arc::ptr_eq(&a, &again));
        // A new publish swaps in a new snapshot; old readers keep theirs.
        w.state.decoded_frames = 8;
        w.publish(Instant::now());
        assert_eq!(a.decoded_frames, 7);
        assert_eq!(lock_state(&shared).decoded_frames, 8);
    }

    #[test]
    fn handle_state_arc_matches_state() {
        let ((handle, _frames, _states), _) = Fake::new(1.0).start();
        let st = wait_for(&handle, "load", |s| s.loaded);
        assert!(st.loaded);
        let arc = handle.state_arc();
        assert!(arc.loaded);
        assert_eq!(arc.codec, handle.state().codec);
        assert!(handle.content_frame_ms() >= 0.0);
        let watch = handle.state_watch();
        assert!(watch.rev() > 0 && watch.rev() <= handle.state_rev());
        assert_eq!(watch.state_arc().codec, handle.state_arc().codec);
        drop(handle);
        // The worker is gone; the watch still reads the final snapshot.
        assert!(!watch.state_arc().loaded);
    }

    #[test]
    fn startup_buffering_pictures_are_not_copied() {
        let (mut b, _, _, _) = manual_worker(10.0);
        let w = &mut b.worker;
        assert!(w.buffering && !w.paused);
        assert!(w.clock_frozen());
        w.deliver(EngineFrame::Cpu(cpu_frame(0.0)));
        assert!(w.last_cpu_frame.is_none(), "no copy while only buffering");
        assert!(w.last_cpu_missed);
        // Ended: held for an immediate capture.
        w.ended = true;
        w.deliver(EngineFrame::Cpu(cpu_frame(0.04)));
        assert_eq!(w.last_cpu_frame.as_ref().map(|f| f.pts_secs), Some(0.04));
    }

    #[test]
    fn idle_iterations_do_not_reassert_the_clock() {
        let mut b = playing_worker(10.0);
        let w = &mut b.worker;
        assert!(matches!(w.poll_commands(), Flow::Continue));
        assert_eq!(w.last_clock_frozen, Some(false));
        // Something outside the worker froze the clock without a command
        // (not something hosts do): an idle iteration leaves the clock lock
        // alone ...
        w.clock.set_paused(true);
        assert!(matches!(w.poll_commands(), Flow::Continue));
        assert!(w.clock.is_paused());
        // ... while a change of the worker's own frozen state applies.
        w.paused = true;
        assert!(matches!(w.poll_commands(), Flow::Continue));
        assert_eq!(w.last_clock_frozen, Some(true));
        w.paused = false;
        assert!(matches!(w.poll_commands(), Flow::Continue));
        assert!(!w.clock.is_paused());
        // Any command re-asserts it.
        w.clock.set_paused(true);
        b.cmd_tx.send(EngineCommand::SetVolume(1.0)).unwrap();
        assert!(matches!(b.worker.poll_commands(), Flow::Continue));
        assert!(!b.worker.clock.is_paused());
    }

    #[test]
    fn finishing_a_session_leaves_the_plane_pool_alone() {
        let mut b = playing_worker(1.0);
        crate::pool::own_pool();
        // A large plane parked by another (newer) session.
        const LEN: usize = 3_333_333;
        let plane = vec![0u8; LEN];
        let ptr = plane.as_ptr();
        crate::pool::recycle_plane(plane);
        b.worker.finish();
        assert!(!b.worker.state.loaded);
        let reused = crate::pool::take_plane_empty(LEN);
        assert_eq!(
            reused.as_ptr(),
            ptr,
            "the pool survived the old session's end"
        );
    }

    #[test]
    fn ab_loop_normalize_validates_and_clamps() {
        assert_eq!(normalize_ab_loop(2.0, 5.0, 10.0), Some((2.0, 5.0)));
        assert_eq!(normalize_ab_loop(0.0, 10.0, 10.0), Some((0.0, 10.0)));
        // Clamps end to known duration.
        assert_eq!(normalize_ab_loop(4.0, 25.0, 10.0), Some((4.0, 10.0)));
        // When duration is unknown (0), valid finite ranges pass through unchanged.
        assert_eq!(normalize_ab_loop(4.0, 25.0, 0.0), Some((4.0, 25.0)));
        // Invalid ranges are rejected.
        assert_eq!(normalize_ab_loop(f64::NAN, 5.0, 10.0), None);
        assert_eq!(normalize_ab_loop(1.0, f64::NAN, 10.0), None);
        assert_eq!(normalize_ab_loop(f64::INFINITY, 5.0, 10.0), None);
        assert_eq!(normalize_ab_loop(1.0, f64::INFINITY, 10.0), None);
        assert_eq!(normalize_ab_loop(-1.0, 5.0, 10.0), None);
        assert_eq!(normalize_ab_loop(5.0, 5.0, 10.0), None);
        assert_eq!(normalize_ab_loop(6.0, 5.0, 10.0), None);
        // Range entirely past known duration collapses after clamping.
        assert_eq!(normalize_ab_loop(12.0, 15.0, 10.0), None);
    }

    #[test]
    fn ab_loop_command_sets_clamps_ignores_invalid_and_clears() {
        let mut built = playing_worker(10.0);
        let w = &mut built.worker;
        assert_eq!(w.state.ab_loop, None);

        // Set a valid range.
        w.handle_command(EngineCommand::SetAbLoop(Some((2.0, 6.0))));
        w.refresh_state();
        assert_eq!(w.ab_loop, Some((2.0, 6.0)));
        assert_eq!(w.state.ab_loop, Some((2.0, 6.0)));

        // Invalid range is ignored and keeps the active loop.
        w.handle_command(EngineCommand::SetAbLoop(Some((8.0, 4.0))));
        w.handle_command(EngineCommand::SetAbLoop(Some((f64::NAN, 5.0))));
        w.handle_command(EngineCommand::SetAbLoop(Some((-1.0, 5.0))));
        w.refresh_state();
        assert_eq!(w.state.ab_loop, Some((2.0, 6.0)));

        // Clamped to duration.
        w.handle_command(EngineCommand::SetAbLoop(Some((3.0, 20.0))));
        w.refresh_state();
        assert_eq!(w.state.ab_loop, Some((3.0, 10.0)));

        // Clear cleanly.
        w.handle_command(EngineCommand::SetAbLoop(None));
        w.refresh_state();
        assert_eq!(w.ab_loop, None);
        assert_eq!(w.state.ab_loop, None);
    }

    #[test]
    fn ab_loop_wraps_position_back_to_start_when_reaching_end() {
        let mut built = playing_worker(10.0);
        let w = &mut built.worker;
        w.paused = false;
        w.buffering = false;
        w.ended = false;
        w.clock.set_paused(false);
        w.handle_command(EngineCommand::SetAbLoop(Some((2.0, 5.0))));

        // Before end: does not wrap.
        w.clock.set_time(4.5);
        w.check_ab_loop();
        assert!(w.position() >= 4.5 && w.position() < 5.0);

        // At/past end: seeks back to start.
        w.clock.set_time(5.2);
        w.check_ab_loop();
        assert!((w.clock.current_time() - 2.0).abs() < 0.05);
        assert!(!w.ended);

        // When paused: does not wrap.
        w.paused = true;
        w.buffering = false;
        w.clock.set_paused(true);
        w.clock.set_time(6.0);
        w.check_ab_loop();
        assert!((w.clock.current_time() - 6.0).abs() < 0.05);
    }

    #[test]
    fn set_deinterlace_command_updates_state() {
        let mut built = playing_worker(10.0);
        let w = &mut built.worker;
        assert_eq!(w.deinterlace, DeinterlaceMode::Auto);
        assert_eq!(w.state.deinterlace, DeinterlaceMode::Auto);

        w.handle_command(EngineCommand::SetDeinterlace(DeinterlaceMode::Blend));
        w.refresh_state();
        assert_eq!(w.deinterlace, DeinterlaceMode::Blend);
        assert_eq!(w.state.deinterlace, DeinterlaceMode::Blend);

        w.handle_command(EngineCommand::SetDeinterlace(DeinterlaceMode::Bob));
        w.refresh_state();
        assert_eq!(w.deinterlace, DeinterlaceMode::Bob);
        assert_eq!(w.state.deinterlace, DeinterlaceMode::Bob);

        w.handle_command(EngineCommand::SetDeinterlace(DeinterlaceMode::Off));
        w.refresh_state();
        assert_eq!(w.deinterlace, DeinterlaceMode::Off);
        assert_eq!(w.state.deinterlace, DeinterlaceMode::Off);
    }

    #[test]
    fn deliver_deinterlace_off_untouched_and_blend_suppresses_combing() {
        let mut built = playing_worker(10.0);
        let make_combed = || {
            let (width, height) = (4u32, 6u32);
            let mut y_plane = vec![0u8; (width * height) as usize];
            for y in 0..height as usize {
                let val = if y % 2 == 0 { 20u8 } else { 220u8 };
                for x in 0..width as usize {
                    y_plane[y * width as usize + x] = val;
                }
            }
            VideoFrame {
                width,
                height,
                pts_secs: 1.0,
                format: PixelFormat::Nv12,
                color_space: ColorSpace::Bt709,
                transfer: TransferFunction::Sdr,
                color_range: crate::ColorRange::Limited,
                hdr_metadata: crate::HdrMetadata::default(),
                sar: (1, 1),
                rotation_deg: 0,
                y_plane,
                y_stride: width,
                uv_plane: vec![128u8; (width * height.div_ceil(2)) as usize],
                uv_stride: width,
                chroma_location: crate::ChromaLocation::default(),
                dovi: None,
            }
        };

        built
            .worker
            .handle_command(EngineCommand::SetDeinterlace(DeinterlaceMode::Off));
        let original = make_combed();
        built.worker.deliver(EngineFrame::Cpu(original.clone()));
        let received_off = match built.frame_rx.recv().unwrap() {
            EngineFrame::Cpu(f) => f,
            EngineFrame::ZeroCopy(_) => panic!("expected CPU frame"),
        };
        assert_eq!(received_off, original);

        built
            .worker
            .handle_command(EngineCommand::SetDeinterlace(DeinterlaceMode::Blend));
        built.worker.deliver(EngineFrame::Cpu(make_combed()));
        let received_blend = match built.frame_rx.recv().unwrap() {
            EngineFrame::Cpu(f) => f,
            EngineFrame::ZeroCopy(_) => panic!("expected CPU frame"),
        };
        for y in 1..5usize {
            for x in 0..4usize {
                assert_eq!(received_blend.y_plane[y * 4 + x], 120, "row {y} col {x}");
            }
        }

        // Auto: a stream not known to be interlaced passes untouched.
        built
            .worker
            .handle_command(EngineCommand::SetDeinterlace(DeinterlaceMode::Auto));
        built.worker.deliver(EngineFrame::Cpu(make_combed()));
        match built.frame_rx.recv().unwrap() {
            EngineFrame::Cpu(f) => assert_eq!(f, make_combed(), "auto leaves progressive alone"),
            EngineFrame::ZeroCopy(_) => panic!("expected CPU frame"),
        }
        built
            .worker
            .deliver(EngineFrame::ZeroCopy(zero_copy_frame(1.1)));
        match built.frame_rx.recv().unwrap() {
            EngineFrame::ZeroCopy(f) => assert_eq!(f.deinterlace, None),
            EngineFrame::Cpu(_) => panic!("expected zero-copy frame"),
        }
        // Forced on: zero-copy pictures go to the GPU field deinterlacer.
        built
            .worker
            .handle_command(EngineCommand::SetDeinterlace(DeinterlaceMode::Bob));
        built
            .worker
            .deliver(EngineFrame::ZeroCopy(zero_copy_frame(1.2)));
        match built.frame_rx.recv().unwrap() {
            EngineFrame::ZeroCopy(f) => {
                assert_eq!(f.deinterlace, Some(FieldOrder::TopFieldFirst))
            }
            EngineFrame::Cpu(_) => panic!("expected zero-copy frame"),
        }
    }
}

#[cfg(test)]
mod start_lead_tests {
    use super::*;

    const MIB: u64 = 1024 * 1024;

    #[test]
    fn off_or_unknown_rate_never_waits() {
        assert_eq!(
            start_lead_bytes(0.0, Some(1e7), 10 * MIB, 10.0, 100 * MIB),
            None
        );
        assert_eq!(
            start_lead_bytes(-1.0, Some(1e7), 10 * MIB, 10.0, 100 * MIB),
            None
        );
        assert_eq!(
            start_lead_bytes(f64::NAN, Some(1e7), 10 * MIB, 10.0, 100 * MIB),
            None
        );
        // No stream look-ahead (tiny cache): nothing would ever fill.
        assert_eq!(start_lead_bytes(1.5, Some(1e7), 10 * MIB, 10.0, 0), None);
        // No measured rate, no length or no duration.
        assert_eq!(start_lead_bytes(1.5, None, 0, 10.0, 100 * MIB), None);
        assert_eq!(start_lead_bytes(1.5, None, 10 * MIB, 0.0, 100 * MIB), None);
        assert_eq!(
            start_lead_bytes(1.5, None, 10 * MIB, f64::NAN, 100 * MIB),
            None
        );
    }

    #[test]
    fn average_rate_until_measured() {
        // A 91.7 GB, 166 min remux averages ~9.2 MB/s: 1.5 s is ~13.8 MB.
        let len = 91_700_000_000u64;
        let need = start_lead_bytes(1.5, None, len, 166.0 * 60.0, 112 * MIB).unwrap();
        assert!((13_000_000..14_500_000).contains(&need), "{need}");
        // A measured 137 Mbit/s peak (17.1 MB/s) wins over the average.
        let need = start_lead_bytes(1.5, Some(17.125e6), len, 166.0 * 60.0, 112 * MIB).unwrap();
        assert!((25_000_000..26_000_000).contains(&need), "{need}");
        // A bogus measurement falls back to the average.
        assert_eq!(
            start_lead_bytes(1.5, Some(f64::NAN), len, 166.0 * 60.0, 112 * MIB),
            start_lead_bytes(1.5, None, len, 166.0 * 60.0, 112 * MIB)
        );
    }

    #[test]
    fn capped_below_what_the_stream_can_hold() {
        let need = start_lead_bytes(60.0, Some(20e6), 100_000 * MIB, 3600.0, 48 * MIB).unwrap();
        assert_eq!(need, (48 * MIB) * 3 / 4);
    }

    #[test]
    fn a_fast_line_needs_less_of_a_lead() {
        // 80 Mbit/s for a film of 24, and far more than enough.
        assert!((lead_share(10e6, 3e6) - 0.9).abs() < 1e-9);
        assert_eq!(lead_share(100e6, 3e6), 0.8);
        // Twice as much, just enough, or not that.
        assert!((lead_share(6e6, 3e6) - 1.5).abs() < 1e-9);
        assert_eq!(lead_share(3.3e6, 3e6), 2.5);
        assert_eq!(lead_share(1e6, 3e6), 2.5);
        for unknown in [0.0, -1.0, f64::NAN] {
            assert_eq!(lead_share(unknown, 3e6), 1.0);
        }
        assert_eq!(lead_share(3e6, 0.0), 1.0);
    }

    #[test]
    fn the_line_is_what_came_while_a_start_was_waited_for() {
        let begun = Instant::now();
        let after = |ms: u64| begun + Duration::from_millis(ms);
        let mut line = LeadLine {
            known: 5e6,
            since: None,
        };
        // What was known holds until enough came to tell; what the film's reader measured is newer.
        assert_eq!(line.speed(begun, MIB, 0), 5e6);
        assert_eq!(line.speed(after(50), 2 * MIB, 8_000_000), 8e6);
        let now = line.speed(after(200), 3 * MIB, 8_000_000);
        assert!((now - 10.0 * MIB as f64).abs() < 1.0, "{now}");
        // The next start begins with that.
        line.since = None;
        assert_eq!(line.speed(after(9000), 90 * MIB, 0), now);
    }

    #[test]
    fn the_lead_is_off_by_default() {
        assert_eq!(EngineConfig::default().start_lead_secs, 0.0);
        assert!(START_LEAD_MAX_WAIT <= Duration::from_secs(3));
    }
}
