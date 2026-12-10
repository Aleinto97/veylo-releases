//! Android AAudio output (`libaaudio.so`, opened at run time).
//!
//! The preferred Android output from Android 8.1 (API 27) on; Android 8.0's
//! AAudio has known bugs (Oboe avoids it too), so API 26 and anything that
//! fails here fall through to [`super::opensles`]. The library is loaded
//! with `libloading` so it stays out of the binary's `NEEDED` list and the
//! crate still links against API 24 stubs; API 28 calls (`setUsage`,
//! `setContentType`) are optional.
//!
//! Same shape as the PulseAudio output: one `veylo-aaudio` thread renders
//! a fixed chunk and hands it to the blocking `AAudioStream_write`, which
//! paces the loop. Latency for lip-sync comes from `AAudioStream_getTimestamp`
//! (the frame being presented right now, on `CLOCK_MONOTONIC`) against the
//! frames written so far; while no fresh timestamp exists (start, seek,
//! resume) it is what the buffer holds plus the output latency the last
//! timestamp measured past it. Pause only pauses the stream: what it holds
//! plays on resume, so the clock carries on without a jump. A seek flushes
//! it, and a disconnected stream (headphones unplugged, a Bluetooth or HDMI
//! route change) is closed and reopened with a bounded backoff, on the
//! default device once a chosen one stays gone.

use std::ffi::{c_char, c_void, CStr};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::Duration;

use super::AudioDeviceInfo;
use crate::{PlayerError, Result};

const AAUDIO_OK: i32 = 0;
const AAUDIO_ERROR_DISCONNECTED: i32 = -899;
const AAUDIO_DIRECTION_OUTPUT: i32 = 0;
const AAUDIO_FORMAT_PCM_I16: i32 = 1;
const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
const AAUDIO_SHARING_MODE_SHARED: i32 = 1;
/// Power-saving path: the largest buffers and the fewest wakeups, the right
/// trade for media playback (latency is reported for lip-sync anyway).
const AAUDIO_PERFORMANCE_MODE_POWER_SAVING: i32 = 11;
const AAUDIO_USAGE_MEDIA: i32 = 1;
const AAUDIO_CONTENT_TYPE_MOVIE: i32 = 3;
const AAUDIO_STREAM_STATE_PAUSING: i32 = 5;
const AAUDIO_STREAM_STATE_DISCONNECTED: i32 = 13;

/// First Android release whose AAudio is used.
const MIN_SDK: i32 = 27;
/// Rendered frames per write when the burst size is unknown (~21 ms at
/// 48 kHz): half the wakeups of 512 and more slack on low-end devices.
const DEFAULT_CHUNK_FRAMES: usize = 1024;
/// Stream buffer asked for, in milliseconds (the device may grant less), when
/// the stream opened with less: a deeper buffer is never shrunk.
const BUFFER_MS: u32 = 48;
/// Nice value of the writer thread (the audio priority class).
const WRITER_NICE: i32 = -16;
/// Longest one blocking write may wait before control is re-checked.
const WRITE_TIMEOUT_NS: i64 = 100_000_000;
/// Longest wait for a requested pause to take effect.
const STATE_TIMEOUT_NS: i64 = 100_000_000;
/// Latency above this is treated as bogus and clamped.
const MAX_LATENCY_SECS: f64 = 2.0;
/// Output pipeline latency assumed past the AAudio buffer before the stream
/// reported its first timestamp.
const FALLBACK_DEVICE_LATENCY_SECS: f64 = 0.020;
/// The most output latency past the buffer that a timestamp may teach the
/// fallback (HDMI and Bluetooth routes sit well inside it).
const MAX_FALLBACK_EXTRA_SECS: f64 = 0.5;
/// First pause between reopen attempts, doubled per failure up to
/// [`REOPEN_MAX_DELAY`].
const REOPEN_DELAY: Duration = Duration::from_millis(100);
const REOPEN_MAX_DELAY: Duration = Duration::from_secs(2);
/// Failed reopen attempts on a chosen device before using the default.
const DEVICE_ATTEMPTS: u32 = 5;

#[repr(C)]
struct AAudioStreamBuilder {
    _private: [u8; 0],
}

#[repr(C)]
struct RawStream {
    _private: [u8; 0],
}

