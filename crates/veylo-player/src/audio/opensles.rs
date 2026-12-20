//! Android OpenSL ES output (`libOpenSLES.so`, opened at run time).
//!
//! The fallback for Android 8.0 (API 26), where AAudio is avoided, and for
//! any device whose AAudio refuses to open. The library is loaded with
//! `libloading`, so it is not in the binary's `NEEDED` list; the interface
//! IDs (`SL_IID_*`) are exported *variables* of type `SLInterfaceID` (a
//! pointer), so `dlsym` yields a pointer to one and it is read once.
//!
//! One process-wide engine and output mix (Android allows a single engine)
//! feed an audio player with an `SLAndroidSimpleBufferQueue` of
//! [`NUM_BUFFERS`] 16-bit PCM buffers, the format every Android release
//! takes. The queue's completion callback only signals a condvar: the
//! `veylo-opensles` thread renders f32 through `render`, converts to s16
//! and enqueues, so no player code runs on OpenSL's own thread. Pause only
//! pauses the player: what it holds plays on resume, so the clock carries on
//! without a jump. A seek stops and clears the queue; a player whose
//! callbacks stop arriving (audio server restart) is rebuilt. The play
//! position is read in whole milliseconds, so the latency past the queue is
//! median-filtered before it reaches the clock.

use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::{PlayerError, Result};

type SLresult = u32;
type SLuint32 = u32;
type SLboolean = u32;

const SL_RESULT_SUCCESS: SLresult = 0;
const SL_BOOLEAN_FALSE: SLboolean = 0;
const SL_BOOLEAN_TRUE: SLboolean = 1;
const SL_DATALOCATOR_OUTPUTMIX: SLuint32 = 0x0000_0004;
const SL_DATALOCATOR_BUFFERQUEUE: SLuint32 = 0x0000_0006;
const SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE: SLuint32 = 0x8000_07BD;
const SL_DATAFORMAT_PCM: SLuint32 = 0x0000_0002;
const SL_PCMSAMPLEFORMAT_FIXED_16: SLuint32 = 16;
const SL_BYTEORDER_LITTLEENDIAN: SLuint32 = 2;
const SL_PLAYSTATE_STOPPED: SLuint32 = 1;
const SL_PLAYSTATE_PAUSED: SLuint32 = 2;
const SL_PLAYSTATE_PLAYING: SLuint32 = 3;

const SL_SPEAKER_FRONT_LEFT: SLuint32 = 0x0000_0001;
const SL_SPEAKER_FRONT_RIGHT: SLuint32 = 0x0000_0002;
const SL_SPEAKER_FRONT_CENTER: SLuint32 = 0x0000_0004;
const SL_SPEAKER_LOW_FREQUENCY: SLuint32 = 0x0000_0008;
const SL_SPEAKER_BACK_LEFT: SLuint32 = 0x0000_0010;
const SL_SPEAKER_BACK_RIGHT: SLuint32 = 0x0000_0020;
const SL_SPEAKER_SIDE_LEFT: SLuint32 = 0x0000_0200;
const SL_SPEAKER_SIDE_RIGHT: SLuint32 = 0x0000_0400;

/// Buffers queued at once.
const NUM_BUFFERS: usize = 3;
/// Each buffer holds this long.
const BUFFER_SECS: f64 = 0.020;
/// Callbacks stopped arriving for this long while playing: rebuild.
const STALL_TIMEOUT: Duration = Duration::from_secs(2);
/// Longest wait for a free buffer before control is re-checked.
const WAIT_SLICE: Duration = Duration::from_millis(200);
/// Latency above this is treated as bogus and clamped.
const MAX_LATENCY_SECS: f64 = 2.0;
/// Output pipeline (AudioTrack and mixer) latency assumed past the queue
/// before the play position was ever readable.
const FALLBACK_DEVICE_LATENCY_SECS: f64 = 0.040;
/// Latency samples past the queue whose median is reported: the play
/// position moves in whole milliseconds and in mixer-period steps, and the
/// raw reading would swing across the clock's 15 ms snap threshold.
const LATENCY_MEDIAN_WINDOW: usize = 8;
/// The most latency past the queue a position reading may report.
const MAX_PIPELINE_SECS: f64 = 0.5;
const REBUILD_DELAY: Duration = Duration::from_millis(100);
const REBUILD_MAX_DELAY: Duration = Duration::from_secs(2);

/// `SLInterfaceID`: a pointer to a 16-byte GUID.
type SLInterfaceID = *const c_void;

/// `SLObjectItf`: a pointer to a pointer to the vtable.
type SLObjectItf = *const *const SLObjectItfVtbl;

#[repr(C)]
struct SLObjectItfVtbl {
    realize: unsafe extern "C" fn(SLObjectItf, SLboolean) -> SLresult,
    resume: unsafe extern "C" fn(SLObjectItf, SLboolean) -> SLresult,
    get_state: unsafe extern "C" fn(SLObjectItf, *mut SLuint32) -> SLresult,
    get_interface: unsafe extern "C" fn(SLObjectItf, SLInterfaceID, *mut c_void) -> SLresult,
    register_callback: *const c_void,
    abort_async_operation: unsafe extern "C" fn(SLObjectItf),
    destroy: unsafe extern "C" fn(SLObjectItf),
    set_priority: *const c_void,
    get_priority: *const c_void,
    set_loss_of_control_interfaces: *const c_void,
}

