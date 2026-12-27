//! PulseAudio "simple" output (`libpulse-simple.so.0`, opened at runtime).
//!
//! On Linux this is the preferred output: PipeWire serves it natively through
//! `pipewire-pulse`, which follows the default sink across hot-plugs
//! (Bluetooth headphones connecting mid-playback), reports the full sink
//! latency (A2DP included) for lip-sync, and flushes instantly on pause and
//! seek. A pause puts back what its flush dropped (see [`Rewind`]), so
//! resuming neither skips audio nor jumps the clock; a seek drops it all.
//! One thread renders a fixed chunk and hands it to the blocking
//! `pa_simple_write`, which paces the loop: no busy-waiting, even when the
//! player has nothing queued and the chunk is silence.
//!
//! Stereo by default; 5.1 and 7.1 open with an explicit WAVE / SMPTE
//! channel map (`FL FR FC LFE RL RR [SL SR]`). A failed write (sink
//! unplugged, server restarted) drops the connection and reconnects with a
//! bounded exponential backoff. A longer pause gives the connection up too,
//! so that the sink can rest, headphones included.
//!
//! No build-time C library: the five functions are resolved with
//! `libloading`, so a system without libpulse simply falls back to cpal.

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{PlayerError, Result};

/// `PA_STREAM_PLAYBACK` (`pa_stream_direction_t`).
const PA_STREAM_PLAYBACK: c_int = 1;
/// `PA_SAMPLE_FLOAT32LE` (`pa_sample_format_t`).
#[cfg(target_endian = "little")]
const PA_SAMPLE_FLOAT32NE: c_int = 5;
/// `PA_SAMPLE_FLOAT32BE` (`pa_sample_format_t`).
#[cfg(target_endian = "big")]
const PA_SAMPLE_FLOAT32NE: c_int = 6;

/// Frames rendered and written per iteration (~21 ms at 48 kHz).
const CHUNK_FRAMES: usize = 1024;
/// Target server-side buffer (`tlength`).
const TARGET_BUFFER_SECS: f64 = 0.060;
/// Latency assumed when the server cannot report one.
const FALLBACK_LATENCY_SECS: f64 = TARGET_BUFFER_SECS;
/// Latency above this is treated as bogus and clamped.
const MAX_LATENCY_SECS: f64 = 2.0;
/// Written audio kept for a pause to put back what its flush drops (at
/// most `tlength`, see [`pause_dropped_secs`]), with room to spare.
const HISTORY_SECS: f64 = 0.150;
/// First pause between reconnect attempts after the server went away;
/// doubled per failed attempt up to [`RECONNECT_MAX_DELAY`].
const RECONNECT_DELAY: Duration = Duration::from_millis(100);
/// Longest pause between reconnect attempts.
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(2);
/// Paused for this long, the connection goes: a stream that only stands there
/// keeps the sink awake (and there is no way to cork it).
const REST_AFTER: Duration = Duration::from_millis(super::REST_AFTER_MS);

/// `PA_CHANNELS_MAX` from `<pulse/sample.h>`.
const PA_CHANNELS_MAX: usize = 32;

/// `pa_channel_position_t` values from `<pulse/channelmap.h>` (checked
/// against the installed header: MONO = 0, then FRONT_LEFT.. in order).
#[allow(dead_code)]
mod position {
    pub const MONO: i32 = 0;
    pub const FRONT_LEFT: i32 = 1;
    pub const FRONT_RIGHT: i32 = 2;
    pub const FRONT_CENTER: i32 = 3;
    pub const REAR_CENTER: i32 = 4;
    pub const REAR_LEFT: i32 = 5;
    pub const REAR_RIGHT: i32 = 6;
    pub const LFE: i32 = 7;
    pub const FRONT_LEFT_OF_CENTER: i32 = 8;
    pub const FRONT_RIGHT_OF_CENTER: i32 = 9;
    pub const SIDE_LEFT: i32 = 10;
    pub const SIDE_RIGHT: i32 = 11;
}

const APP_NAME: &CStr = c"Veylo";
const STREAM_NAME: &CStr = c"Playback";

/// `pa_sample_spec` from `<pulse/sample.h>`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct PaSampleSpec {
    format: c_int,
    rate: u32,
    channels: u8,
}

/// `pa_buffer_attr` from `<pulse/def.h>`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct PaBufferAttr {
    maxlength: u32,
    tlength: u32,
    prebuf: u32,
    minreq: u32,
    fragsize: u32,
}

/// `pa_channel_map` from `<pulse/channelmap.h>`.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct PaChannelMap {
    channels: u8,
    map: [c_int; PA_CHANNELS_MAX],
}

/// The explicit map for `channels`, in the order the player's
/// [`Remixer`](super::mix::Remixer) produces them (WAVE / SMPTE): stereo
/// `FL FR`, 5.1 `FL FR FC LFE RL RR`, 7.1 `FL FR FC LFE RL RR SL SR`.
/// `None` (server default map) for any other count.
fn channel_map(channels: u8) -> Option<PaChannelMap> {
    use position::*;
    let positions: &[i32] = match channels {
        2 => &[FRONT_LEFT, FRONT_RIGHT],
        6 => &[
            FRONT_LEFT,
            FRONT_RIGHT,
            FRONT_CENTER,
            LFE,
            REAR_LEFT,
            REAR_RIGHT,
        ],
        8 => &[
            FRONT_LEFT,
            FRONT_RIGHT,
            FRONT_CENTER,
            LFE,
            REAR_LEFT,
            REAR_RIGHT,
            SIDE_LEFT,
            SIDE_RIGHT,
        ],
        _ => return None,
    };
    let mut map = [0; PA_CHANNELS_MAX];
    map[..positions.len()].copy_from_slice(positions);
    Some(PaChannelMap { channels, map })
}