type CreateBuilderFn = unsafe extern "C" fn(*mut *mut AAudioStreamBuilder) -> i32;
type BuilderSetFn = unsafe extern "C" fn(*mut AAudioStreamBuilder, i32);
type OpenStreamFn = unsafe extern "C" fn(*mut AAudioStreamBuilder, *mut *mut RawStream) -> i32;
type BuilderDeleteFn = unsafe extern "C" fn(*mut AAudioStreamBuilder) -> i32;
type StreamResultFn = unsafe extern "C" fn(*mut RawStream) -> i32;
type StreamI64Fn = unsafe extern "C" fn(*mut RawStream) -> i64;
type SetBufferSizeFn = unsafe extern "C" fn(*mut RawStream, i32) -> i32;
type WriteFn = unsafe extern "C" fn(*mut RawStream, *const c_void, i32, i64) -> i32;
type TimestampFn = unsafe extern "C" fn(*mut RawStream, libc::clockid_t, *mut i64, *mut i64) -> i32;
type WaitStateFn = unsafe extern "C" fn(*mut RawStream, i32, *mut i32, i64) -> i32;
type ResultTextFn = unsafe extern "C" fn(i32) -> *const c_char;

/// The resolved entry points; the library stays loaded for the process.
struct Api {
    create_builder: CreateBuilderFn,
    set_direction: BuilderSetFn,
    set_sample_rate: BuilderSetFn,
    set_channel_count: BuilderSetFn,
    set_format: BuilderSetFn,
    set_sharing_mode: BuilderSetFn,
    set_performance_mode: BuilderSetFn,
    set_device_id: BuilderSetFn,
    /// API 28+.
    set_usage: Option<BuilderSetFn>,
    /// API 28+.
    set_content_type: Option<BuilderSetFn>,
    open_stream: OpenStreamFn,
    builder_delete: BuilderDeleteFn,
    request_start: StreamResultFn,
    request_pause: StreamResultFn,
    request_flush: StreamResultFn,
    request_stop: StreamResultFn,
    close: StreamResultFn,
    write: WriteFn,
    get_sample_rate: StreamResultFn,
    get_channel_count: StreamResultFn,
    get_format: StreamResultFn,
    get_frames_per_burst: StreamResultFn,
    get_buffer_size: StreamResultFn,
    set_buffer_size: Option<SetBufferSizeFn>,
    get_frames_written: StreamI64Fn,
    get_frames_read: StreamI64Fn,
    get_timestamp: TimestampFn,
    get_state: StreamResultFn,
    /// Underruns so far (diagnostics).
    get_xrun_count: Option<StreamResultFn>,
    wait_for_state_change: Option<WaitStateFn>,
    result_text: Option<ResultTextFn>,
    _lib: libloading::Library,
}

impl Api {
    fn load() -> std::result::Result<Self, String> {
        let err = |e: libloading::Error| format!("libaaudio.so: {e}");
        // SAFETY: loading a system library whose initialisers are benign;
        // every symbol is cast to its exact `<aaudio/AAudio.h>` signature.
        unsafe {
            let lib = libloading::Library::new("libaaudio.so").map_err(err)?;
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get(concat!($name, "\0").as_bytes()).map_err(err)?
                };
            }
            macro_rules! opt {
                ($name:literal) => {
                    lib.get(concat!($name, "\0").as_bytes()).ok().map(|s| *s)
                };
            }
            Ok(Self {
                create_builder: sym!("AAudio_createStreamBuilder"),
                set_direction: sym!("AAudioStreamBuilder_setDirection"),
                set_sample_rate: sym!("AAudioStreamBuilder_setSampleRate"),
                set_channel_count: sym!("AAudioStreamBuilder_setChannelCount"),
                set_format: sym!("AAudioStreamBuilder_setFormat"),
                set_sharing_mode: sym!("AAudioStreamBuilder_setSharingMode"),
                set_performance_mode: sym!("AAudioStreamBuilder_setPerformanceMode"),
                set_device_id: sym!("AAudioStreamBuilder_setDeviceId"),
                set_usage: opt!("AAudioStreamBuilder_setUsage"),
                set_content_type: opt!("AAudioStreamBuilder_setContentType"),
                open_stream: sym!("AAudioStreamBuilder_openStream"),
                builder_delete: sym!("AAudioStreamBuilder_delete"),
                request_start: sym!("AAudioStream_requestStart"),
                request_pause: sym!("AAudioStream_requestPause"),
                request_flush: sym!("AAudioStream_requestFlush"),
                request_stop: sym!("AAudioStream_requestStop"),
                close: sym!("AAudioStream_close"),
                write: sym!("AAudioStream_write"),
                get_sample_rate: sym!("AAudioStream_getSampleRate"),
                get_channel_count: sym!("AAudioStream_getChannelCount"),
                get_format: sym!("AAudioStream_getFormat"),
                get_frames_per_burst: sym!("AAudioStream_getFramesPerBurst"),
                get_buffer_size: sym!("AAudioStream_getBufferSizeInFrames"),
                set_buffer_size: opt!("AAudioStream_setBufferSizeInFrames"),
                get_frames_written: sym!("AAudioStream_getFramesWritten"),
                get_frames_read: sym!("AAudioStream_getFramesRead"),
                get_timestamp: sym!("AAudioStream_getTimestamp"),
                get_state: sym!("AAudioStream_getState"),
                get_xrun_count: opt!("AAudioStream_getXRunCount"),
                wait_for_state_change: opt!("AAudioStream_waitForStateChange"),
                result_text: opt!("AAudio_convertResultToText"),
                _lib: lib,
            })
        }
    }

    fn describe(&self, code: i32) -> String {
        if let Some(f) = self.result_text {
            // SAFETY: returns a static string or NULL.
            let s = unsafe { f(code) };
            if !s.is_null() {
                // SAFETY: non-null, NUL-terminated, static.
                return unsafe { CStr::from_ptr(s) }.to_string_lossy().into_owned();
            }
        }
        format!("error {code}")
    }
}