type SLEngineItf = *const *const SLEngineItfVtbl;

#[repr(C)]
struct SLEngineItfVtbl {
    create_led_device: *const c_void,
    create_vibra_device: *const c_void,
    create_audio_player: unsafe extern "C" fn(
        SLEngineItf,
        *mut SLObjectItf,
        *mut SLDataSource,
        *mut SLDataSink,
        SLuint32,
        *const SLInterfaceID,
        *const SLboolean,
    ) -> SLresult,
    create_audio_recorder: *const c_void,
    create_midi_player: *const c_void,
    create_listener: *const c_void,
    create_3d_group: *const c_void,
    create_output_mix: unsafe extern "C" fn(
        SLEngineItf,
        *mut SLObjectItf,
        SLuint32,
        *const SLInterfaceID,
        *const SLboolean,
    ) -> SLresult,
    // Later entries are not used.
}

type SLPlayItf = *const *const SLPlayItfVtbl;

#[repr(C)]
struct SLPlayItfVtbl {
    set_play_state: unsafe extern "C" fn(SLPlayItf, SLuint32) -> SLresult,
    get_play_state: unsafe extern "C" fn(SLPlayItf, *mut SLuint32) -> SLresult,
    get_duration: unsafe extern "C" fn(SLPlayItf, *mut SLuint32) -> SLresult,
    get_position: unsafe extern "C" fn(SLPlayItf, *mut SLuint32) -> SLresult,
    // Later entries are not used.
}

type SLBufferQueueItf = *const *const SLBufferQueueItfVtbl;
type BufferQueueCallback = unsafe extern "C" fn(SLBufferQueueItf, *mut c_void);

/// `SLAndroidSimpleBufferQueueState` (same layout as `SLBufferQueueState`).
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct SLBufferQueueState {
    /// Buffers queued, the one playing included.
    count: SLuint32,
    index: SLuint32,
}

/// `SLAndroidSimpleBufferQueueItf_` (same layout as `SLBufferQueueItf_`).
#[repr(C)]
struct SLBufferQueueItfVtbl {
    enqueue: unsafe extern "C" fn(SLBufferQueueItf, *const c_void, SLuint32) -> SLresult,
    clear: unsafe extern "C" fn(SLBufferQueueItf) -> SLresult,
    get_state: unsafe extern "C" fn(SLBufferQueueItf, *mut SLBufferQueueState) -> SLresult,
    register_callback:
        unsafe extern "C" fn(SLBufferQueueItf, BufferQueueCallback, *mut c_void) -> SLresult,
}

#[repr(C)]
struct SLDataLocatorBufferQueue {
    locator_type: SLuint32,
    num_buffers: SLuint32,
}

#[repr(C)]
struct SLDataFormatPcm {
    format_type: SLuint32,
    num_channels: SLuint32,
    /// Milliherz.
    samples_per_sec: SLuint32,
    bits_per_sample: SLuint32,
    container_size: SLuint32,
    channel_mask: SLuint32,
    endianness: SLuint32,
}

#[repr(C)]
struct SLDataLocatorOutputMix {
    locator_type: SLuint32,
    output_mix: SLObjectItf,
}

#[repr(C)]
struct SLDataSource {
    locator: *mut c_void,
    format: *mut c_void,
}

#[repr(C)]
struct SLDataSink {
    locator: *mut c_void,
    format: *mut c_void,
}

type CreateEngineFn = unsafe extern "C" fn(
    *mut SLObjectItf,
    SLuint32,
    *const c_void,
    SLuint32,
    *const SLInterfaceID,
    *const SLboolean,
) -> SLresult;

/// The resolved entry point and interface IDs; the library stays loaded.
struct Api {
    create_engine: CreateEngineFn,
    iid_engine: SLInterfaceID,
    iid_play: SLInterfaceID,
    /// `SL_IID_ANDROIDSIMPLEBUFFERQUEUE`, else `SL_IID_BUFFERQUEUE`.
    iid_buffer_queue: SLInterfaceID,
    buffer_queue_locator: SLuint32,
    _lib: libloading::Library,
}

// SAFETY: the IDs point at immutable data inside the loaded library.
unsafe impl Send for Api {}
// SAFETY: as above; nothing in `Api` is mutated after loading.
unsafe impl Sync for Api {}

impl Api {
    fn load() -> std::result::Result<Self, String> {
        let err = |e: libloading::Error| format!("libOpenSLES.so: {e}");
        // SAFETY: loading a system library; `slCreateEngine` is cast to its
        // `<SLES/OpenSLES.h>` signature, and each `SL_IID_*` symbol is the
        // address of an `SLInterfaceID` variable, read once.
        unsafe {
            let lib = libloading::Library::new("libOpenSLES.so").map_err(err)?;
            let create_engine = *lib
                .get::<CreateEngineFn>(b"slCreateEngine\0")
                .map_err(err)?;
            let iid = |name: &[u8]| -> std::result::Result<SLInterfaceID, String> {
                let sym = lib.get::<*const SLInterfaceID>(name).map_err(err)?;
                let var: *const SLInterfaceID = *sym;
                if var.is_null() || (*var).is_null() {
                    return Err(format!(
                        "libOpenSLES.so: {} is null",
                        String::from_utf8_lossy(&name[..name.len() - 1])
                    ));
                }
                Ok(*var)
            };
            let iid_engine = iid(b"SL_IID_ENGINE\0")?;
            let iid_play = iid(b"SL_IID_PLAY\0")?;
            let (iid_buffer_queue, buffer_queue_locator) =
                match iid(b"SL_IID_ANDROIDSIMPLEBUFFERQUEUE\0") {
                    Ok(id) => (id, SL_DATALOCATOR_ANDROIDSIMPLEBUFFERQUEUE),
                    Err(_) => (iid(b"SL_IID_BUFFERQUEUE\0")?, SL_DATALOCATOR_BUFFERQUEUE),
                };
            Ok(Self {
                create_engine,
                iid_engine,
                iid_play,
                iid_buffer_queue,
                buffer_queue_locator,
                _lib: lib,
            })
        }
    }
}