/// Pause before reconnect attempt `failures + 1`: [`RECONNECT_DELAY`]
/// doubled per failure, capped at [`RECONNECT_MAX_DELAY`].
fn reconnect_delay(failures: u32) -> Duration {
    RECONNECT_DELAY
        .saturating_mul(1u32 << failures.min(16))
        .min(RECONNECT_MAX_DELAY)
}

/// Everything needed to (re)open the same stream.
struct ConnParams {
    spec: PaSampleSpec,
    attr: PaBufferAttr,
    map: Option<PaChannelMap>,
}

/// Opaque `pa_simple`.
#[repr(C)]
struct PaSimple {
    _private: [u8; 0],
}

type NewFn = unsafe extern "C" fn(
    *const c_char,
    *const c_char,
    c_int,
    *const c_char,
    *const c_char,
    *const PaSampleSpec,
    *const PaChannelMap,
    *const PaBufferAttr,
    *mut c_int,
) -> *mut PaSimple;
type WriteFn = unsafe extern "C" fn(*mut PaSimple, *const c_void, usize, *mut c_int) -> c_int;
type LatencyFn = unsafe extern "C" fn(*mut PaSimple, *mut c_int) -> u64;
type FlushFn = unsafe extern "C" fn(*mut PaSimple, *mut c_int) -> c_int;
type FreeFn = unsafe extern "C" fn(*mut PaSimple);
type StrErrorFn = unsafe extern "C" fn(c_int) -> *const c_char;

/// The resolved entry points; the library stays loaded while this lives.
struct Api {
    new: NewFn,
    write: WriteFn,
    get_latency: LatencyFn,
    flush: FlushFn,
    free: FreeFn,
    strerror: Option<StrErrorFn>,
    _lib: Option<libloading::Library>,
}

impl Api {
    fn load() -> Result<Self> {
        let err = |e: libloading::Error| PlayerError::Audio(format!("libpulse-simple: {e}"));
        // SAFETY: loading a system library whose initialisers are benign;
        // every symbol is cast to its exact `<pulse/simple.h>` signature.
        unsafe {
            let lib = libloading::Library::new("libpulse-simple.so.0").map_err(err)?;
            let new = *lib.get::<NewFn>(b"pa_simple_new\0").map_err(err)?;
            let write = *lib.get::<WriteFn>(b"pa_simple_write\0").map_err(err)?;
            let get_latency = *lib
                .get::<LatencyFn>(b"pa_simple_get_latency\0")
                .map_err(err)?;
            let flush = *lib.get::<FlushFn>(b"pa_simple_flush\0").map_err(err)?;
            let free = *lib.get::<FreeFn>(b"pa_simple_free\0").map_err(err)?;
            // From libpulse.so.0, a dependency: dlsym on this handle finds it.
            let strerror = lib.get::<StrErrorFn>(b"pa_strerror\0").ok().map(|s| *s);
            Ok(Self {
                new,
                write,
                get_latency,
                flush,
                free,
                strerror,
                _lib: Some(lib),
            })
        }
    }

    fn describe(&self, code: c_int) -> String {
        if let Some(f) = self.strerror {
            // SAFETY: pa_strerror returns a static string or NULL.
            let s = unsafe { f(code) };
            if !s.is_null() {
                // SAFETY: non-null, NUL-terminated, static.
                return unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned();
            }
        }
        format!("error {code}")
    }
}

/// An open `pa_simple` playback connection, freed on drop.
struct Conn {
    api: Arc<Api>,
    handle: *mut PaSimple,
}

// SAFETY: a pa_simple handle may be used from any one thread at a time; the
// connection is created on one thread and then owned by the output thread.
unsafe impl Send for Conn {}

impl Conn {
    /// To the default sink, whichever that is.
    fn open(api: &Arc<Api>, params: &ConnParams) -> Result<Self> {
        let mut err: c_int = 0;
        let map = params
            .map
            .as_ref()
            .map_or(ptr::null(), |m| m as *const PaChannelMap);
        // SAFETY: all pointers are valid for the call; NULL server, device
        // and channel map select the defaults.
        let handle = unsafe {
            (api.new)(
                ptr::null(),
                APP_NAME.as_ptr(),
                PA_STREAM_PLAYBACK,
                ptr::null(),
                STREAM_NAME.as_ptr(),
                &params.spec,
                map,
                &params.attr,
                &mut err,
            )
        };
        if handle.is_null() {
            return Err(PlayerError::Audio(format!(
                "pulse: cannot connect: {}",
                api.describe(err)
            )));
        }
        Ok(Self {
            api: Arc::clone(api),
            handle,
        })
    }

    fn write(&mut self, samples: &[f32]) -> std::result::Result<(), String> {
        let mut err: c_int = 0;
        // SAFETY: `samples` is valid for its byte length; handle is live.
        let r = unsafe {
            (self.api.write)(
                self.handle,
                samples.as_ptr().cast(),
                std::mem::size_of_val(samples),
                &mut err,
            )
        };
        if r < 0 {
            Err(self.api.describe(err))
        } else {
            Ok(())
        }
    }

    fn latency_secs(&mut self) -> f64 {
        latency_secs(self.latency_usec())
    }

    /// The latency, or `None` when the server cannot report one.
    fn latency_checked(&mut self) -> Option<f64> {
        checked_latency_secs(self.latency_usec())
    }

    fn latency_usec(&mut self) -> u64 {
        let mut err: c_int = 0;
        // SAFETY: handle is live.
        unsafe { (self.api.get_latency)(self.handle, &mut err) }
    }