fn api() -> Result<&'static Api> {
    static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
    API.get_or_init(Api::load)
        .as_ref()
        .map_err(|e| PlayerError::Audio(e.clone()))
}

/// Android's API level (`ro.build.version.sdk`), 0 when unknown.
#[cfg(target_os = "android")]
pub(super) fn sdk_level() -> i32 {
    let mut value = [0 as c_char; libc::PROP_VALUE_MAX as usize];
    // SAFETY: `value` holds PROP_VALUE_MAX bytes, the most the call writes.
    let len = unsafe {
        libc::__system_property_get(c"ro.build.version.sdk".as_ptr(), value.as_mut_ptr())
    };
    if len <= 0 {
        return 0;
    }
    // SAFETY: NUL-terminated inside `value`.
    unsafe { CStr::from_ptr(value.as_ptr()) }
        .to_str()
        .ok()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

#[cfg(not(target_os = "android"))]
pub(super) fn sdk_level() -> i32 {
    0
}

// `time_t` / `c_long` are 32-bit on armeabi-v7a: the conversions only
// widen there.
#[allow(clippy::useless_conversion)]
fn monotonic_ns() -> i64 {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: valid out pointer; CLOCK_MONOTONIC always exists.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    i64::from(ts.tv_sec) * 1_000_000_000 + i64::from(ts.tv_nsec)
}

/// Seconds until a frame written now is heard: frames written but not yet
/// presented, from a presentation timestamp (`frame` was presented at
/// `time_ns`) extrapolated to `now_ns`.
fn timestamp_latency(written: i64, frame: i64, time_ns: i64, now_ns: i64, rate: u32) -> f64 {
    let rate = f64::from(rate.max(1));
    let elapsed = (now_ns - time_ns).max(0) as f64 * 1e-9;
    let presented = frame as f64 + elapsed * rate;
    ((written as f64 - presented) / rate).clamp(0.0, MAX_LATENCY_SECS)
}

/// What [`Stream::latency_secs`] is built from besides the stream's counters.
#[derive(Debug, Default, Clone, Copy)]
struct LatencyTracker {
    /// Output latency past the stream's buffer that the last valid timestamp
    /// measured: the fallback whenever no fresh timestamp exists (after a
    /// start, seek or resume), so the reported latency does not step by the
    /// difference to a fixed guess and snap the clock.
    hw_extra: Option<f64>,
    /// `CLOCK_MONOTONIC` time of the last (re)start: a timestamp older than
    /// it describes frames played before a pause or flush.
    started_ns: i64,
}

impl LatencyTracker {
    fn restarted(&mut self, now_ns: i64) {
        self.started_ns = now_ns;
    }

    /// Seconds until a frame written now is heard: `written` and `read` are
    /// the stream's frame counters, `timestamp` the presented frame and its
    /// time when `getTimestamp` answered.
    fn latency(
        &mut self,
        written: i64,
        read: i64,
        timestamp: Option<(i64, i64)>,
        now_ns: i64,
        rate: u32,
    ) -> f64 {
        let queued =
            ((written - read).max(0) as f64 / f64::from(rate.max(1))).min(MAX_LATENCY_SECS);
        let fresh = timestamp.filter(|&(_, time)| time > 0 && time >= self.started_ns);
        if let Some((frame, time)) = fresh {
            // Frames still in the buffer cannot have been heard yet.
            let latency = timestamp_latency(written, frame, time, now_ns, rate).max(queued);
            self.hw_extra = Some((latency - queued).clamp(0.0, MAX_FALLBACK_EXTRA_SECS));
            return latency;
        }
        let extra = self.hw_extra.unwrap_or(FALLBACK_DEVICE_LATENCY_SECS);
        (queued + extra).clamp(0.0, MAX_LATENCY_SECS)
    }
}

/// The buffer size to ask a stream holding `current` frames for: about
/// [`BUFFER_MS`] and at least two write chunks, but never less than it has.
/// Power-saving streams open with 100-200 ms deep buffers, and shrinking one
/// to 48 ms underruns (and snaps the clock) on TVs and slow phones. `None`
/// when the stream holds enough already.
fn buffer_request(rate: u32, chunk: usize, current: i32) -> Option<i32> {
    let want = (u64::from(rate) * u64::from(BUFFER_MS) / 1000) as usize;
    let want = i32::try_from(want.max(2 * chunk)).unwrap_or(i32::MAX);
    (want > current).then_some(want)
}

/// Frames per write: a whole number of bursts near 1024 frames.
fn chunk_frames(burst: i32) -> usize {
    match usize::try_from(burst) {
        Ok(b @ 16..=4096) => b * (DEFAULT_CHUNK_FRAMES / b).max(1),
        _ => DEFAULT_CHUNK_FRAMES,
    }
}

fn reopen_delay(failures: u32) -> Duration {
    REOPEN_DELAY
        .saturating_mul(1u32 << failures.min(16))
        .min(REOPEN_MAX_DELAY)
}

/// What a stream is opened with (and reopened with after a disconnect).
#[derive(Debug, Clone, Copy)]
struct Params {
    rate: u32,
    channels: u16,
    /// `AudioDeviceInfo.getId()`, or `None` for the default output.
    device: Option<i32>,
}

/// An open AAudio stream, stopped and closed on drop.
struct Stream {
    api: &'static Api,
    ptr: *mut RawStream,
    rate: u32,
    channels: usize,
    float: bool,
    burst: i32,
    latency: LatencyTracker,
    /// Underruns reported so far.
    xruns: i32,
}

// SAFETY: an AAudioStream may be used from any one thread at a time; it is
// opened on the caller's thread and then owned by the output thread.
unsafe impl Send for Stream {}

impl Stream {
    fn open(api: &'static Api, params: &Params, use_device: bool) -> Result<Self> {
        let mut builder: *mut AAudioStreamBuilder = std::ptr::null_mut();
        // SAFETY: valid out pointer.
        let r = unsafe { (api.create_builder)(&mut builder) };
        if r != AAUDIO_OK || builder.is_null() {
            return Err(PlayerError::Audio(format!(
                "aaudio: cannot create a stream builder: {}",
                api.describe(r)
            )));
        }
        let mut raw: *mut RawStream = std::ptr::null_mut();
        // SAFETY: live builder; every setter takes plain integers; the
        // builder is deleted once, after the stream opened (or not).
        let r = unsafe {
            (api.set_direction)(builder, AAUDIO_DIRECTION_OUTPUT);
            (api.set_sample_rate)(builder, params.rate as i32);
            (api.set_channel_count)(builder, i32::from(params.channels));
            (api.set_format)(builder, AAUDIO_FORMAT_PCM_FLOAT);
            (api.set_sharing_mode)(builder, AAUDIO_SHARING_MODE_SHARED);
            (api.set_performance_mode)(builder, AAUDIO_PERFORMANCE_MODE_POWER_SAVING);
            if let (true, Some(id)) = (use_device, params.device) {
                (api.set_device_id)(builder, id);
            }
            if let Some(f) = api.set_usage {
                f(builder, AAUDIO_USAGE_MEDIA);
            }
            if let Some(f) = api.set_content_type {
                f(builder, AAUDIO_CONTENT_TYPE_MOVIE);
            }
            let r = (api.open_stream)(builder, &mut raw);
            (api.builder_delete)(builder);
            r
        };
        if r != AAUDIO_OK || raw.is_null() {
            return Err(PlayerError::Audio(format!(
                "aaudio: cannot open {} Hz {} ch: {}",
                params.rate,
                params.channels,
                api.describe(r)
            )));
        }
        // SAFETY: `raw` is a freshly opened stream.
        let (rate, channels, format, burst) = unsafe {
            (
                (api.get_sample_rate)(raw),
                (api.get_channel_count)(raw),
                (api.get_format)(raw),
                (api.get_frames_per_burst)(raw),
            )
        };
        let mut stream = Self {
            api,
            ptr: raw,
            rate: rate.max(0) as u32,
            channels: channels.max(0) as usize,
            float: format == AAUDIO_FORMAT_PCM_FLOAT,
            burst,
            latency: LatencyTracker::default(),
            xruns: 0,
        };
        // The player renders at exactly this rate and layout.
        if stream.rate != params.rate
            || stream.channels != usize::from(params.channels)
            || !matches!(format, AAUDIO_FORMAT_PCM_FLOAT | AAUDIO_FORMAT_PCM_I16)
        {
            return Err(PlayerError::Audio(format!(
                "aaudio: opened {} Hz {} ch format {format} instead of {} Hz {} ch",
                stream.rate, stream.channels, params.rate, params.channels
            )));
        }
        stream.request_buffer_size();
        // SAFETY: live stream.
        let r = unsafe { (api.request_start)(stream.ptr) };
        if r != AAUDIO_OK {
            return Err(PlayerError::Audio(format!(
                "aaudio: cannot start: {}",
                api.describe(r)
            )));
        }
        stream.latency.restarted(monotonic_ns());
        Ok(stream)
    }

    fn chunk_frames(&self) -> usize {
        chunk_frames(self.burst)
    }

    fn start(&mut self) -> i32 {
        // SAFETY: live stream.
        let r = unsafe { (self.api.request_start)(self.ptr) };
        if r == AAUDIO_OK {
            self.latency.restarted(monotonic_ns());
        }
        r
    }

    /// Pause and wait (briefly) until paused, keeping what the stream holds:
    /// it plays on resume, so neither the audio nor the clock jumps. `false`
    /// when the pause was refused.
    fn pause(&mut self) -> bool {
        let api = self.api;
        // SAFETY: live stream; the state wait is bounded.
        unsafe {
            let r = (api.request_pause)(self.ptr);
            if r != AAUDIO_OK {
                log::debug!("aaudio: pause failed: {}", api.describe(r));
                return false;
            }
            if let Some(wait) = api.wait_for_state_change {
                let mut next = 0i32;
                wait(
                    self.ptr,
                    AAUDIO_STREAM_STATE_PAUSING,
                    &mut next,
                    STATE_TIMEOUT_NS,
                );
            }
        }
        true
    }

    /// Drop what a paused stream holds (a seek).
    fn flush(&mut self) {
        // SAFETY: live (paused) stream.
        let r = unsafe { (self.api.request_flush)(self.ptr) };
        if r != AAUDIO_OK {
            log::debug!("aaudio: flush failed: {}", self.api.describe(r));
        }
    }

    /// Logs underruns the stream reported since the last call (the first and
    /// then every power of two, so a struggling device cannot flood the log).
    fn note_xruns(&mut self) {
        let Some(get) = self.api.get_xrun_count else {
            return;
        };
        // SAFETY: live stream.
        let count = unsafe { get(self.ptr) };
        if count <= self.xruns {
            return;
        }
        let before = self.xruns;
        self.xruns = count;
        if before == 0 || (count as u32).is_power_of_two() {
            log::info!(
                "aaudio: {count} underruns so far (buffer {} frames)",
                self.buffer_frames()
            );
        } else {
            log::debug!("aaudio: {count} underruns so far");
        }
    }

    fn disconnected(&self) -> bool {
        // SAFETY: live stream.
        unsafe { (self.api.get_state)(self.ptr) == AAUDIO_STREAM_STATE_DISCONNECTED }
    }

    /// How long until a frame written now is heard. Sampled right before the
    /// chunk it is reported with is rendered: that chunk follows `written`.
    fn latency_secs(&mut self) -> f64 {
        let api = self.api;
        let (mut frame, mut time) = (0i64, 0i64);
        // SAFETY: live stream, valid out pointers.
        let (r, written, read) = unsafe {
            (
                (api.get_timestamp)(self.ptr, libc::CLOCK_MONOTONIC, &mut frame, &mut time),
                (api.get_frames_written)(self.ptr),
                (api.get_frames_read)(self.ptr),
            )
        };
        let timestamp = (r == AAUDIO_OK).then_some((frame, time));
        self.latency
            .latency(written, read, timestamp, monotonic_ns(), self.rate)
    }

    /// Write interleaved frames (blocking up to [`WRITE_TIMEOUT_NS`]):
    /// frames accepted, or the AAudio error.
    fn write(
        &mut self,
        samples: &[f32],
        scratch: &mut Vec<i16>,
    ) -> std::result::Result<usize, i32> {
        let frames = samples.len() / self.channels.max(1);
        if frames == 0 {
            return Ok(0);
        }
        let ptr: *const c_void = if self.float {
            samples.as_ptr().cast()
        } else {
            scratch.clear();
            scratch.extend(samples.iter().map(|&s| super::opensles::f32_to_i16(s)));
            scratch.as_ptr().cast()
        };
        // SAFETY: `ptr` holds `frames * channels` samples of the stream's
        // format.
        let r = unsafe { (self.api.write)(self.ptr, ptr, frames as i32, WRITE_TIMEOUT_NS) };
        if r < 0 {
            Err(r)
        } else {
            Ok(r as usize)
        }
    }

    /// Ask for about [`BUFFER_MS`] of buffer (at least two write chunks), so
    /// a scheduling hiccup on a slow device does not underrun, unless the
    /// stream already holds more (see [`buffer_request`]). The device clamps
    /// it to its capacity; failure leaves the default size.
    fn request_buffer_size(&self) {
        let Some(set) = self.api.set_buffer_size else {
            return;
        };
        let Some(want) = buffer_request(self.rate, self.chunk_frames(), self.buffer_frames())
        else {
            return;
        };
        // SAFETY: live stream; the result is the size now in effect.
        let got = unsafe { set(self.ptr, want) };
        if got < 0 {
            log::debug!("aaudio: setBufferSizeInFrames({want}) failed ({got})");
        }
    }

    fn buffer_frames(&self) -> i32 {
        // SAFETY: live stream.
        unsafe { (self.api.get_buffer_size)(self.ptr) }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: live stream, closed exactly once.
        unsafe {
            (self.api.request_stop)(self.ptr);
            (self.api.close)(self.ptr);
        }
    }
}

#[derive(Debug, Default)]
struct Control {
    paused: bool,
    flush_gen: u64,
    shutdown: bool,
}

type Shared = Arc<(Mutex<Control>, Condvar)>;

fn lock(shared: &Shared) -> MutexGuard<'_, Control> {
    shared.0.lock().unwrap_or_else(|p| p.into_inner())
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

/// A running AAudio output stream calling `render(buf, latency_secs)` for
/// each interleaved f32 chunk on its `veylo-aaudio` thread.
pub(super) struct AAudioStream {
    control: Shared,
    thread: Option<JoinHandle<()>>,
}

impl AAudioStream {
    /// Open an f32 stream of `channels` (2, 6 or 8, WAVE order) at
    /// `rate` Hz on `device` (`None`: the default output), then start
    /// calling `render`. Fails (so OpenSL ES is tried) before Android 8.1,
    /// without `libaaudio.so`, or when the device refuses the format.
    pub(super) fn open<F>(rate: u32, channels: u16, device: Option<&str>, render: F) -> Result<Self>
    where
        F: FnMut(&mut [f32], f64) + Send + 'static,
    {
        let sdk = sdk_level();
        if sdk < MIN_SDK {
            return Err(PlayerError::Audio(format!(
                "aaudio: Android API {sdk} is below {MIN_SDK}"
            )));
        }
        if channels == 0 || rate == 0 {
            return Err(PlayerError::Audio(format!(
                "aaudio: invalid format {channels} ch at {rate} Hz"
            )));
        }
        let api = api()?;
        let params = Params {
            rate,
            channels,
            device: device
                .and_then(|d| d.trim().parse::<i32>().ok())
                .filter(|&id| id > 0),
        };
        let stream = Stream::open(api, &params, true)?;
        log::info!(
            "aaudio: {rate} Hz {channels} ch {} burst {} buffer {} frames",
            if stream.float { "f32" } else { "s16" },
            stream.burst,
            stream.buffer_frames()
        );
        let control: Shared = Arc::new((Mutex::new(Control::default()), Condvar::new()));
        let thread_control = Arc::clone(&control);
        let thread = std::thread::Builder::new()
            .name("veylo-aaudio".into())
            .spawn(move || output_loop(stream, api, params, &thread_control, render))?;
        Ok(Self {
            control,
            thread: Some(thread),
        })
    }

    /// Stop / resume pulling audio (the stream is paused; what it holds plays
    /// on resume).
    pub(super) fn set_paused(&self, paused: bool) {
        lock(&self.control).paused = paused;
        self.control.1.notify_all();
    }

    /// Drop what the device still has queued (seek).
    pub(super) fn request_flush(&self) {
        let mut c = lock(&self.control);
        c.flush_gen = c.flush_gen.wrapping_add(1);
        drop(c);
        self.control.1.notify_all();
    }
}

impl Drop for AAudioStream {
    fn drop(&mut self) {
        lock(&self.control).shutdown = true;
        self.control.1.notify_all();
        if let Some(t) = self.thread.take() {
            // The thread owns the stream and closes it on the way out.
            let _ = t.join();
        }
    }
}

/// Move the calling (writer) thread to the audio priority class so a busy
/// decoder cannot starve it into underruns. Failure (no permission) is fine.
fn raise_writer_priority() {
    // SAFETY: plain syscall; `who` 0 is the calling thread on Linux/Android.
    let r = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, WRITER_NICE) };
    if r != 0 {
        log::debug!("aaudio: cannot raise the writer thread priority");
    }
}

