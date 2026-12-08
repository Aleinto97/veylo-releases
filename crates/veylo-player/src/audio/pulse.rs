//! PulseAudio "simple" output (`libpulse-simple.so.0`, opened at runtime).
//!
//! On Linux this is the preferred output: PipeWire serves it natively through
//! `pipewire-pulse`, which follows the default sink across hot-plugs
//! (Bluetooth headphones connecting mid-playback), reports the full sink
//! latency (A2DP included) for lip-sync, and flushes instantly on pause and
//! seek. One thread renders a fixed chunk and hands it to the blocking
//! `pa_simple_write`, which paces the loop: no busy-waiting, even when the
//! player has nothing queued and the chunk is silence.
//!
//! Stereo by default; 5.1 and 7.1 open with an explicit WAVE / SMPTE
//! channel map (`FL FR FC LFE RL RR [SL SR]`), optionally on a named sink.
//! A failed write (sink unplugged, server restarted) drops the connection
//! and reconnects with a bounded exponential backoff; a named sink that does
//! not come back gives way to the default one.
//!
//! No build-time C library: the five functions are resolved with
//! `libloading`, so a system without libpulse simply falls back to cpal.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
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
/// First pause between reconnect attempts after the server went away;
/// doubled per failed attempt up to [`RECONNECT_MAX_DELAY`].
const RECONNECT_DELAY: Duration = Duration::from_millis(100);
/// Longest pause between reconnect attempts.
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(2);
/// Failed attempts on a named sink before falling back to the default sink.
const NAMED_SINK_ATTEMPTS: u32 = 5;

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
    /// Named sink, or `None` for the default sink.
    device: Option<CString>,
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
    _lib: libloading::Library,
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
                _lib: lib,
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
    fn open(api: &Arc<Api>, params: &ConnParams, use_device: bool) -> Result<Self> {
        let mut err: c_int = 0;
        let device = match (&params.device, use_device) {
            (Some(d), true) => d.as_ptr(),
            _ => ptr::null(),
        };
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
                device,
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
        let mut err: c_int = 0;
        // SAFETY: handle is live.
        latency_secs(unsafe { (self.api.get_latency)(self.handle, &mut err) })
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
    if usec == u64::MAX {
        FALLBACK_LATENCY_SECS
    } else {
        (usec as f64 * 1e-6).clamp(0.0, MAX_LATENCY_SECS)
    }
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
    /// Connect synchronously (an error here means "use another backend"),
    /// then start the output thread calling `render(buf, latency_secs)` for
    /// each interleaved f32 chunk, where `latency_secs` is how long until the
    /// chunk's first sample is audible.
    #[allow(dead_code)]
    pub(super) fn open<F>(rate: u32, channels: u8, render: F) -> Result<Self>
    where
        F: FnMut(&mut [f32], f64) + Send + 'static,
    {
        Self::open_on(rate, channels, None, render)
    }

    /// [`open`](Self::open) with `channels` of 2, 6 (5.1) or 8 (7.1) in the
    /// WAVE order, on the sink named `device` (`None`: the default sink).
    pub(super) fn open_on<F>(
        rate: u32,
        channels: u8,
        device: Option<&str>,
        render: F,
    ) -> Result<Self>
    where
        F: FnMut(&mut [f32], f64) + Send + 'static,
    {
        let rate = rate.clamp(8_000, 192_000);
        let channels = channels.clamp(1, PA_CHANNELS_MAX as u8);
        let api = Arc::new(Api::load()?);
        let device =
            match device.filter(|d| !d.is_empty()) {
                Some(d) => Some(CString::new(d).map_err(|_| {
                    PlayerError::Audio("pulse: sink name contains a NUL byte".into())
                })?),
                None => None,
            };
        let params = ConnParams {
            spec: sample_spec(rate, channels),
            attr: buffer_attr(rate, channels),
            map: channel_map(channels),
            device,
        };
        let conn = Conn::open(&api, &params, true)?;
        let control: Shared = Arc::new((Mutex::new(Control::default()), Condvar::new()));
        let thread_control = Arc::clone(&control);
        let near_underruns = Arc::new(AtomicU64::new(0));
        let thread_near = Arc::clone(&near_underruns);
        let thread = std::thread::Builder::new()
            .name("veylo-pulse-out".into())
            .spawn(move || {
                output_loop(conn, &api, &params, &thread_control, &thread_near, render);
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

    /// Stop writing and drop what the server still holds; resume on `false`.
    pub(super) fn set_paused(&self, paused: bool) {
        lock(&self.control).paused = paused;
        self.control.1.notify_all();
    }

    /// Drop what the server still holds (seek) before the next chunk.
    pub(super) fn request_flush(&self) {
        let mut c = lock(&self.control);
        c.flush_gen = c.flush_gen.wrapping_add(1);
        drop(c);
        self.control.1.notify_all();
    }
}

impl Drop for PulseStream {
    fn drop(&mut self) {
        lock(&self.control).shutdown = true;
        self.control.1.notify_all();
        if let Some(t) = self.thread.take() {
            // The thread owns the connection and frees it on the way out.
            let _ = t.join();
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
    mut render: F,
) where
    F: FnMut(&mut [f32], f64),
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
                    conn.flush();
                }
                flushed_for_pause = true;
                continue;
            }
            let _c = control
                .1
                .wait_while(c, |c| c.paused && !c.shutdown)
                .unwrap_or_else(|p| p.into_inner());
            continue;
        }
        flushed_for_pause = false;
        let flush = c.flush_gen != last_flush_gen;
        last_flush_gen = c.flush_gen;
        drop(c);

        let Some(stream) = conn.as_mut() else {
            // Reconnect after a failure with a growing (bounded) backoff,
            // until shutdown. A named sink that stays gone (USB headset
            // unplugged) gives way to the default sink.
            let use_device = params.device.is_some() && failures < NAMED_SINK_ATTEMPTS;
            match Conn::open(api, params, use_device) {
                Ok(c) => {
                    let sink = if use_device {
                        "the chosen sink"
                    } else {
                        "the default sink"
                    };
                    log::info!("audio output: pulse reconnected to {sink} after {failures} failed attempts");
                    conn = Some(c);
                    failures = 0;
                    writes = 0;
                    // What the old connection held is gone: start clean.
                    last_flush_gen = lock(control).flush_gen;
                }
                Err(e) => {
                    failures = failures.saturating_add(1);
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
        }
        let latency = stream.latency_secs();
        if writes >= warm_after && latency < chunk_secs {
            near_underruns.fetch_add(1, Ordering::Relaxed);
        }
        writes = writes.saturating_add(1);
        render(&mut buf, latency);
        if let Err(e) = stream.write(&buf) {
            log::warn!("audio output: pulse write failed ({e}); reconnecting");
            // Free the broken connection before the first reconnect attempt.
            conn = None;
            failures = 0;
            if wait_shutdown(control, RECONNECT_DELAY) {
                break;
            }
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
            let want: Vec<i32> = layout(usize::from(ch)).into_iter().map(to_pa).collect();
            assert_eq!(&channel_map(ch).unwrap().map[..usize::from(ch)], &want[..]);
        }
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
}