    fn flush(&mut self) {
        let mut err: c_int = 0;
        // SAFETY: handle is live.
        if unsafe { (self.api.flush)(self.handle, &mut err) } < 0 {
            log::debug!("pulse: flush failed: {}", self.api.describe(err));
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        // SAFETY: handle came from pa_simple_new and is freed exactly once.
        unsafe { (self.api.free)(self.handle) };
    }
}

/// `pa_usec_t` latency to seconds; `(pa_usec_t)-1` is an error.
fn latency_secs(usec: u64) -> f64 {
    checked_latency_secs(usec).unwrap_or(FALLBACK_LATENCY_SECS)
}

/// [`latency_secs`] without the fallback: `None` for the error value.
fn checked_latency_secs(usec: u64) -> Option<f64> {
    (usec != u64::MAX).then(|| (usec as f64 * 1e-6).clamp(0.0, MAX_LATENCY_SECS))
}

/// The tail of what was written, so a pause can put back what its flush
/// dropped. `pa_simple_flush` throws away everything the server still holds
/// (60–80 ms): without this every pause/resume skipped that much audio, and
/// the clock, frozen on the audible sample, jumped as far on resume. A seek
/// or reconnect clears it all.
#[derive(Debug)]
struct Rewind {
    channels: usize,
    /// The last samples written (interleaved, whole frames), oldest first.
    history: VecDeque<f32>,
    /// Most samples `history` keeps.
    cap: usize,
    /// Samples at the end of `history` rendered while paused: silence
    /// outside the timeline, dropped by a rewind but never written again.
    silent_tail: usize,
    /// Samples to write again before rendering more, oldest first.
    replay: VecDeque<f32>,
}

impl Rewind {
    fn new(rate: u32, channels: u8) -> Self {
        let channels = usize::from(channels.max(1));
        // At least `tlength` and two chunks, even at 8 kHz where one chunk
        // is 128 ms.
        let frames = ((f64::from(rate) * HISTORY_SECS).ceil() as usize)
            .max((f64::from(rate) * TARGET_BUFFER_SECS).ceil() as usize + 2 * CHUNK_FRAMES);
        let cap = frames * channels;
        Self {
            channels,
            history: VecDeque::with_capacity(cap),
            cap,
            silent_tail: 0,
            replay: VecDeque::new(),
        }
    }

    /// `samples` reached the server; `live` is false for pause silence.
    fn record(&mut self, samples: &[f32], live: bool) {
        self.history.extend(samples.iter().copied());
        self.silent_tail = if live {
            0
        } else {
            self.silent_tail + samples.len()
        };
        let excess = self.history.len().saturating_sub(self.cap);
        if excess > 0 {
            self.history.drain(..excess);
        }
        self.silent_tail = self.silent_tail.min(self.history.len());
    }

    /// A flush dropped the last `dropped_secs` written: queue them to be
    /// written again, ahead of anything still waiting from an earlier
    /// rewind. Returns the samples queued.
    fn rewind(&mut self, dropped_secs: f64, rate: u32) -> usize {
        let (dropped, replay) = rewind_span(
            dropped_secs,
            rate,
            self.channels,
            self.history.len(),
            self.silent_tail,
        );
        let start = self.history.len() - dropped;
        // Written again later, they return to the history then.
        let mut tail: Vec<f32> = self.history.drain(start..).collect();
        tail.truncate(replay);
        for s in tail.into_iter().rev() {
            self.replay.push_front(s);
        }
        self.silent_tail = 0;
        replay
    }

    /// Move the next replayed samples (whole frames) into `buf`; returns
    /// how many, 0 when nothing waits.
    fn take_replay(&mut self, buf: &mut [f32]) -> usize {
        let n = self
            .replay
            .len()
            .min(buf.len() / self.channels * self.channels);
        for (dst, src) in buf.iter_mut().zip(self.replay.drain(..n)) {
            *dst = src;
        }
        n
    }