fn output_loop<F>(
    stream: Stream,
    api: &'static Api,
    params: Params,
    control: &Shared,
    mut render: F,
) where
    F: FnMut(&mut [f32], f64),
{
    raise_writer_priority();
    let channels = usize::from(params.channels);
    let mut stream = Some(stream);
    let mut buf = vec![0.0f32; DEFAULT_CHUNK_FRAMES * channels];
    let mut scratch: Vec<i16> = Vec::new();
    let mut failures = 0u32;
    let mut last_flush_gen = 0u64;
    let mut paused_applied = false;
    // A chunk a pause interrupted: (frames written, frames in it). The rest
    // is written on resume, so a pause loses no audio; a seek drops it.
    let mut carry: Option<(usize, usize)> = None;
    loop {
        let c = lock(control);
        if c.shutdown {
            break;
        }
        if c.paused {
            if !paused_applied {
                drop(c);
                // Paused, not flushed: throwing the buffered audio away would
                // skip it on resume and step the clock forward.
                if let Some(s) = stream.as_mut() {
                    s.pause();
                }
                paused_applied = true;
                continue;
            }
            let _c = control
                .1
                .wait_while(c, |c| c.paused && !c.shutdown)
                .unwrap_or_else(|p| p.into_inner());
            continue;
        }
        let flush = c.flush_gen != last_flush_gen;
        last_flush_gen = c.flush_gen;
        drop(c);

        let Some(s) = stream.as_mut() else {
            let use_device = params.device.is_some() && failures < DEVICE_ATTEMPTS;
            match Stream::open(api, &params, use_device) {
                Ok(s) => {
                    log::info!(
                        "aaudio: reopened on {} after {failures} failed attempts",
                        if use_device {
                            "the chosen device"
                        } else {
                            "the default device"
                        }
                    );
                    stream = Some(s);
                    failures = 0;
                    paused_applied = false;
                    carry = None;
                    // What the old stream held is gone: start clean.
                    last_flush_gen = lock(control).flush_gen;
                }
                Err(e) => {
                    failures = failures.saturating_add(1);
                    if failures == 1 || failures.is_power_of_two() {
                        log::warn!("aaudio: reopen attempt {failures} failed: {e}");
                    }
                    if wait_shutdown(control, reopen_delay(failures)) {
                        break;
                    }
                }
            }
            continue;
        };
        if paused_applied || flush {
            if flush {
                // A seek: drop what the stream holds (flushing needs it
                // paused), and what was left of an interrupted chunk.
                if paused_applied || s.pause() {
                    s.flush();
                }
                carry = None;
            }
            let r = s.start();
            if r != AAUDIO_OK {
                log::warn!("aaudio: restart failed ({}); reopening", api.describe(r));
                stream = None;
                failures = 0;
                continue;
            }
            paused_applied = false;
        }
        let (mut done, frames) = match carry.take() {
            Some(rest) => rest,
            None => {
                let frames = s.chunk_frames();
                buf.resize(frames * channels, 0.0);
                let latency = s.latency_secs();
                render(&mut buf, latency);
                (0, frames)
            }
        };

        // Write the whole chunk, unless pause / seek / shutdown interrupts.
        let mut lost = false;
        while done < frames {
            match s.write(&buf[done * channels..], &mut scratch) {
                Ok(n) => done += n,
                Err(e) => {
                    if e == AAUDIO_ERROR_DISCONNECTED || s.disconnected() {
                        log::info!("aaudio: stream disconnected; reopening");
                    } else {
                        log::warn!("aaudio: write failed ({}); reopening", api.describe(e));
                    }
                    lost = true;
                    break;
                }
            }
            if done < frames {
                let c = lock(control);
                if c.shutdown || c.paused || c.flush_gen != last_flush_gen {
                    break;
                }
            }
        }
        if !lost {
            if done < frames {
                carry = Some((done, frames));
            }
            s.note_xruns();
        }
        if lost {
            // Close the broken stream before the first reopen attempt.
            stream = None;
            failures = 0;
            if wait_shutdown(control, REOPEN_DELAY) {
                break;
            }
        }
    }
}