fn sl_err(what: &str, r: SLresult) -> PlayerError {
    PlayerError::Audio(format!("opensles: {what} failed (SLresult {r})"))
}

/// The process-wide engine and output mix, never destroyed (Android
/// allows one engine per process; it is cheap to keep).
struct Engine {
    api: Api,
    engine: SLEngineItf,
    mix: SLObjectItf,
}

// SAFETY: Android's OpenSL ES engine is thread-safe (the default
// SL_ENGINEOPTION_THREADSAFE); the handles are never freed.
unsafe impl Send for Engine {}
// SAFETY: as above.
unsafe impl Sync for Engine {}

impl Engine {
    fn create() -> std::result::Result<Self, String> {
        let api = Api::load()?;
        // SAFETY: OpenSL ES calls with valid out pointers; each object is
        // realized before its interfaces are fetched.
        unsafe {
            let mut obj: SLObjectItf = std::ptr::null();
            let r = (api.create_engine)(
                &mut obj,
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                std::ptr::null(),
            );
            if r != SL_RESULT_SUCCESS || obj.is_null() {
                return Err(format!("slCreateEngine failed (SLresult {r})"));
            }
            let r = ((**obj).realize)(obj, SL_BOOLEAN_FALSE);
            if r != SL_RESULT_SUCCESS {
                ((**obj).destroy)(obj);
                return Err(format!("engine Realize failed (SLresult {r})"));
            }
            let mut engine: SLEngineItf = std::ptr::null();
            let r = ((**obj).get_interface)(
                obj,
                api.iid_engine,
                (&mut engine as *mut SLEngineItf).cast(),
            );
            if r != SL_RESULT_SUCCESS || engine.is_null() {
                ((**obj).destroy)(obj);
                return Err(format!("SL_IID_ENGINE failed (SLresult {r})"));
            }
            let mut mix: SLObjectItf = std::ptr::null();
            let r = ((**engine).create_output_mix)(
                engine,
                &mut mix,
                0,
                std::ptr::null(),
                std::ptr::null(),
            );
            if r != SL_RESULT_SUCCESS || mix.is_null() {
                ((**obj).destroy)(obj);
                return Err(format!("CreateOutputMix failed (SLresult {r})"));
            }
            let r = ((**mix).realize)(mix, SL_BOOLEAN_FALSE);
            if r != SL_RESULT_SUCCESS {
                ((**mix).destroy)(mix);
                ((**obj).destroy)(obj);
                return Err(format!("output mix Realize failed (SLresult {r})"));
            }
            Ok(Self { api, engine, mix })
        }
    }
}

fn engine() -> Result<&'static Engine> {
    static ENGINE: OnceLock<std::result::Result<Engine, String>> = OnceLock::new();
    ENGINE
        .get_or_init(Engine::create)
        .as_ref()
        .map_err(|e| PlayerError::Audio(format!("opensles: {e}")))
}