    /// A seek or a new connection: nothing written before plays again.
    fn clear(&mut self) {
        self.history.clear();
        self.replay.clear();
        self.silent_tail = 0;
    }
}

/// Seconds of written audio a pause's flush threw away, from the latency
/// just before and just after it. What still counts after the flush (a
/// device buffer no flush reaches, e.g. Bluetooth on PulseAudio) plays out
/// during the pause. The flush only empties the stream's own buffer, which
/// never holds more than `tlength`: PipeWire-Pulse reports no latency at
/// all right after a flush, though the device (e.g. a speaker DSP chain
/// worth 170 ms) still plays what it had, so its whole figure would replay
/// audio already heard.
fn pause_dropped_secs(before: f64, after: f64) -> f64 {
    let dropped = before - after;
    if dropped.is_finite() {
        dropped.clamp(0.0, TARGET_BUFFER_SECS)
    } else {
        0.0
    }
}

/// Of `history_len` written samples (interleaved, `channels` per frame),
/// those the last `dropped_secs` at `rate` cover (whole frames, at most the
/// history), and how many of them to write again: all but the
/// `silent_tail` of pause silence at the end. `(dropped, replay)`.
fn rewind_span(
    dropped_secs: f64,
    rate: u32,
    channels: usize,
    history_len: usize,
    silent_tail: usize,
) -> (usize, usize) {
    let channels = channels.max(1);
    let frames = if dropped_secs.is_finite() && dropped_secs > 0.0 {
        (dropped_secs * f64::from(rate)).round() as usize
    } else {
        0
    };
    let whole = history_len / channels * channels;
    let dropped = frames.saturating_mul(channels).min(whole);
    let silent = silent_tail.min(dropped);
    (dropped, dropped - silent)
}

fn sample_spec(rate: u32, channels: u8) -> PaSampleSpec {
    PaSampleSpec {
        format: PA_SAMPLE_FLOAT32NE,
        rate,
        channels,
    }
}

/// `tlength` ~[`TARGET_BUFFER_SECS`], whole frames; the rest server default.
fn buffer_attr(rate: u32, channels: u8) -> PaBufferAttr {
    let frame = std::mem::size_of::<f32>() as u32 * u32::from(channels.max(1));
    let frames = ((f64::from(rate) * TARGET_BUFFER_SECS).round() as u32).max(1);
    PaBufferAttr {
        maxlength: u32::MAX,
        tlength: frames * frame,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: u32::MAX,
    }
}

#[derive(Debug, Default)]
struct Control {
    paused: bool,
    flush_gen: u64,
    shutdown: bool,
    /// The output thread has returned (or unwound).
    exited: bool,
}

/// How long dropping a stream waits for its thread. A write blocked in a
/// hung server (`pa_simple_write` has no timeout) must not freeze the
/// caller: past this the thread is left to finish on its own.
const DROP_JOIN_TIMEOUT: Duration = Duration::from_secs(2);

/// Marks the output thread as exited when it returns or unwinds.
struct ExitFlag(Shared);

impl Drop for ExitFlag {
    fn drop(&mut self) {
        lock(&self.0).exited = true;
        self.0 .1.notify_all();
    }
}

type Shared = Arc<(Mutex<Control>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, Control> {
    shared.0.lock().unwrap_or_else(|p| p.into_inner())
}

/// A playback stream on a PulseAudio / PipeWire-Pulse sink, fed
/// by a render callback on the `veylo-pulse-out` thread.
pub(super) struct PulseStream {
    control: Shared,
    thread: Option<JoinHandle<()>>,
    rate: u32,
    channels: u8,
    /// Writes that found the server buffer nearly empty (see
    /// [`PulseStream::near_underruns`]).
    near_underruns: Arc<AtomicU64>,
}

impl PulseStream {
    /// Connect synchronously (an error here means "use another backend") for
    /// `channels` of 2, 6 (5.1) or 8 (7.1) in the WAVE order, then start the
    /// output thread calling `render(buf, latency_secs)` for each interleaved
    /// f32 chunk, where `latency_secs` is how long until the chunk's first
    /// sample is audible. `render` returns `false` when the chunk is pause
    /// silence outside the timeline (nothing consumed), which a pause's rewind
    /// must not write again.
    pub(super) fn open<F>(rate: u32, channels: u8, render: F) -> Result<Self>
    where
        F: FnMut(&mut [f32], f64) -> bool + Send + 'static,
    {
        let rate = rate.clamp(8_000, 192_000);
        let channels = channels.clamp(1, PA_CHANNELS_MAX as u8);
        let api = Arc::new(Api::load()?);
        let params = ConnParams {
            spec: sample_spec(rate, channels),
            attr: buffer_attr(rate, channels),
            map: channel_map(channels),
        };
        let conn = Conn::open(&api, &params)?;
        let control: Shared = Arc::new((Mutex::new(Control::default()), Condvar::new()));
        let thread_control = Arc::clone(&control);
        let near_underruns = Arc::new(AtomicU64::new(0));
        let thread_near = Arc::clone(&near_underruns);
        let thread = std::thread::Builder::new()
            .name("veylo-pulse-out".into())
            .spawn(move || {
                let _exit = ExitFlag(Arc::clone(&thread_control));
                let near = &thread_near;
                output_loop(
                    conn,
                    &api,
                    &params,
                    &thread_control,
                    near,
                    REST_AFTER,
                    render,
                );
            })?;
        Ok(Self {
            control,
            thread: Some(thread),
            rate,
            channels,
            near_underruns,
        })
    }

    pub(super) fn rate(&self) -> u32 {
        self.rate
    }

    pub(super) fn channels(&self) -> u8 {
        self.channels
    }

    /// Chunks written while playing that found less than one chunk of audio
    /// still queued in the server (its reported latency below the chunk
    /// length): the stream was close to running dry. A proxy only: the
    /// simple API cannot see real PipeWire xruns, which need the async
    /// `pa_stream` API's underflow callback (`pa_stream_set_underflow_callback`).
    pub(super) fn near_underruns(&self) -> u64 {
        self.near_underruns.load(Ordering::Relaxed)
    }

    /// Stop writing and drop what the server still holds; resume on `false`
    /// with what that flush dropped, so nothing is skipped.
    pub(super) fn set_paused(&self, paused: bool) {
        lock(&self.control).paused = paused;
        self.control.1.notify_all();
    }

    /// Drop what the server still holds (seek) before the next chunk, and
    /// anything a pause kept to write again.
    pub(super) fn request_flush(&self) {
        let mut c = lock(&self.control);
        c.flush_gen = c.flush_gen.wrapping_add(1);
        drop(c);
        self.control.1.notify_all();
    }
}

impl Drop for PulseStream {
    fn drop(&mut self) {
        let mut c = lock(&self.control);
        c.shutdown = true;
        self.control.1.notify_all();
        let (c, _) = self
            .control
            .1
            .wait_timeout_while(c, DROP_JOIN_TIMEOUT, |c| !c.exited)
            .unwrap_or_else(|p| p.into_inner());
        let exited = c.exited;
        drop(c);
        if let Some(t) = self.thread.take() {
            if exited {
                // The thread owns the connection and freed it on the way out.
                let _ = t.join();
            } else {
                // Stuck in a write to a server that stopped answering: leave
                // it (it owns everything it uses) rather than hang here.
                log::warn!("pulse: output thread did not stop in time; detaching it");
            }
        }
    }
}

/// Wait up to `timeout` unless shut down; `true` once shutdown is set.
fn wait_shutdown(control: &Shared, timeout: Duration) -> bool {
    let guard = lock(control);
    let (guard, _) = control
        .1
        .wait_timeout_while(guard, timeout, |c| !c.shutdown)
        .unwrap_or_else(|p| p.into_inner());
    guard.shutdown
}

fn output_loop<F>(
    conn: Conn,
    api: &Arc<Api>,
    params: &ConnParams,
    control: &Shared,
    near_underruns: &AtomicU64,
    rest_after: Duration,
    mut render: F,
) where
    F: FnMut(&mut [f32], f64) -> bool,
{
    // Below one chunk of queued audio the next write is close to late.
    let chunk_secs = CHUNK_FRAMES as f64 / f64::from(params.spec.rate.max(1));
    // The server buffer fills from empty over the first writes after a
    // (re)connect, flush or pause (about `tlength` worth): only writes
    // after that are checked.
    let warm_after = (TARGET_BUFFER_SECS / chunk_secs).ceil() as u32 + 1;
    let mut writes = 0u32;
    let mut conn = Some(conn);
    let mut buf = vec![0.0f32; CHUNK_FRAMES * usize::from(params.spec.channels)];
    // Failed reconnect attempts since the connection was lost.
    let mut failures = 0u32;
    let mut last_flush_gen = 0u64;
    let mut flushed_for_pause = false;
    // The connection was given up for a pause: what that kept still plays.
    let mut rested = false;
    let rate = params.spec.rate;
    let mut rewind = Rewind::new(rate, params.spec.channels);
    loop {
        let c = lock(control);
        if c.shutdown {
            break;
        }
        if c.paused {
            writes = 0;
            if !flushed_for_pause {
                drop(c);
                if let Some(conn) = conn.as_mut() {
                    // The flush drops what the server holds and has not
                    // played: measure it to write it again on resume.
                    let before = conn.latency_checked();
                    conn.flush();
                    if let Some(before) = before {
                        let after = conn.latency_checked().unwrap_or(0.0);
                        let dropped = pause_dropped_secs(before, after);
                        let kept = rewind.rewind(dropped, rate);
                        log::trace!(
                            "pulse: pause flush: latency {:.1} -> {:.1} ms, replaying {:.1} ms",
                            before * 1e3,
                            after * 1e3,
                            (kept / rewind.channels) as f64 * 1e3 / f64::from(rate.max(1))
                        );
                    }
                }
                flushed_for_pause = true;
                continue;
            }
            let waits = |c: &mut Control| c.paused && !c.shutdown;
            if conn.is_none() {
                let _c = control
                    .1
                    .wait_while(c, waits)
                    .unwrap_or_else(|p| p.into_inner());
                continue;
            }
            let (c, waited) = control
                .1
                .wait_timeout_while(c, rest_after, waits)
                .unwrap_or_else(|p| p.into_inner());
            drop(c);
            if waited.timed_out() {
                log::debug!("pulse: paused for a while; the sink may rest");
                conn = None;
                rested = true;
            }
            continue;
        }
        flushed_for_pause = false;
        let flush = c.flush_gen != last_flush_gen;
        last_flush_gen = c.flush_gen;
        drop(c);

        let Some(stream) = conn.as_mut() else {
            // Reconnect after a failure with a growing (bounded) backoff,
            // until shutdown.
            match Conn::open(api, params) {
                Ok(c) => {
                    conn = Some(c);
                    writes = 0;
                    let sought = flush || lock(control).flush_gen != last_flush_gen;
                    if !std::mem::take(&mut rested) || sought {
                        log::info!(
                            "audio output: pulse reconnected after {failures} failed attempts"
                        );
                        // What the old connection held is gone: start clean.
                        last_flush_gen = lock(control).flush_gen;
                        rewind.clear();
                    }
                    failures = 0;
                }
                Err(e) => {
                    failures = failures.saturating_add(1);
                    // (The film goes on meanwhile.)
                    rested = false;
                    if failures == 1 || failures.is_power_of_two() {
                        log::warn!("audio output: pulse reconnect attempt {failures} failed: {e}");
                    }
                    if wait_shutdown(control, reconnect_delay(failures)) {
                        break;
                    }
                }
            }
            continue;
        };
        if flush {
            stream.flush();
            writes = 0;
            // A seek: nothing from before it plays again.
            rewind.clear();
        }
        // What a pause dropped goes first, then new audio; both are already
        // counted on the clock, so the replay renders nothing.
        let replayed = rewind.take_replay(&mut buf);
        let (len, live) = if replayed > 0 {
            (replayed, true)
        } else {
            let latency = stream.latency_secs();
            if writes >= warm_after && latency < chunk_secs {
                near_underruns.fetch_add(1, Ordering::Relaxed);
            }
            (buf.len(), render(&mut buf, latency))
        };
        writes = writes.saturating_add(1);
        let chunk = &buf[..len];
        if let Err(e) = stream.write(chunk) {
            log::warn!("audio output: pulse write failed ({e}); reconnecting");
            // Free the broken connection before the first reconnect attempt.
            conn = None;
            failures = 0;
            if wait_shutdown(control, RECONNECT_DELAY) {
                break;
            }
        } else {
            rewind.record(chunk, live);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{align_of, offset_of, size_of};
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::time::Instant;

    #[test]
    fn sample_spec_matches_c_layout() {
        assert_eq!(size_of::<PaSampleSpec>(), 12);
        assert_eq!(align_of::<PaSampleSpec>(), 4);
        assert_eq!(offset_of!(PaSampleSpec, format), 0);
        assert_eq!(offset_of!(PaSampleSpec, rate), 4);
        assert_eq!(offset_of!(PaSampleSpec, channels), 8);
        let s = sample_spec(48_000, 2);
        #[cfg(target_endian = "little")]
        assert_eq!(s.format, 5);
        assert_eq!((s.rate, s.channels), (48_000, 2));
    }

    #[test]
    fn buffer_attr_matches_c_layout_and_targets_60ms() {
        assert_eq!(size_of::<PaBufferAttr>(), 20);
        assert_eq!(offset_of!(PaBufferAttr, maxlength), 0);
        assert_eq!(offset_of!(PaBufferAttr, tlength), 4);
        assert_eq!(offset_of!(PaBufferAttr, prebuf), 8);
        assert_eq!(offset_of!(PaBufferAttr, minreq), 12);
        assert_eq!(offset_of!(PaBufferAttr, fragsize), 16);
        let a = buffer_attr(48_000, 2);
        assert_eq!(a.tlength, 2880 * 8);
        let a = buffer_attr(44_100, 2);
        assert_eq!(a.tlength % 8, 0);
        assert_eq!(a.tlength, 2646 * 8);
        assert_eq!(
            (a.maxlength, a.prebuf, a.minreq, a.fragsize),
            (u32::MAX, u32::MAX, u32::MAX, u32::MAX)
        );
    }

    #[test]
    fn channel_map_matches_c_layout() {
        assert_eq!(size_of::<PaChannelMap>(), 4 + 4 * PA_CHANNELS_MAX);
        assert_eq!(align_of::<PaChannelMap>(), 4);
        assert_eq!(offset_of!(PaChannelMap, channels), 0);
        assert_eq!(offset_of!(PaChannelMap, map), 4);
        // `pa_channel_position_t` is a C enum: int-sized.
        assert_eq!(size_of::<c_int>(), 4);
    }

    #[test]
    fn channel_positions_match_pulse_header() {
        use position::*;
        assert_eq!(
            [
                MONO,
                FRONT_LEFT,
                FRONT_RIGHT,
                FRONT_CENTER,
                REAR_CENTER,
                REAR_LEFT,
                REAR_RIGHT,
                LFE
            ],
            [0, 1, 2, 3, 4, 5, 6, 7]
        );
        assert_eq!(
            [
                FRONT_LEFT_OF_CENTER,
                FRONT_RIGHT_OF_CENTER,
                SIDE_LEFT,
                SIDE_RIGHT
            ],
            [8, 9, 10, 11]
        );
    }

    #[test]
    fn channel_maps_for_stereo_51_71() {
        let m = channel_map(2).unwrap();
        assert_eq!(m.channels, 2);
        assert_eq!(&m.map[..2], &[1, 2]);
        assert!(m.map[2..].iter().all(|p| *p == 0));
        // 5.1: FL FR FC LFE RL RR.
        let m = channel_map(6).unwrap();
        assert_eq!(m.channels, 6);
        assert_eq!(&m.map[..6], &[1, 2, 3, 7, 5, 6]);
        // 7.1: FL FR FC LFE RL RR SL SR.
        let m = channel_map(8).unwrap();
        assert_eq!(m.channels, 8);
        assert_eq!(&m.map[..8], &[1, 2, 3, 7, 5, 6, 10, 11]);
        assert!(channel_map(1).is_none());
        assert!(channel_map(4).is_none());
        // Same speaker order as the Remixer's 5.1 / 7.1 layouts.
        use super::super::mix::{layout, Pos};
        let to_pa = |p: Pos| match p {
            Pos::FrontLeft => position::FRONT_LEFT,
            Pos::FrontRight => position::FRONT_RIGHT,
            Pos::FrontCentre => position::FRONT_CENTER,
            Pos::Lfe => position::LFE,
            Pos::RearLeft => position::REAR_LEFT,
            Pos::RearRight => position::REAR_RIGHT,
            Pos::RearCentre => position::REAR_CENTER,
            Pos::SideLeft => position::SIDE_LEFT,
            Pos::SideRight => position::SIDE_RIGHT,
            Pos::Other(_) => -1,
        };
        for ch in [2u8, 6, 8] {
            let want: Vec<i32> = layout(usize::from(ch)).iter().copied().map(to_pa).collect();
            assert_eq!(&channel_map(ch).unwrap().map[..usize::from(ch)], &want[..]);
        }
    }

    #[test]
    fn dropping_a_stream_never_hangs_on_a_stuck_writer() {
        let make = |stuck: Duration| {
            let control: Shared = Arc::new((Mutex::new(Control::default()), Condvar::new()));
            let thread_control = Arc::clone(&control);
            let thread = std::thread::spawn(move || {
                let _exit = ExitFlag(Arc::clone(&thread_control));
                // A write that ignores shutdown for `stuck`.
                std::thread::sleep(stuck);
            });
            PulseStream {
                control,
                thread: Some(thread),
                rate: 48_000,
                channels: 2,
                near_underruns: Arc::new(AtomicU64::new(0)),
            }
        };
        let t = std::time::Instant::now();
        drop(make(Duration::from_millis(50)));
        assert!(t.elapsed() < DROP_JOIN_TIMEOUT, "a prompt thread is joined");
        let t = std::time::Instant::now();
        drop(make(Duration::from_secs(30)));
        let waited = t.elapsed();
        assert!(
            waited >= DROP_JOIN_TIMEOUT && waited < DROP_JOIN_TIMEOUT * 2,
            "{waited:?}"
        );
    }

    #[test]
    fn multichannel_buffer_attr_is_whole_frames() {
        for ch in [6u8, 8] {
            let a = buffer_attr(48_000, ch);
            assert_eq!(a.tlength, 2880 * 4 * u32::from(ch));
        }
    }

    #[test]
    fn reconnect_backoff_grows_and_is_bounded() {
        assert_eq!(reconnect_delay(0), RECONNECT_DELAY);
        assert_eq!(reconnect_delay(1), RECONNECT_DELAY * 2);
        assert_eq!(reconnect_delay(2), RECONNECT_DELAY * 4);
        let mut prev = Duration::ZERO;
        for f in 0..100 {
            let d = reconnect_delay(f);
            assert!(d >= prev && d <= RECONNECT_MAX_DELAY);
            prev = d;
        }
        assert_eq!(reconnect_delay(u32::MAX), RECONNECT_MAX_DELAY);
    }

    #[test]
    fn latency_conversion() {
        assert_eq!(latency_secs(u64::MAX), FALLBACK_LATENCY_SECS);
        assert_eq!(latency_secs(0), 0.0);
        assert!((latency_secs(215_000) - 0.215).abs() < 1e-12);
        // Bluetooth-sized latency passes; absurd values clamp to 2 s.
        assert!((latency_secs(1_500_000) - 1.5).abs() < 1e-12);
        assert_eq!(latency_secs(60_000_000), MAX_LATENCY_SECS);
        // The rewind needs the real figure: no fallback guess.
        assert_eq!(checked_latency_secs(u64::MAX), None);
        assert_eq!(checked_latency_secs(80_000), Some(0.08));
    }

    #[test]
    fn a_pause_drops_at_most_the_stream_buffer() {
        // PulseAudio, rewinding ALSA sink: the flush reaches the sink too.
        assert!((pause_dropped_secs(0.055, 0.002) - 0.053).abs() < 1e-12);
        // PulseAudio, Bluetooth: the sink part stays and plays out.
        assert!((pause_dropped_secs(0.230, 0.180) - 0.050).abs() < 1e-12);
        // PipeWire-Pulse reads 0 after the flush (measured 237.5 -> 0 ms on
        // a speaker DSP chain): only the stream buffer was dropped.
        assert_eq!(pause_dropped_secs(0.2375, 0.0), TARGET_BUFFER_SECS);
        // Never negative, never garbage.
        assert_eq!(pause_dropped_secs(0.010, 0.040), 0.0);
        assert_eq!(pause_dropped_secs(f64::NAN, 0.0), 0.0);
        assert_eq!(pause_dropped_secs(f64::INFINITY, 0.0), 0.0);
    }

    #[test]
    fn rewind_span_is_the_dropped_time_in_whole_frames() {
        // 80 ms at 48 kHz stereo: 3840 frames, 7680 samples.
        assert_eq!(rewind_span(0.080, 48_000, 2, 20_000, 0), (7680, 7680));
        // Rounded to whole frames: 0.504 frames is one.
        assert_eq!(rewind_span(0.000_010_5, 48_000, 2, 20_000, 0), (2, 2));
        assert_eq!(rewind_span(0.000_010_5, 48_000, 6, 20_000, 0), (6, 6));
        // Never more than the history holds (whole frames of it).
        assert_eq!(rewind_span(1.0, 48_000, 2, 1001, 0), (1000, 1000));
        assert_eq!(rewind_span(1.0, 48_000, 2, 0, 0), (0, 0));
        // Pause silence at the end is dropped but not written again.
        assert_eq!(rewind_span(0.080, 48_000, 2, 20_000, 2048), (7680, 5632));
        assert_eq!(rewind_span(0.010, 48_000, 2, 20_000, 2048), (960, 0));
        // Nothing for no time, a negative difference or garbage.
        for secs in [0.0, -0.02, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(rewind_span(secs, 48_000, 2, 20_000, 0), (0, 0), "{secs}");
        }
    }

    /// Interleaved stereo frames `range`, each `(i, -i)`.
    fn frames(range: std::ops::Range<usize>) -> Vec<f32> {
        range.flat_map(|i| [i as f32, -(i as f32)]).collect()
    }

    /// Write out everything queued for replay in `chunk`-frame pieces,
    /// recording it as the output loop does.
    fn drain_replay(r: &mut Rewind, chunk: usize) -> Vec<f32> {
        let mut buf = vec![0.0; chunk * 2];
        let mut out = Vec::new();
        loop {
            let n = r.take_replay(&mut buf);
            if n == 0 {
                return out;
            }
            out.extend_from_slice(&buf[..n]);
            r.record(&buf[..n], true);
        }
    }

    #[test]
    fn a_pause_writes_what_its_flush_dropped_again_in_order() {
        // 1 kHz: one frame per millisecond.
        let mut r = Rewind::new(1000, 2);
        for chunk in frames(0..100).chunks(20) {
            r.record(chunk, true);
        }
        // The flush dropped the last 30 ms written: frames 70..100.
        assert_eq!(r.rewind(0.030, 1000), 60);
        assert_eq!(r.history.len(), 140);
        assert_eq!(drain_replay(&mut r, 16), frames(70..100));
        // Written again, they are history again, in place.
        assert_eq!(
            r.history.iter().copied().collect::<Vec<_>>(),
            frames(0..100)
        );
        // Nothing left: new audio renders next.
        assert_eq!(r.take_replay(&mut [0.0; 8]), 0);
    }

    #[test]
    fn pause_silence_is_dropped_not_replayed() {
        let mut r = Rewind::new(1000, 2);
        r.record(&frames(0..50), true);
        // The host froze the clock first: one chunk of pause silence.
        r.record(&[0.0; 20], false);
        assert_eq!(r.silent_tail, 20);
        // 20 ms dropped: 10 frames of audio, 10 of silence.
        assert_eq!(r.rewind(0.020, 1000), 20);
        assert_eq!(r.silent_tail, 0);
        assert_eq!(drain_replay(&mut r, 1024), frames(40..50));
        assert_eq!(r.history.iter().copied().collect::<Vec<_>>(), frames(0..50));
        // Live audio ends a silent tail.
        r.record(&[0.0; 4], false);
        r.record(&frames(50..52), true);
        assert_eq!(r.silent_tail, 0);
    }

    #[test]
    fn a_second_pause_mid_replay_keeps_the_order() {
        let mut r = Rewind::new(1000, 2);
        r.record(&frames(0..100), true);
        assert_eq!(r.rewind(0.030, 1000), 60);
        // Resume writes 10 of the 30 frames, then pauses again with the
        // last 5 written still unplayed.
        let mut buf = [0.0; 20];
        assert_eq!(r.take_replay(&mut buf), 20);
        r.record(&buf, true);
        assert_eq!(r.rewind(0.005, 1000), 10);
        assert_eq!(drain_replay(&mut r, 7), frames(75..100));
    }

    #[test]
    fn the_history_is_bounded_and_a_seek_clears_everything() {
        let mut r = Rewind::new(48_000, 2);
        // 150 ms at 48 kHz.
        assert_eq!(r.cap, 7200 * 2);
        for _ in 0..20 {
            r.record(&[0.5; 2048], true);
        }
        assert_eq!(r.history.len(), r.cap);
        // At most the history goes back, however much the server held.
        assert_eq!(r.rewind(1.0, 48_000), r.cap);
        assert!(r.history.is_empty());
        r.clear();
        assert_eq!(r.take_replay(&mut [0.0; 64]), 0);
        // Odd buffers take whole frames only.
        r.record(&frames(0..4), true);
        r.rewind(0.004, 1000);
        let mut odd = [0.0; 5];
        assert_eq!(r.take_replay(&mut odd), 4);
        // 8 kHz chunks are 128 ms: the history still holds two and `tlength`.
        assert_eq!(Rewind::new(8_000, 1).cap, 480 + 2 * CHUNK_FRAMES);
    }

    /// Needs a running PulseAudio / PipeWire-Pulse server:
    /// `cargo test --no-default-features audio::pulse -- --ignored`.
    #[test]
    #[ignore = "needs a PulseAudio or PipeWire-Pulse server"]
    fn live_stream_writes_flushes_pauses_and_drops() {
        let chunks = Arc::new(AtomicUsize::new(0));
        let last_latency = Arc::new(AtomicU64::new(0));
        let (c, l) = (Arc::clone(&chunks), Arc::clone(&last_latency));
        let stream = PulseStream::open(48_000, 2, move |buf, latency| {
            buf.fill(0.0);
            c.fetch_add(1, Ordering::Relaxed);
            l.store(latency.to_bits(), Ordering::Relaxed);
            true
        })
        .expect("pulse server");
        assert_eq!((stream.rate(), stream.channels()), (48_000, 2));
        std::thread::sleep(Duration::from_millis(200));
        let played = chunks.load(Ordering::Relaxed);
        // ~21 ms chunks paced by the server: a few, not thousands (no spin).
        assert!((3..=40).contains(&played), "chunks in 200 ms: {played}");
        let latency = f64::from_bits(last_latency.load(Ordering::Relaxed));
        assert!((0.0..=MAX_LATENCY_SECS).contains(&latency));
        eprintln!(
            "pulse: {played} chunks in 200 ms, latency {:.1} ms",
            latency * 1e3
        );

        stream.request_flush();
        std::thread::sleep(Duration::from_millis(50));
        stream.set_paused(true);
        std::thread::sleep(Duration::from_millis(50));
        let paused_at = chunks.load(Ordering::Relaxed);
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(
            chunks.load(Ordering::Relaxed),
            paused_at,
            "rendered while paused"
        );
        stream.set_paused(false);
        std::thread::sleep(Duration::from_millis(100));
        assert!(chunks.load(Ordering::Relaxed) > paused_at, "did not resume");

        let t = Instant::now();
        drop(stream);
        let took = t.elapsed();
        assert!(took < Duration::from_millis(200), "drop took {took:?}");
    }

    /// A server that takes everything at its own pace and holds 20 ms of it.
    mod server {
        use super::super::*;
        pub static OPENED: AtomicU64 = AtomicU64::new(0);
        pub static CLOSED: AtomicU64 = AtomicU64::new(0);
        pub static HOLDS: AtomicU64 = AtomicU64::new(0);
        pub static WRITTEN: Mutex<Vec<f32>> = Mutex::new(Vec::new());

        unsafe extern "C" fn new(
            _: *const c_char,
            _: *const c_char,
            _: c_int,
            _: *const c_char,
            _: *const c_char,
            _: *const PaSampleSpec,
            _: *const PaChannelMap,
            _: *const PaBufferAttr,
            _: *mut c_int,
        ) -> *mut PaSimple {
            OPENED.fetch_add(1, Ordering::SeqCst);
            ptr::NonNull::dangling().as_ptr()
        }
        unsafe extern "C" fn write(
            _: *mut PaSimple,
            data: *const c_void,
            bytes: usize,
            _: *mut c_int,
        ) -> c_int {
            // SAFETY: the samples of one chunk, as `Conn::write` hands them.
            let samples = unsafe { std::slice::from_raw_parts(data.cast::<f32>(), bytes / 4) };
            WRITTEN.lock().unwrap().extend_from_slice(samples);
            HOLDS.store(20_000, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(1));
            0
        }
        unsafe extern "C" fn latency(_: *mut PaSimple, _: *mut c_int) -> u64 {
            HOLDS.load(Ordering::SeqCst)
        }
        unsafe extern "C" fn flush(_: *mut PaSimple, _: *mut c_int) -> c_int {
            HOLDS.store(0, Ordering::SeqCst);
            0
        }
        unsafe extern "C" fn free(_: *mut PaSimple) {
            CLOSED.fetch_add(1, Ordering::SeqCst);
        }

        pub fn api() -> Arc<Api> {
            Arc::new(Api {
                new,
                write,
                get_latency: latency,
                flush,
                free,
                strerror: None,
                _lib: None,
            })
        }
    }

    #[test]
    fn a_long_pause_lets_the_sink_rest_and_loses_nothing() {
        let params = ConnParams {
            spec: sample_spec(48_000, 1),
            attr: buffer_attr(48_000, 1),
            map: None,
        };
        let api = server::api();
        let conn = Conn::open(&api, &params).unwrap();
        let control: Shared = Arc::new((Mutex::new(Control::default()), Condvar::new()));
        let shared = Arc::clone(&control);
        let thread = std::thread::spawn(move || {
            let (near, rest) = (AtomicU64::new(0), Duration::from_millis(40));
            let mut next = 0.0;
            output_loop(conn, &api, &params, &shared, &near, rest, |buf, _| {
                for s in buf {
                    *s = next;
                    next += 1.0;
                }
                true
            });
        });
        let until = |what: &dyn Fn() -> bool| {
            let started = Instant::now();
            while !what() {
                assert!(started.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        let pause = |paused: bool| {
            lock(&control).paused = paused;
            control.1.notify_all();
        };
        let written = || server::WRITTEN.lock().unwrap().len();
        until(&|| written() > 5000);
        pause(true);
        until(&|| server::CLOSED.load(Ordering::SeqCst) == 1);
        let heard = written();
        assert_eq!(server::OPENED.load(Ordering::SeqCst), 1);
        // It goes on with what the pause threw away.
        pause(false);
        until(&|| written() > heard + 5000);
        assert_eq!(server::OPENED.load(Ordering::SeqCst), 2);
        lock(&control).shutdown = true;
        control.1.notify_all();
        thread.join().unwrap();
        let all = server::WRITTEN.lock().unwrap();
        let dropped = 960; // 20 ms
        assert_eq!(all[heard], (heard - dropped) as f32);
        assert!(all[heard..].windows(2).all(|w| w[1] == w[0] + 1.0));
    }
}