/// Output devices as AAudio sees them. Routing by id works when the app
/// passes an `AudioDeviceInfo.getId()` as the device name; the list itself
/// needs `AudioManager.getDevices` (Java), so it is empty here and the
/// default output is offered.
pub(super) fn list_output_devices() -> Vec<AudioDeviceInfo> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn latency_from_timestamps() {
        // 48 kHz: 4800 frames written, frame 2400 presented 10 ms ago.
        let l = timestamp_latency(4800, 2400, 1_000_000_000, 1_010_000_000, 48_000);
        assert!((l - 0.040).abs() < 1e-9, "{l}");
        // Presentation ahead of what was written (stale counters): zero.
        assert_eq!(timestamp_latency(100, 2400, 0, 0, 48_000), 0.0);
        // Bogus values are clamped.
        assert_eq!(
            timestamp_latency(i64::MAX / 2, 0, 0, 0, 48_000),
            MAX_LATENCY_SECS
        );
    }

    #[test]
    fn chunks_are_whole_bursts() {
        assert_eq!(chunk_frames(192), 960);
        assert_eq!(chunk_frames(240), 960);
        assert_eq!(chunk_frames(960), 960);
        assert_eq!(chunk_frames(0), DEFAULT_CHUNK_FRAMES);
        assert_eq!(chunk_frames(-5), DEFAULT_CHUNK_FRAMES);
    }

    #[test]
    fn buffer_is_never_shrunk() {
        // 48 kHz, 1024-frame chunks: 48 ms is 2304 frames.
        assert_eq!(buffer_request(48_000, 1024, 1024), Some(2304));
        // Two chunks win over 48 ms when they are larger.
        assert_eq!(buffer_request(48_000, 2048, 1024), Some(4096));
        // A power-saving stream opened with a deep 160 ms buffer keeps it.
        assert_eq!(buffer_request(48_000, 1024, 7680), None);
        assert_eq!(buffer_request(48_000, 1024, 2304), None);
    }

    #[test]
    fn latency_fallback_remembers_the_measured_device_latency() {
        const RATE: u32 = 48_000;
        let mut t = LatencyTracker::default();
        t.restarted(1_000_000_000);
        // Before any timestamp: the buffer (4800 queued = 100 ms) plus 20 ms.
        let l = t.latency(9600, 4800, None, 1_000_000_000, RATE);
        assert!((l - 0.120).abs() < 1e-9, "{l}");
        // A timestamp: 9600 written, frame 3360 presented right now = 130 ms,
        // of which 100 ms are still queued: 30 ms past the buffer.
        let l = t.latency(9600, 4800, Some((3360, 1_100_000_000)), 1_100_000_000, RATE);
        assert!((l - 0.130).abs() < 1e-9, "{l}");
        // After a seek (restart) the stale timestamp is ignored and the
        // fallback uses the measured 30 ms, not the 20 ms guess.
        t.restarted(2_000_000_000);
        let l = t.latency(2400, 0, Some((3360, 1_100_000_000)), 2_000_000_000, RATE);
        assert!((l - (0.050 + 0.030)).abs() < 1e-9, "{l}");
        let l = t.latency(2400, 0, None, 2_000_000_000, RATE);
        assert!((l - 0.080).abs() < 1e-9, "{l}");
    }

    #[test]
    fn latency_never_reads_below_what_the_buffer_holds() {
        let mut t = LatencyTracker::default();
        // The timestamp says 10 ms, but 50 ms are still queued.
        let l = t.latency(4800, 2400, Some((4320, 5)), 5, 48_000);
        assert!((l - 0.050).abs() < 1e-9, "{l}");
        // A bogus learned extra is bounded.
        let l = t.latency(4800, 2400, Some((-1_000_000, 5)), 5, 48_000);
        assert!(l <= MAX_LATENCY_SECS, "{l}");
        let l = t.latency(4800, 2400, None, 10, 48_000);
        assert!((l - (0.050 + MAX_FALLBACK_EXTRA_SECS)).abs() < 1e-9, "{l}");
    }

    #[test]
    fn reopen_backoff_is_bounded() {
        assert_eq!(reopen_delay(0), REOPEN_DELAY);
        assert_eq!(reopen_delay(1), REOPEN_DELAY * 2);
        assert_eq!(reopen_delay(30), REOPEN_MAX_DELAY);
    }
}