/// f32 in -1..=1 to s16, clamped and rounded.
pub(super) fn f32_to_i16(s: f32) -> i16 {
    if s.is_nan() {
        return 0;
    }
    (s.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

/// `SL_SPEAKER_*` mask for the WAVE channel order the player renders.
fn channel_mask(channels: u16) -> Option<SLuint32> {
    let front = SL_SPEAKER_FRONT_LEFT | SL_SPEAKER_FRONT_RIGHT;
    let five_one = front
        | SL_SPEAKER_FRONT_CENTER
        | SL_SPEAKER_LOW_FREQUENCY
        | SL_SPEAKER_BACK_LEFT
        | SL_SPEAKER_BACK_RIGHT;
    match channels {
        1 => Some(SL_SPEAKER_FRONT_CENTER),
        2 => Some(front),
        6 => Some(five_one),
        8 => Some(five_one | SL_SPEAKER_SIDE_LEFT | SL_SPEAKER_SIDE_RIGHT),
        _ => None,
    }
}

/// Frames per buffer: [`BUFFER_SECS`] at `rate`, a multiple of 16.
fn buffer_frames(rate: u32) -> usize {
    let frames = (f64::from(rate) * BUFFER_SECS).round() as usize;
    frames.div_ceil(16).max(1) * 16
}

/// The latency past the buffer queue (AudioTrack, mixer and device), as the
/// median of the last [`LATENCY_MEDIAN_WINDOW`] position readings.
#[derive(Debug, Default, Clone)]
struct LatencyFilter {
    samples: [f64; LATENCY_MEDIAN_WINDOW],
    len: usize,
    next: usize,
    /// The last filtered value: used while no position is readable (after
    /// a start or seek) instead of a fixed guess, so the reported latency
    /// does not step and snap the clock.
    last: Option<f64>,
}

impl LatencyFilter {
    /// Adds a reading; returns the median of the window.
    fn push(&mut self, pipeline: f64) -> f64 {
        self.samples[self.next] = pipeline;
        self.next = (self.next + 1) % LATENCY_MEDIAN_WINDOW;
        self.len = (self.len + 1).min(LATENCY_MEDIAN_WINDOW);
        let mut sorted = self.samples;
        let window = &mut sorted[..self.len];
        window.sort_unstable_by(f64::total_cmp);
        let mid = self.len / 2;
        let median = if self.len.is_multiple_of(2) {
            (window[mid - 1] + window[mid]) / 2.0
        } else {
            window[mid]
        };
        self.last = Some(median);
        median
    }

    /// The pipeline latency to assume without a reading.
    fn fallback(&self) -> f64 {
        self.last.unwrap_or(FALLBACK_DEVICE_LATENCY_SECS)
    }

    /// The pipeline restarted empty (a seek) or was rebuilt: old readings
    /// no longer describe it, but the last value stays the fallback.
    fn restart(&mut self) {
        self.len = 0;
        self.next = 0;
    }
}

/// Seconds until a frame enqueued now is heard: the queued buffers plus the
/// pipeline past them, which is frames enqueued since the player (re)started
/// minus the frames its play position says it played (median-filtered by
/// `filter`), or, without a usable position, the last filtered value.
fn queue_latency(
    enqueued: u64,
    played: Option<u64>,
    queued_buffers: usize,
    frames: usize,
    rate: u32,
    filter: &mut LatencyFilter,
) -> f64 {
    let rate = f64::from(rate.max(1));
    let queued = (queued_buffers * frames) as f64 / rate;
    let buffer = frames as f64 / rate;
    let pipeline = match played {
        Some(p) if p <= enqueued => {
            let l = (enqueued - p) as f64 / rate;
            // A position far off the queue (reset late, stale) is ignored.
            (l + buffer >= queued && l <= queued + MAX_PIPELINE_SECS)
                .then(|| filter.push((l - queued).clamp(-buffer, MAX_PIPELINE_SECS)))
        }
        _ => None,
    };
    let pipeline = pipeline.unwrap_or_else(|| filter.fallback());
    (queued + pipeline).clamp(0.0, MAX_LATENCY_SECS)
}

#[derive(Debug, Default)]
struct Control {
    paused: bool,
    flush_gen: u64,
    shutdown: bool,
    /// Buffers OpenSL has finished with (free to fill).
    free: usize,
    /// Completion callbacks so far.
    callbacks: u64,
}

type Shared = Arc<(Mutex<Control>, Condvar)>;

fn lock(shared: &(Mutex<Control>, Condvar)) -> MutexGuard<'_, Control> {
    shared.0.lock().unwrap_or_else(|p| p.into_inner())
}

/// Buffer-queue completion: one more free buffer. Runs on OpenSL's thread.
unsafe extern "C" fn on_buffer_done(_bq: SLBufferQueueItf, ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    // SAFETY: `ctx` is the `Arc` payload the player was registered with;
    // the player (and its callbacks) is destroyed before that `Arc` is.
    let shared = unsafe { &*(ctx as *const (Mutex<Control>, Condvar)) };
    let mut c = lock(shared);
    c.free = (c.free + 1).min(NUM_BUFFERS);
    c.callbacks = c.callbacks.wrapping_add(1);
    drop(c);
    shared.1.notify_all();
}

/// One OpenSL ES audio player with its buffers, destroyed on drop.
struct Player {
    object: SLObjectItf,
    play: SLPlayItf,
    queue: SLBufferQueueItf,
    /// Keeps the callback context alive while the player exists.
    ctx: *const (Mutex<Control>, Condvar),
    /// s16 buffers; one is only rewritten after OpenSL returned it.
    buffers: Vec<Vec<i16>>,
    next: usize,
    frames: usize,
    rate: u32,
    /// Frames enqueued since the last (re)start.
    enqueued: u64,
    /// Play position (ms) when the count restarted, once read.
    position_base: Option<u32>,
    /// Stopped and cleared (not paused): playing on needs a restart.
    cleared: bool,
}

// SAFETY: OpenSL ES objects may be used from any thread (thread-safe
// engine); the player is created on the caller's thread and then owned by
// the output thread.
unsafe impl Send for Player {}

impl Player {
    fn create(eng: &'static Engine, rate: u32, channels: u16, shared: &Shared) -> Result<Self> {
        let mask = channel_mask(channels).ok_or_else(|| {
            PlayerError::Audio(format!("opensles: {channels} channels unsupported"))
        })?;
        let api = &eng.api;
        let mut locator = SLDataLocatorBufferQueue {
            locator_type: api.buffer_queue_locator,
            num_buffers: NUM_BUFFERS as SLuint32,
        };
        let mut pcm = SLDataFormatPcm {
            format_type: SL_DATAFORMAT_PCM,
            num_channels: SLuint32::from(channels),
            samples_per_sec: rate.saturating_mul(1000),
            bits_per_sample: SL_PCMSAMPLEFORMAT_FIXED_16,
            container_size: SL_PCMSAMPLEFORMAT_FIXED_16,
            channel_mask: mask,
            endianness: SL_BYTEORDER_LITTLEENDIAN,
        };
        let mut source = SLDataSource {
            locator: (&mut locator as *mut SLDataLocatorBufferQueue).cast(),
            format: (&mut pcm as *mut SLDataFormatPcm).cast(),
        };
        let mut out = SLDataLocatorOutputMix {
            locator_type: SL_DATALOCATOR_OUTPUTMIX,
            output_mix: eng.mix,
        };
        let mut sink = SLDataSink {
            locator: (&mut out as *mut SLDataLocatorOutputMix).cast(),
            format: std::ptr::null_mut(),
        };
        let ids = [api.iid_buffer_queue];
        let required = [SL_BOOLEAN_TRUE];
        let frames = buffer_frames(rate);
        let ctx = Arc::into_raw(Arc::clone(shared));
        // SAFETY: OpenSL ES calls on the live engine with valid pointers
        // (the descriptors outlive CreateAudioPlayer, which copies them).
        // On any failure the object is destroyed and the context released.
        unsafe {
            let mut object: SLObjectItf = std::ptr::null();
            let fail = |object: SLObjectItf, e: PlayerError| {
                if !object.is_null() {
                    ((**object).destroy)(object);
                }
                drop(Arc::from_raw(ctx));
                Err(e)
            };
            let r = ((**eng.engine).create_audio_player)(
                eng.engine,
                &mut object,
                &mut source,
                &mut sink,
                1,
                ids.as_ptr(),
                required.as_ptr(),
            );
            if r != SL_RESULT_SUCCESS || object.is_null() {
                return fail(
                    std::ptr::null(),
                    PlayerError::Audio(format!(
                        "opensles: cannot create a {} Hz {channels} ch player (SLresult {r})",
                        rate
                    )),
                );
            }
            let r = ((**object).realize)(object, SL_BOOLEAN_FALSE);
            if r != SL_RESULT_SUCCESS {
                return fail(object, sl_err("player Realize", r));
            }
            let mut play: SLPlayItf = std::ptr::null();
            let r = ((**object).get_interface)(
                object,
                api.iid_play,
                (&mut play as *mut SLPlayItf).cast(),
            );
            if r != SL_RESULT_SUCCESS || play.is_null() {
                return fail(object, sl_err("SL_IID_PLAY", r));
            }
            let mut queue: SLBufferQueueItf = std::ptr::null();
            let r = ((**object).get_interface)(
                object,
                api.iid_buffer_queue,
                (&mut queue as *mut SLBufferQueueItf).cast(),
            );
            if r != SL_RESULT_SUCCESS || queue.is_null() {
                return fail(object, sl_err("buffer queue interface", r));
            }
            let r = ((**queue).register_callback)(queue, on_buffer_done, ctx as *mut c_void);
            if r != SL_RESULT_SUCCESS {
                return fail(object, sl_err("RegisterCallback", r));
            }
            let mut player = Self {
                object,
                play,
                queue,
                ctx,
                buffers: vec![vec![0i16; frames * usize::from(channels)]; NUM_BUFFERS],
                next: 0,
                frames,
                rate,
                enqueued: 0,
                position_base: None,
                cleared: true,
            };
            player.restart(shared)?;
            Ok(player)
        }
    }

    fn set_state(&self, state: SLuint32) -> SLresult {
        // SAFETY: live play interface.
        unsafe { ((**self.play).set_play_state)(self.play, state) }
    }

    /// Buffers OpenSL holds right now (queued or playing), if it says.
    fn queued(&self) -> Option<usize> {
        let mut state = SLBufferQueueState::default();
        // SAFETY: live buffer queue, valid out pointer.
        let r = unsafe { ((**self.queue).get_state)(self.queue, &mut state) };
        (r == SL_RESULT_SUCCESS).then_some(state.count as usize)
    }

    /// Set the free-buffer count from the real queue state. A completion
    /// callback racing a clear (or arriving for a buffer the clear already
    /// returned) would otherwise count a buffer twice, and the next enqueue
    /// would overwrite one OpenSL is still reading. Skipped when a callback
    /// lands while the state is read (the next call catches up); never
    /// called with the control lock held (OpenSL's callback takes it).
    fn sync_free(&self, shared: &Shared) {
        let before = lock(shared).callbacks;
        if let Some(q) = self.queued() {
            let mut c = lock(shared);
            if c.callbacks == before {
                c.free = NUM_BUFFERS.saturating_sub(q);
            }
        }
    }

    /// Stop and drop everything queued; every buffer is free again.
    fn stop_and_clear(&mut self, shared: &Shared) {
        self.set_state(SL_PLAYSTATE_STOPPED);
        // SAFETY: live buffer queue.
        unsafe { ((**self.queue).clear)(self.queue) };
        lock(shared).free = NUM_BUFFERS;
        self.sync_free(shared);
        self.enqueued = 0;
        self.position_base = None;
        self.cleared = true;
    }

    /// Pause, keeping the queue and the play position: what is queued plays
    /// on [`Player::resume`]. A player that refuses to pause is stopped and
    /// cleared instead (the old behaviour), and restarts on resume.
    fn pause(&mut self, shared: &Shared) {
        let r = self.set_state(SL_PLAYSTATE_PAUSED);
        if r != SL_RESULT_SUCCESS {
            log::debug!("opensles: SetPlayState(PAUSED) failed (SLresult {r}); clearing instead");
            self.stop_and_clear(shared);
        }
    }

    /// Play on from a pause (or from an empty queue after a clear).
    fn resume(&mut self, shared: &Shared) -> Result<()> {
        if self.cleared {
            return self.restart(shared);
        }
        let r = self.set_state(SL_PLAYSTATE_PLAYING);
        if r != SL_RESULT_SUCCESS {
            return Err(sl_err("SetPlayState(PLAYING)", r));
        }
        Ok(())
    }

    /// Clear, then play from an empty queue.
    fn restart(&mut self, shared: &Shared) -> Result<()> {
        self.stop_and_clear(shared);
        let r = self.set_state(SL_PLAYSTATE_PLAYING);
        if r != SL_RESULT_SUCCESS {
            return Err(sl_err("SetPlayState(PLAYING)", r));
        }
        self.cleared = false;
        Ok(())
    }

    fn position_ms(&self) -> Option<u32> {
        let mut ms: SLuint32 = 0;
        // SAFETY: live play interface, valid out pointer.
        let r = unsafe { ((**self.play).get_position)(self.play, &mut ms) };
        (r == SL_RESULT_SUCCESS).then_some(ms)
    }

    fn latency_secs(&mut self, free: usize, filter: &mut LatencyFilter) -> f64 {
        let played = self.position_ms().map(|ms| {
            let base = *self.position_base.get_or_insert(ms);
            if ms < base {
                // The position restarted from zero after the stop.
                self.position_base = Some(0);
            }
            let ms = ms.saturating_sub(self.position_base.unwrap_or(0));
            u64::from(ms) * u64::from(self.rate) / 1000
        });
        queue_latency(
            self.enqueued,
            played,
            NUM_BUFFERS.saturating_sub(free + 1),
            self.frames,
            self.rate,
            filter,
        )
    }

    /// Convert `samples` into the next buffer and enqueue it.
    fn enqueue(&mut self, samples: &[f32]) -> SLresult {
        let buf = &mut self.buffers[self.next];
        for (o, &s) in buf.iter_mut().zip(samples) {
            *o = f32_to_i16(s);
        }
        // SAFETY: the buffer stays alive and untouched until OpenSL hands it
        // back (it is only reused NUM_BUFFERS enqueues later, after a
        // completion callback freed a slot).
        let r = unsafe {
            ((**self.queue).enqueue)(
                self.queue,
                buf.as_ptr().cast(),
                std::mem::size_of_val(buf.as_slice()) as SLuint32,
            )
        };
        if r == SL_RESULT_SUCCESS {
            self.next = (self.next + 1) % NUM_BUFFERS;
            self.enqueued += self.frames as u64;
        }
        r
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        // SAFETY: Destroy stops playback and waits for callbacks in flight;
        // only then is the callback context released.
        unsafe {
            ((**self.object).destroy)(self.object);
            drop(Arc::from_raw(self.ctx));
        }
    }
}

/// A running OpenSL ES output stream calling `render(buf, latency_secs)`
/// for each interleaved f32 chunk on its `veylo-opensles` thread.
pub(super) struct OpenSlStream {
    shared: Shared,
    thread: Option<JoinHandle<()>>,
}

impl OpenSlStream {
    /// Open an f32 stream of `channels` (2, 6 or 8, WAVE order) at
    /// `rate` Hz, then start calling `render`. OpenSL ES routes to the
    /// default output: `device` is ignored.
    pub(super) fn open<F>(rate: u32, channels: u16, device: Option<&str>, render: F) -> Result<Self>
    where
        F: FnMut(&mut [f32], f64) + Send + 'static,
    {
        if device.is_some() {
            log::info!("opensles: device routing is not available; using the default output");
        }
        if rate == 0 || channels == 0 {
            return Err(PlayerError::Audio(format!(
                "opensles: invalid format {channels} ch at {rate} Hz"
            )));
        }
        let eng = engine()?;
        let shared: Shared = Arc::new((Mutex::new(Control::default()), Condvar::new()));
        let player = Player::create(eng, rate, channels, &shared)?;
        log::info!(
            "opensles: {rate} Hz {channels} ch s16, {NUM_BUFFERS} x {} frames",
            player.frames
        );
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("veylo-opensles".into())
            .spawn(move || output_loop(player, eng, rate, channels, &thread_shared, render))?;
        Ok(Self {
            shared,
            thread: Some(thread),
        })
    }

    /// Stop / resume pulling audio (the player is paused; what it holds
    /// plays on resume).
    pub(super) fn set_paused(&self, paused: bool) {
        lock(&self.shared).paused = paused;
        self.shared.1.notify_all();
    }

    /// Drop what the device still has queued (seek).
    pub(super) fn request_flush(&self) {
        let mut c = lock(&self.shared);
        c.flush_gen = c.flush_gen.wrapping_add(1);
        drop(c);
        self.shared.1.notify_all();
    }
}

impl Drop for OpenSlStream {
    fn drop(&mut self) {
        lock(&self.shared).shutdown = true;
        self.shared.1.notify_all();
        if let Some(t) = self.thread.take() {
            // The thread owns the player and destroys it on the way out.
            let _ = t.join();
        }
    }
}

fn rebuild_delay(failures: u32) -> Duration {
    REBUILD_DELAY
        .saturating_mul(1u32 << failures.min(16))
        .min(REBUILD_MAX_DELAY)
}

/// Move the calling (renderer) thread to the audio priority class so a busy
/// decoder cannot starve it into underruns. Failure (no permission) is fine.
fn raise_writer_priority() {
    // SAFETY: plain syscall; `who` 0 is the calling thread on Linux/Android.
    let r = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, -16) };
    if r != 0 {
        log::debug!("opensles: cannot raise the writer thread priority");
    }
}

fn output_loop<F>(
    player: Player,
    eng: &'static Engine,
    rate: u32,
    channels: u16,
    shared: &Shared,
    mut render: F,
) where
    F: FnMut(&mut [f32], f64),
{
    raise_writer_priority();
    let mut player = Some(player);
    let mut buf: Vec<f32> = Vec::new();
    let mut last_flush_gen = 0u64;
    let mut paused_applied = false;
    let mut failures = 0u32;
    let mut last_progress = Instant::now();
    let mut last_callbacks = 0u64;
    let mut filter = LatencyFilter::default();
    loop {
        let c = lock(shared);
        if c.shutdown {
            break;
        }
        if c.paused {
            if !paused_applied {
                drop(c);
                // Paused, not cleared: dropping the queued audio would skip
                // it on resume and step the clock forward.
                if let Some(p) = player.as_mut() {
                    p.pause(shared);
                }
                paused_applied = true;
                continue;
            }
            let _c = shared
                .1
                .wait_while(c, |c| c.paused && !c.shutdown)
                .unwrap_or_else(|p| p.into_inner());
            continue;
        }
        let flush = c.flush_gen != last_flush_gen;
        last_flush_gen = c.flush_gen;
        drop(c);

        let Some(p) = player.as_mut() else {
            match Player::create(eng, rate, channels, shared) {
                Ok(p) => {
                    log::info!("opensles: player rebuilt after {failures} failed attempts");
                    player = Some(p);
                    failures = 0;
                    paused_applied = false;
                    filter.restart();
                    last_progress = Instant::now();
                    last_flush_gen = lock(shared).flush_gen;
                }
                Err(e) => {
                    failures = failures.saturating_add(1);
                    if failures == 1 || failures.is_power_of_two() {
                        log::warn!("opensles: rebuild attempt {failures} failed: {e}");
                    }
                    let c = lock(shared);
                    let _ = shared
                        .1
                        .wait_timeout_while(c, rebuild_delay(failures), |c| !c.shutdown)
                        .unwrap_or_else(|p| p.into_inner());
                }
            }
            continue;
        };
        if paused_applied || flush {
            let resumed = if flush {
                // A seek: drop what is queued and start the count over.
                filter.restart();
                p.restart(shared)
            } else {
                p.resume(shared)
            };
            if let Err(e) = resumed {
                log::warn!("opensles: restart failed ({e}); rebuilding");
                player = None;
                continue;
            }
            paused_applied = false;
            last_progress = Instant::now();
        }

        // Wait for a free buffer (or a control change), counted from the
        // real queue state rather than callbacks alone.
        p.sync_free(shared);
        let c = lock(shared);
        let gen = c.flush_gen;
        let (mut c, _) = shared
            .1
            .wait_timeout_while(c, WAIT_SLICE, |c| {
                c.free == 0 && !c.shutdown && !c.paused && c.flush_gen == gen
            })
            .unwrap_or_else(|p| p.into_inner());
        if c.callbacks != last_callbacks {
            last_callbacks = c.callbacks;
            last_progress = Instant::now();
        }
        if c.shutdown || c.paused || c.flush_gen != gen {
            continue;
        }
        if c.free == 0 {
            drop(c);
            if last_progress.elapsed() > STALL_TIMEOUT {
                log::warn!(
                    "opensles: no buffer completed for {STALL_TIMEOUT:?}; rebuilding the player"
                );
                player = None;
            }
            continue;
        }
        c.free -= 1;
        let free = c.free;
        drop(c);

        let samples = p.frames * usize::from(channels);
        buf.resize(samples, 0.0);
        // Read right before the buffer it is reported with is rendered.
        let latency = p.latency_secs(free, &mut filter);
        render(&mut buf, latency);
        let r = p.enqueue(&buf);
        if r != SL_RESULT_SUCCESS {
            log::warn!("opensles: Enqueue failed (SLresult {r}); rebuilding the player");
            player = None;
        }
    }
    // Destroys the player (stopping its callbacks) before `shared` goes.
    drop(player);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn f32_to_s16_clamps_and_rounds() {
        assert_eq!(f32_to_i16(0.0), 0);
        assert_eq!(f32_to_i16(1.0), 32767);
        assert_eq!(f32_to_i16(-1.0), -32767);
        assert_eq!(f32_to_i16(2.5), 32767);
        assert_eq!(f32_to_i16(-7.0), -32767);
        assert_eq!(f32_to_i16(0.5), 16384);
        assert_eq!(f32_to_i16(f32::NAN), 0);
    }

    #[test]
    fn channel_masks_follow_wave_order() {
        assert_eq!(channel_mask(2), Some(0x3));
        assert_eq!(channel_mask(6), Some(0x3F));
        assert_eq!(channel_mask(8), Some(0x63F));
        assert_eq!(channel_mask(5), None);
    }

    #[test]
    fn buffers_are_20ms_multiples_of_16() {
        assert_eq!(buffer_frames(48_000), 960);
        assert_eq!(buffer_frames(44_100) % 16, 0);
        assert_eq!(buffer_frames(44_100), 896);
    }

    #[test]
    fn latency_from_position_or_queue() {
        // 48 kHz, 960-frame buffers, two queued: position says 1920 frames
        // still to play.
        let l = queue_latency(
            9600,
            Some(7680),
            2,
            960,
            48_000,
            &mut LatencyFilter::default(),
        );
        assert!((l - 0.040).abs() < 1e-9, "{l}");
        // No position yet: queued buffers plus the pipeline estimate.
        let l = queue_latency(9600, None, 2, 960, 48_000, &mut LatencyFilter::default());
        assert!(
            (l - (0.040 + FALLBACK_DEVICE_LATENCY_SECS)).abs() < 1e-9,
            "{l}"
        );
        // A position past what was enqueued is ignored.
        let l = queue_latency(
            960,
            Some(9600),
            1,
            960,
            48_000,
            &mut LatencyFilter::default(),
        );
        assert!(
            (l - (0.020 + FALLBACK_DEVICE_LATENCY_SECS)).abs() < 1e-9,
            "{l}"
        );
    }

    #[test]
    fn millisecond_positions_are_median_filtered() {
        // Two buffers queued (40 ms) and a pipeline of ~30 ms whose reading
        // jumps by whole milliseconds and an occasional 20 ms mixer step.
        let mut filter = LatencyFilter::default();
        let rate = 48_000u32;
        let mut reported = Vec::new();
        for (i, extra_ms) in [30u64, 31, 29, 50, 30, 10, 31, 30, 52, 29, 30, 30]
            .iter()
            .enumerate()
        {
            let enqueued = 96_000 + i as u64 * 960;
            let played = enqueued - (40 + extra_ms) * 48;
            reported.push(queue_latency(
                enqueued,
                Some(played),
                2,
                960,
                rate,
                &mut filter,
            ));
        }
        // Once the window has a few readings the outliers no longer move it
        // by more than a couple of milliseconds (far below the 15 ms snap).
        for l in &reported[4..] {
            assert!((l - 0.070).abs() <= 0.0015, "{reported:?}");
        }
    }

    #[test]
    fn missing_positions_fall_back_to_the_measured_pipeline() {
        let mut filter = LatencyFilter::default();
        for i in 0..8u64 {
            let enqueued = 9600 + i * 960;
            queue_latency(
                enqueued,
                Some(enqueued - 1920 - 3360),
                2,
                960,
                48_000,
                &mut filter,
            );
        }
        // A seek: the queue starts over and the position is not readable
        // yet, so the 70 ms measured pipeline is assumed, not the 40 ms guess.
        filter.restart();
        let l = queue_latency(960, None, 0, 960, 48_000, &mut filter);
        assert!((l - 0.070).abs() < 1e-9, "{l}");
        // The first reading after the restart counts on its own.
        let l = queue_latency(2880, Some(0), 2, 960, 48_000, &mut filter);
        assert!((l - 0.060).abs() < 1e-9, "{l}");
    }

    #[test]
    fn median_of_even_and_odd_windows() {
        let mut f = LatencyFilter::default();
        assert_eq!(f.push(0.010), 0.010);
        assert!((f.push(0.030) - 0.020).abs() < 1e-12);
        assert_eq!(f.push(0.020), 0.020);
        for _ in 0..LATENCY_MEDIAN_WINDOW {
            f.push(0.050);
        }
        assert_eq!(f.push(0.0), 0.050);
        assert_eq!(f.fallback(), 0.050);
    }

    #[test]
    fn descriptors_match_c_layout() {
        assert_eq!(size_of::<SLDataLocatorBufferQueue>(), 8);
        assert_eq!(size_of::<SLDataFormatPcm>(), 28);
        assert_eq!(offset_of!(SLDataFormatPcm, channel_mask), 20);
        assert_eq!(
            offset_of!(SLDataLocatorOutputMix, output_mix),
            size_of::<usize>()
        );
        assert_eq!(size_of::<SLDataSource>(), 2 * size_of::<usize>());
        // Vtable slots are pointer-sized, in header order.
        assert_eq!(
            offset_of!(SLObjectItfVtbl, get_interface),
            3 * size_of::<usize>()
        );
        assert_eq!(offset_of!(SLObjectItfVtbl, destroy), 6 * size_of::<usize>());
        assert_eq!(
            offset_of!(SLEngineItfVtbl, create_audio_player),
            2 * size_of::<usize>()
        );
        assert_eq!(
            offset_of!(SLEngineItfVtbl, create_output_mix),
            7 * size_of::<usize>()
        );
        assert_eq!(
            offset_of!(SLPlayItfVtbl, get_position),
            3 * size_of::<usize>()
        );
        assert_eq!(
            offset_of!(SLBufferQueueItfVtbl, register_callback),
            3 * size_of::<usize>()
        );
        assert_eq!(size_of::<SLBufferQueueState>(), 8);
    }
}
