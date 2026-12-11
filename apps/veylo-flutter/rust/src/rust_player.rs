//! Veylo's own player (`crates/veylo-player`: pure-Rust demux; VA-API, VideoToolbox, Media
//! Foundation or MediaCodec decode; EGL, CGL or D3D11 presentation) behind the JSON bridge, as an
//! alternative to libmpv, on Linux, macOS, Windows and Android.
//!
//! Dart drives it with seven ops (`rust_player_probe`, `_open`, `_state`, `_command`, `_close`,
//! `_subtitle_bitmap` for the pixels of the PGS picture on screen, and `_prewarm` to fetch the
//! head of the next stream ahead of time);
//! The runners present it:
//!
//! - Linux (`wayland_video.cc`, `x11_video_texture.cc`) and macOS (`VeyloVideo.swift`, a
//!   `CAOpenGLLayer`) draw through the C vtable from [`veylo_rust_player_render_hooks`].
//! - Windows (`video_window.cpp`) drives the Direct3D 11 presenter from
//!   `veylo_rust_player_win_presenter` (a see-through window or a shared texture).
//! - Android (`VeyloVideo.kt`) hands a `Surface` to `android_rust_video.rs`, whose `veylo-gl`
//!   thread draws through the same hooks on an EGL window surface.
//!
//! The render hooks:
//!
//! - `set_wakeup(cb, user_data)`: `cb(user_data)` runs whenever a new picture is due, so the
//!   render thread only draws when there is something new (no polling).
//! - `init_gl(egl_display)`: attaches a renderer to the EGL context current on the calling
//!   thread (`0` ok, `-1` error). That thread is the render thread from then on. On macOS the
//!   argument is ignored: the renderer attaches to the current CGL context, and Core Animation may
//!   call `render_gl` on another thread (always with that context locked and current).
//! - `render_gl(width, height, fit)`: draws the newest picture (`1`), black before the first
//!   one or after a resize between pictures (`0`), `-1` on error, `-2` when there is nothing
//!   new to draw at the size presented last and the shown picture should stay (no buffer swap). While paused or ended, and for CPU pictures, the last picture
//!   is kept so a resize redraws it; a hardware (DMA-BUF) picture drawn during playback is
//!   released right after its draw is submitted, so the decoder can reuse its surface (each one
//!   a large contiguous buffer on some drivers) for the next picture.
//! - `shutdown_gl()`: drops the renderer while its context is still current.
//! - Version 2 adds telemetry for the `diag` part of `rust_player_state`:
//!   `report_present` (one per `render_gl` that drew, cleared or failed, with CLOCK_MONOTONIC
//!   render and swap times), `report_feedback` (`wp_presentation` feedback for a commit) and
//!   `report_surface` (how the output surface is described). They carry numbers only. Times are
//!   on [`veylo_player::time::host_clock_ns`] (CLOCK_MONOTONIC; QueryPerformanceCounter on
//!   Windows).
//!
//! Anything the native player cannot open answers `"fallback": true`, and Dart plays the stream
//! with libmpv instead. Stream URLs, request headers and subtitle URLs are never logged or put in
//! an answer; errors pass through `backend::redact_diagnostic` first.

use anyhow::Result;
use serde_json::Value;
use std::ffi::c_void;
use std::mem::{offset_of, size_of};

/// The vtable `wayland_video.cc` and `VeyloVideo.swift` call on their render thread.
#[repr(C)]
pub struct VeyloRustRenderHooks {
    /// Layout version (2: the v1 table followed by the `report_*` hooks).
    pub version: u32,
    pub set_wakeup: extern "C" fn(Option<extern "C" fn(*mut c_void)>, *mut c_void),
    pub init_gl: extern "C" fn(*mut c_void) -> i32,
    pub render_gl: extern "C" fn(i32, i32, i32) -> i32,
    pub shutdown_gl: extern "C" fn(),
    pub report_present: extern "C" fn(*const VeyloPresentSample),
    pub report_feedback: extern "C" fn(*const VeyloPresentFeedback),
    pub report_surface: extern "C" fn(*const VeyloSurfaceInfo),
}

/// One `render_gl` call that drew (`rc` 1), cleared (0) or failed (< 0, also a failed swap).
/// Times are CLOCK_MONOTONIC nanoseconds; `commit_seq` is 0 when nothing was committed.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VeyloPresentSample {
    pub size: u32,
    pub rc: i32,
    pub commit_seq: u64,
    pub render_start_ns: i64,
    pub render_end_ns: i64,
    pub swap_end_ns: i64,
}

/// `wp_presentation` feedback for commit `commit_seq` (`flags` as its `kind` bits).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VeyloPresentFeedback {
    pub size: u32,
    pub commit_seq: u64,
    pub presented_ns: i64,
    pub refresh_ns: u32,
    pub flags: u32,
    pub discarded: u8,
}

/// The output surface as it is described now (`transfer` 0 SDR, 1 PQ, 2 HLG; `path` one of the
/// `SURFACE_PATH_*` codes: 0 Wayland subsurface, 1 X11 GL texture, 2 macOS layer, 3 Windows
/// window, 4 Android surface, 5 Windows shared texture). Flags are 0 or 1.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VeyloSurfaceInfo {
    pub size: u32,
    pub depth: i32,
    pub transfer: i32,
    pub peak_nits: u32,
    pub path: u8,
    pub color_management: u8,
    pub presentation_feedback: u8,
    pub hdr_active: u8,
    pub p3_active: u8,
    pub wide_gamut: u8,
    pub can_pq: u8,
    pub can_hlg: u8,
    pub can_p3: u8,
    pub rejected_descriptions: u32,
}

/// `VeyloSurfaceInfo::path` codes (the runners write them; `diag_json` names them).
pub const SURFACE_PATH_WAYLAND: u8 = 0;
pub const SURFACE_PATH_X11_TEXTURE: u8 = 1;
pub const SURFACE_PATH_MACOS_LAYER: u8 = 2;
pub const SURFACE_PATH_WINDOWS_WINDOW: u8 = 3;
pub const SURFACE_PATH_ANDROID_SURFACE: u8 = 4;
pub const SURFACE_PATH_WINDOWS_TEXTURE: u8 = 5;

/// Presentation times for `eglPresentationTimeANDROID` (android_rust_video.rs), on the display's
/// refresh grid.
///
/// The engine hands each picture over a present lead ahead of its time (about the compositor's
/// latency, see `MasterClock::set_present_lead`) and the `veylo-gl` thread draws it at once and
/// swaps without waiting (`eglSwapInterval(0)`), stamped with the time it is due: SurfaceFlinger
/// holds the buffer until the refresh it belongs to, instead of showing it a couple of refreshes
/// late with the render thread's wake-up jitter. A stamp lies at most [`Self::MAX_AHEAD_NS`]
/// ahead of now, so a bad due time can never stall the queue. With the refresh period known, due times are put on a grid of whole
/// periods anchored a quarter period after the first picture (so cadences of whole and half
/// periods, 3:2 pulldown included, round the same way under up to a quarter period of wake-up
/// jitter) and stamped half a period ahead of their grid line, the way ExoPlayer releases ahead
/// of the vsync. Stamps then step by whole refresh periods in the content's cadence (2-3-2-3
/// for 23.976 fps at 60 Hz) instead of carrying the render thread's jitter into
/// SurfaceFlinger's frame-rate detection and frame timeline. After a gap (pause, seek, stall)
/// the grid starts over. Without a known refresh rate the due time passes through unchanged.
/// Stamps only ever move forward.
#[derive(Clone, Copy, Debug, Default)]
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
pub(crate) struct PresentPacer {
    /// One refresh in ns (0: unknown).
    period_ns: i64,
    /// The grid's anchor (0: none yet).
    grid_ns: i64,
    last_due_ns: i64,
    /// The last stamp EGL took.
    last_ns: i64,
}

#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
impl PresentPacer {
    /// A gap between two due times past which the grid starts over.
    const REANCHOR_NS: i64 = 250_000_000;
    /// Farthest a stamp lies ahead of the draw.
    pub(crate) const MAX_AHEAD_NS: i64 = 100_000_000;

    /// Follows the display's refresh rate in Hz (outside 10 to 500 Hz: unknown).
    pub(crate) fn set_refresh_hz(&mut self, hz: f32) {
        let period = if hz.is_finite() && (10.0..=500.0).contains(&hz) {
            (1e9 / f64::from(hz)).round() as i64
        } else {
            0
        };
        if period != self.period_ns {
            self.period_ns = period;
            self.grid_ns = 0;
        }
    }

    /// The stamp for a picture due at `due_ns` and drawn at `now_ns` (both on
    /// `CLOCK_MONOTONIC`), at most [`Self::MAX_AHEAD_NS`] after `now_ns`; `None` for an unknown
    /// due time or when no time is left after the last stamp. [`Self::stamped`] records a stamp
    /// EGL took.
    pub(crate) fn stamp(&mut self, due_ns: i64, now_ns: i64) -> Option<i64> {
        if due_ns <= 0 || now_ns <= 0 {
            return None;
        }
        let latest = now_ns.saturating_add(Self::MAX_AHEAD_NS);
        let due = due_ns.min(latest);
        let gap = due - self.last_due_ns;
        self.last_due_ns = due;
        let p = self.period_ns;
        let mut stamp = due;
        if p > 0 {
            if self.grid_ns == 0 || !(0..=Self::REANCHOR_NS).contains(&gap) {
                self.grid_ns = due + p / 4;
            }
            // The nearest grid line, half a period ahead of it.
            let k = (due - self.grid_ns + p / 2).div_euclid(p);
            stamp = self.grid_ns + k * p - p / 2;
        }
        let stamp = stamp.max(self.last_ns + 1).min(latest);
        (stamp > self.last_ns).then_some(stamp)
    }

    /// EGL took `stamp_ns` for the coming swap.
    pub(crate) fn stamped(&mut self, stamp_ns: i64) {
        self.last_ns = self.last_ns.max(stamp_ns);
    }
}

/// Android's present lead (wall seconds) for a display refreshing every `refresh_ms` and content
/// whose pictures are `interval` seconds apart: 1.5 refreshes + 8 ms (SurfaceFlinger's latch
/// ahead of the refresh, plus the draw), at most three quarters of the frame interval and 45 ms;
/// 0 while either is unknown.
#[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
fn present_lead_secs(refresh_ms: f64, interval: f64) -> f64 {
    if !(refresh_ms.is_finite() && refresh_ms > 1.0 && interval.is_finite() && interval > 0.0) {
        return 0.0;
    }
    (refresh_ms * 1.5e-3 + 0.008).min(interval * 0.75).min(0.045)
}

/// The frame rate the state JSON reports for display matching: the container's nominal rate,
/// else the one the engine's per-picture budget implies (`content_frame_ms`), else 0.
#[cfg_attr(not(any(target_os = "linux", target_os = "macos", windows, target_os = "android")), allow(dead_code))]
fn reported_video_fps(container_fps: f64, content_frame_ms: f32) -> f64 {
    if container_fps.is_finite() && container_fps > 0.0 {
        return container_fps;
    }
    let ms = f64::from(content_frame_ms);
    if ms.is_finite() && ms > 1.0 {
        let fps = 1000.0 / ms;
        // Three decimals: 41.708 ms reads as 23.976, not 23.976178...
        return (fps * 1000.0).round() / 1000.0;
    }
    0.0
}

// The layouts wayland_video.h and VeyloVideo.swift declare (and wayland_video.h static_asserts).
// The three report structs have the same layout on every target (u64 / i64 are 8-aligned on
// armv7 too); the vtable is `version` followed by one function pointer per word.
const _: () = assert!(size_of::<VeyloPresentSample>() == 40);
const _: () = assert!(offset_of!(VeyloPresentSample, rc) == 4);
const _: () = assert!(offset_of!(VeyloPresentSample, commit_seq) == 8);
const _: () = assert!(offset_of!(VeyloPresentSample, render_start_ns) == 16);
const _: () = assert!(offset_of!(VeyloPresentSample, render_end_ns) == 24);
const _: () = assert!(offset_of!(VeyloPresentSample, swap_end_ns) == 32);
const _: () = assert!(size_of::<VeyloPresentFeedback>() == 40);
const _: () = assert!(offset_of!(VeyloPresentFeedback, commit_seq) == 8);
const _: () = assert!(offset_of!(VeyloPresentFeedback, presented_ns) == 16);
const _: () = assert!(offset_of!(VeyloPresentFeedback, refresh_ns) == 24);
const _: () = assert!(offset_of!(VeyloPresentFeedback, flags) == 28);
const _: () = assert!(offset_of!(VeyloPresentFeedback, discarded) == 32);
const _: () = assert!(size_of::<VeyloSurfaceInfo>() == 32);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, depth) == 4);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, transfer) == 8);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, peak_nits) == 12);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, path) == 16);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, color_management) == 17);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, presentation_feedback) == 18);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, hdr_active) == 19);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, p3_active) == 20);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, wide_gamut) == 21);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, can_pq) == 22);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, can_hlg) == 23);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, can_p3) == 24);
const _: () = assert!(offset_of!(VeyloSurfaceInfo, rejected_descriptions) == 28);
const PTR: usize = size_of::<usize>();
const _: () = assert!(offset_of!(VeyloRustRenderHooks, set_wakeup) == PTR);
const _: () = assert!(offset_of!(VeyloRustRenderHooks, init_gl) == 2 * PTR);
const _: () = assert!(offset_of!(VeyloRustRenderHooks, render_gl) == 3 * PTR);
const _: () = assert!(offset_of!(VeyloRustRenderHooks, shutdown_gl) == 4 * PTR);
const _: () = assert!(offset_of!(VeyloRustRenderHooks, report_present) == 5 * PTR);
const _: () = assert!(offset_of!(VeyloRustRenderHooks, report_feedback) == 6 * PTR);
const _: () = assert!(offset_of!(VeyloRustRenderHooks, report_surface) == 7 * PTR);
const _: () = assert!(size_of::<VeyloRustRenderHooks>() == 8 * PTR);

/// The render hooks on Linux and macOS; null elsewhere (Windows presents through
/// `veylo_rust_player_win_presenter`, Android through `android_rust_video.rs`).
#[no_mangle]
pub extern "C" fn veylo_rust_player_render_hooks() -> *const VeyloRustRenderHooks {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        &imp::HOOKS
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        std::ptr::null()
    }
}

// What android_rust_video.rs drives on its `veylo-gl` thread.
#[cfg(target_os = "android")]
pub(crate) use imp::{
    android_drawn_due_ns, android_init_gl, android_render_gl, android_report_present, android_report_surface, android_set_display_refresh,
    android_set_wakeup, android_shutdown_gl,
};

/// Handles the `rust_player_*` ops.
pub async fn request(op: &str, req: Value) -> Result<Value> {
    #[cfg(any(target_os = "linux", target_os = "macos", windows, target_os = "android"))]
    {
        imp::request(op, req).await
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows, target_os = "android")))]
    {
        let _ = req;
        Ok(match op {
            "rust_player_probe" => serde_json::json!({ "supported": false, "platform": std::env::consts::OS }),
            "rust_player_open" => serde_json::json!({
                "opened": false, "fallback": true, "reason": "The native player isn't available on this OS.",
            }),
            "rust_player_state" => serde_json::json!({ "active": false, "state": Value::Null }),
            "rust_player_command" => serde_json::json!({ "ok": false, "state": Value::Null }),
            "rust_player_close" => serde_json::json!({ "closed": true }),
            "rust_player_subtitle_bitmap" => serde_json::json!({ "bitmap": Value::Null }),
            "rust_player_prewarm" => serde_json::json!({ "ok": false, "error": "The native player isn't available on this OS." }),
            "rust_player_audio_devices" => serde_json::json!({ "devices": [] }),
            _ => anyhow::bail!("unknown op: {op}"),
        })
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", windows, target_os = "android"))]
mod imp {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    use super::VeyloRustRenderHooks;
    use super::{VeyloPresentFeedback, VeyloPresentSample, VeyloSurfaceInfo};
    use anyhow::{anyhow, bail, Result};
    use serde_json::{json, Value};
    #[cfg(any(target_os = "linux", target_os = "android"))]
    use std::cell::Cell;
    #[cfg(not(target_os = "macos"))]
    use std::cell::RefCell;
    use std::ffi::c_void;
    use std::panic::{catch_unwind, AssertUnwindSafe};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
    use std::sync::{Arc, LazyLock, Mutex, MutexGuard};
    use std::thread::JoinHandle;
    use std::time::{Duration, Instant};
    use veylo_player::audio::AudioDspSettings;
    use veylo_player::diag::{PlaybackDiagnostics, Ring, WindowStats};
    use veylo_player::engine::{
        EngineCommand, EngineConfig, EngineFrame, EngineState, PlayerEngine, PlayerHandle, StateWatch,
    };
    use veylo_player::io::{HttpConfig, HttpStats};
    #[cfg(not(windows))]
    use veylo_player::render::dmabuf_egl::EglDmaBufRenderer;
    use veylo_player::render::{
        DmaBufImportPath, DrawInfo, DrawPath, HdrToneMapMode, OutputGamut, VideoRenderSettings,
    };
    use veylo_player::{
        AudioCodec, ColorSpace, FitMode, PlayerError, StyledSubtitle, SubtitleAlign, SubtitleBitmap, SubtitleCodec,
        TransferFunction,
    };

    pub(crate) type WakeupFn = extern "C" fn(*mut c_void);

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) static HOOKS: VeyloRustRenderHooks = VeyloRustRenderHooks {
        version: 2,
        set_wakeup,
        init_gl,
        render_gl,
        shutdown_gl,
        report_present,
        report_feedback,
        report_surface,
    };

    /// Largest subtitle file fetched over HTTP.
    const MAX_SUBTITLE_BYTES: usize = 16 << 20;
    /// Bytes `rust_player_prewarm` fetches by default, and at most.
    const PREWARM_DEFAULT_BYTES: u64 = 4 << 20;
    const PREWARM_MAX_BYTES: u64 = 16 << 20;
    // A prewarm is only a stream's head: never more than 32 MiB held in memory.
    const _: () = assert!(PREWARM_MAX_BYTES <= 32 << 20);

    /// The playing engine and what belongs to it.
    struct ActiveSession {
        id: u64,
        handle: PlayerHandle,
        /// Moves frames from the engine into [`PENDING`]; ends once the engine is gone.
        pump: Option<JoinHandle<()>>,
        /// Subtitles fetched over HTTP into temporary files, removed on close.
        temp_files: Vec<PathBuf>,
    }

    /// Monotonic session id assigned on every successful open.
    static SESSION_SEQ: AtomicU64 = AtomicU64::new(1);
    /// Bumped without taking `LIFECYCLE` on every open/unconditional close so a slow `open_session`
    /// that finishes after a newer open or Back press shuts itself down instead of taking over.
    static OPEN_EPOCH: AtomicU64 = AtomicU64::new(0);

    /// `render_gl`'s `fit` flag: draw upside down for GL (the picture's top row at framebuffer
    /// row 0), for a host that samples the target top row first (the X11 texture). The low byte
    /// stays the [`FitMode`], so hook version 2 is unchanged.
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) const FIT_FLIP_Y_FLAG: i32 = 0x100;

    /// The presenter's contribution to a state answer, read once so the JSON and the record of
    /// what was sent agree.
    #[derive(Clone, Debug, PartialEq)]
    pub(super) struct PresenterSnapshot {
        /// [`DETECTED_PEAK_NITS`] as sent (bits, 0 = none).
        peak_bits: u32,
        render_error: Option<String>,
    }

    impl PresenterSnapshot {
        pub(super) fn current() -> Self {
            Self { peak_bits: DETECTED_PEAK_NITS.load(Ordering::Acquire), render_error: last_render_error() }
        }

        fn peak_nits(&self) -> Option<f32> {
            match self.peak_bits {
                0 => None,
                bits => Some(f32::from_bits(bits)),
            }
        }

        /// Whether this is still what the presenter shows, without cloning the error text.
        fn is_current(&self) -> bool {
            self.peak_bits == DETECTED_PEAK_NITS.load(Ordering::Acquire)
                && *lock(&RENDER_ERROR) == self.render_error
        }
    }

    /// See [`LAST_SENT`].
    struct SentState {
        session: u64,
        rev: u64,
        presenter: PresenterSnapshot,
    }

    /// Records a full state answer (see [`LAST_SENT`]).
    fn note_sent(session: u64, rev: u64, presenter: PresenterSnapshot) {
        *lock(&LAST_SENT) = Some(SentState { session, rev, presenter });
    }

    /// Whether a state poll may be answered `{"unchanged": true}`: not a diagnostics poll, its
    /// `since` names the active session's current revision, the `session` it names (if any) is
    /// the active one, and the last full answer was for that very session and revision. A
    /// revision alone is ambiguous across sessions (each counts from its own start).
    fn is_unchanged_poll(want_diag: bool, since: Option<u64>, want_session: Option<u64>, active: u64, rev: u64) -> bool {
        !want_diag
            && since == Some(rev)
            && want_session.is_none_or(|w| w == active)
            && unchanged_since_sent(active, rev)
    }

    /// Whether the full answer for `session` at state revision `rev` was the last one sent and
    /// the presenter still shows what it carried, so `{"unchanged": true}` is enough.
    fn unchanged_since_sent(session: u64, rev: u64) -> bool {
        lock(&LAST_SENT)
            .as_ref()
            .is_some_and(|sent| sent.session == session && sent.rev == rev && sent.presenter.is_current())
    }

    /// Splits `render_gl`'s `fit` into the [`FitMode`] and the [`FIT_FLIP_Y_FLAG`].
    #[cfg_attr(windows, allow(dead_code))]
    pub(super) fn split_fit(fit: i32) -> (FitMode, bool) {
        (fit_mode(fit & 0xFF), fit & FIT_FLIP_Y_FLAG != 0)
    }

    /// The open session (one at a time).
    static SESSION: Mutex<Option<ActiveSession>> = Mutex::new(None);
    /// Serialises open and close, which take a while (network, joining threads), so `SESSION`
    /// itself is only ever held briefly.
    static LIFECYCLE: Mutex<()> = Mutex::new(());
    /// The newest picture from the engine, not drawn yet, and when the pump stored it.
    static PENDING: Mutex<Option<(EngineFrame, Instant)>> = Mutex::new(None);
    /// Android: when the picture in [`PENDING`] is due (`CLOCK_MONOTONIC` ns, 0: unknown);
    /// written and read under the `PENDING` lock.
    static PENDING_DUE_NS: AtomicI64 = AtomicI64::new(0);
    /// Android: when the picture render_gl drew last is due (0: a redraw, or unknown), for its
    /// presentation stamp.
    static DRAWN_DUE_NS: AtomicI64 = AtomicI64::new(0);
    /// Bumped by every [`clear_frames`] (and renderer shutdown): a picture render_gl took out of
    /// [`LATEST_FRAME`] to draw goes back only if no clear happened meanwhile.
    static FRAME_GEN: AtomicU64 = AtomicU64::new(0);
    /// The renderer's last error this session (redacted), for the state JSON and the logs.
    static RENDER_ERROR: Mutex<Option<String>> = Mutex::new(None);
    /// Renderer errors this session; the log gets the first, any new message, and every
    /// [`RENDER_ERROR_LOG_EVERY`]th repeat.
    static RENDER_ERRORS: AtomicU64 = AtomicU64::new(0);
    /// The picture drawn last, kept to redraw (resize while paused). A zero-copy picture is
    /// only kept while paused or ended: during playback it is dropped once drawn.
    static LATEST_FRAME: Mutex<Option<EngineFrame>> = Mutex::new(None);
    /// A picture of the current session was presented, so with nothing to draw the view keeps
    /// it instead of going black.
    static HAS_DRAWN: AtomicBool = AtomicBool::new(false);
    /// The render thread's wakeup callback and its user data (as an address).
    static WAKEUP: Mutex<(Option<WakeupFn>, usize)> = Mutex::new((None, 0));
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    /// GPU picture settings (picture controls, sharpening, debanding, HDR tone mapping), applied
    /// on every draw. They outlive sessions, so they can be set before one opens.
    static VIDEO_SETTINGS: LazyLock<Mutex<VideoRenderSettings>> =
        LazyLock::new(|| Mutex::new(default_video_settings()));

    /// The HDR peak in nits the renderer measured on its last drawn frame, as `f32::to_bits`
    /// (0 = none: SDR, no dynamic peak, or nothing drawn yet).
    static DETECTED_PEAK_NITS: AtomicU32 = AtomicU32::new(0);

    /// The session's picture holds still (paused, ended, or no session), so the last picture must
    /// be kept for redraws. Set from every state read and command (render_gl never locks the
    /// engine's state for it).
    static PICTURE_STILL: AtomicBool = AtomicBool::new(true);
    /// Pictures the pump replaced before the render thread drew them, this session.
    static SUPERSEDED: AtomicU64 = AtomicU64::new(0);
    /// The engine's per-picture time budget in ms (`f32::to_bits`, 0 = unknown), refreshed by
    /// state polls for the render thread's cadence check.
    static CONTENT_FRAME_MS_BITS: AtomicU32 = AtomicU32::new(0);
    /// Bumped by every open and close: the render thread starts its [`PresentWindow`] over when
    /// it sees a new value, and a published summary of an older one is ignored.
    static PRESENT_GEN: AtomicU64 = AtomicU64::new(1);
    /// The render thread's latest presentation summary (published with `try_lock`).
    static PRESENT: Mutex<Option<PresentSummary>> = Mutex::new(None);
    /// How the last picture was drawn (published with `try_lock` by the render thread).
    static DRAW_INFO: Mutex<Option<DrawInfo>> = Mutex::new(None);
    /// The output surface as the runner last described it (`report_surface`).
    static SURFACE: Mutex<Option<VeyloSurfaceInfo>> = Mutex::new(None);
    /// The renderer's context is the presenter's own (Wayland's `veylo-rust-vid` thread): it
    /// may skip saving and restoring the GL state around each draw. The X11 texture shares
    /// Flutter's raster context and must not. Set by `report_surface`, read by `render_gl`.
    #[cfg(target_os = "linux")]
    static EXCLUSIVE_GL: AtomicBool = AtomicBool::new(false);
    /// Bits per channel of the output surface as the runner reported it (0: unknown, the
    /// renderer then reads it from the framebuffer), so the dither is one LSB of that target.
    static SURFACE_DEPTH: AtomicU32 = AtomicU32::new(0);
    /// Android: the display's refresh period in ms (`f32::to_bits`, 0 = unknown) as
    /// `VeyloVideo.kt` reports it. Without compositor feedback it is the only refresh figure the
    /// cadence check has.
    #[cfg(target_os = "android")]
    static HOST_REFRESH_MS_BITS: AtomicU32 = AtomicU32::new(0);
    /// What the last full state answer carried besides the engine's own state (the presenter's
    /// peak and render error), and for which session and state revision: a poll that names
    /// that revision gets `{"unchanged": true}` only while these still hold.
    static LAST_SENT: Mutex<Option<SentState>> = Mutex::new(None);

    /// The settings a fresh process starts with: neutral picture controls, Catmull-Rom bicubic
    /// scaling (the Flutter view always had it) and the spline HDR curve with dynamic peak,
    /// contrast recovery and perceptual gamut mapping to BT.709.
    pub(super) fn default_video_settings() -> VideoRenderSettings {
        VideoRenderSettings {
            hdr_tone_map: HdrToneMapMode::Spline,
            high_quality_scaling: true,
            dynamic_peak: true,
            contrast_recovery: 0.3,
            perceptual_gamut: true,
            output_gamut: OutputGamut::Bt709,
            ..VideoRenderSettings::default()
        }
    }

    /// Stands in for a drawn frame's measured peak (`None` = nothing measured).
    #[cfg(test)]
    pub(super) fn set_detected_peak_nits_for_test(nits: Option<f32>) {
        DETECTED_PEAK_NITS.store(nits.map(f32::to_bits).unwrap_or(0), Ordering::Release);
    }

    /// Forgets every picture, as the end of a session does.
    #[cfg(test)]
    pub(super) fn clear_frames_for_test() { clear_frames(); }

    /// Hands render_gl's frame bookkeeping a tiny picture: stored by the pump, taken to draw,
    /// optionally cleared (a close) mid-draw, then put back. Whether it is kept for redraws.
    #[cfg(all(test, not(windows)))]
    pub(super) fn frame_kept_after_draw_for_test(clear_mid_draw: bool) -> bool {
        let frame = veylo_player::VideoFrame {
            width: 2,
            height: 2,
            pts_secs: 0.0,
            format: veylo_player::PixelFormat::Rgba8,
            color_space: ColorSpace::Bt709,
            transfer: TransferFunction::Sdr,
            color_range: veylo_player::ColorRange::Full,
            hdr_metadata: veylo_player::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            y_plane: vec![0; 16],
            y_stride: 8,
            uv_plane: Vec::new(),
            uv_stride: 0,
        };
        clear_frames();
        *lock(&PENDING) = Some((EngineFrame::Cpu(frame), Instant::now()));
        let (taken, handoff, generation) = take_frame_to_draw();
        let taken = taken.expect("the pump's picture");
        assert!(handoff.is_some());
        // No frame lock is held while the picture is drawn.
        assert!(LATEST_FRAME.try_lock().is_ok() && PENDING.try_lock().is_ok());
        if clear_mid_draw { clear_frames(); }
        put_back_frame(taken, generation);
        let kept = lock(&LATEST_FRAME).is_some();
        clear_frames();
        kept
    }

    /// The last measured HDR peak, if any.
    fn detected_peak_nits() -> Option<f32> {
        match DETECTED_PEAK_NITS.load(Ordering::Acquire) {
            0 => None,
            bits => Some(f32::from_bits(bits)),
        }
    }

    // Linux and Android: one render thread owns the renderer (wayland_video.cc's, the X11
    // texture's, or android_rust_video.rs's `veylo-gl` thread), so it lives in thread-locals.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    thread_local! {
        /// The renderer, owned by the thread whose EGL context it was made in.
        static RENDERER: RefCell<Option<EglDmaBufRenderer>> = const { RefCell::new(None) };
        /// The size of the buffer presented last on this (render) thread, `(0, 0)` before one.
        /// With no picture to draw, a new size still gets a buffer, because GTK waits for a
        /// commit at the new size after a resize (fullscreen toggles) and stalls ~500 ms without.
        static LAST_SURFACE_SIZE: Cell<(u32, u32)> = const { Cell::new((0, 0)) };
    }

    // Every OS but macOS: the presentation telemetry belongs to the one thread that presents
    // (the render thread; on Windows the D3D11 thread or Flutter's raster thread).
    #[cfg(not(target_os = "macos"))]
    thread_local! {
        /// This render thread's presentation telemetry.
        static WINDOW: RefCell<PresentWindow> = const { RefCell::new(PresentWindow::new(0)) };
    }

    /// macOS: `CAOpenGLLayer` calls `init_gl` / `shutdown_gl` on the main thread and `render_gl`
    /// on a Core Animation thread, so the renderer cannot live in a thread-local. Every call
    /// holds the layer's CGL context locked and current (`CGLLockContext` in VeyloVideo.swift),
    /// which serialises all GL work; these mutexes only make the hand-over between threads sound.
    #[cfg(target_os = "macos")]
    struct SendRenderer(Option<EglDmaBufRenderer>);
    // SAFETY: the renderer is only used with its CGL context locked and current, which Core
    // Animation and VeyloVideo.swift guarantee for every hook call; the mutex orders the threads.
    #[cfg(target_os = "macos")]
    unsafe impl Send for SendRenderer {}
    #[cfg(target_os = "macos")]
    static MACOS_RENDERER: Mutex<SendRenderer> = Mutex::new(SendRenderer(None));
    #[cfg(target_os = "macos")]
    static MACOS_LAST_SURFACE_SIZE: Mutex<(u32, u32)> = Mutex::new((0, 0));
    #[cfg(target_os = "macos")]
    static MACOS_WINDOW: Mutex<PresentWindow> = Mutex::new(PresentWindow::new(0));

    /// Runs `f` on the renderer slot of the render thread (a thread-local; macOS: the shared slot).
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn with_renderer<R>(f: impl FnOnce(&mut Option<EglDmaBufRenderer>) -> R) -> R {
        RENDERER.with(|slot| f(&mut slot.borrow_mut()))
    }
    #[cfg(target_os = "macos")]
    fn with_renderer<R>(f: impl FnOnce(&mut Option<EglDmaBufRenderer>) -> R) -> R {
        f(&mut lock(&MACOS_RENDERER).0)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn last_surface_size() -> (u32, u32) { LAST_SURFACE_SIZE.with(Cell::get) }
    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn set_last_surface_size(size: (u32, u32)) { LAST_SURFACE_SIZE.with(|s| s.set(size)); }
    #[cfg(target_os = "macos")]
    fn last_surface_size() -> (u32, u32) { *lock(&MACOS_LAST_SURFACE_SIZE) }
    #[cfg(target_os = "macos")]
    fn set_last_surface_size(size: (u32, u32)) { *lock(&MACOS_LAST_SURFACE_SIZE) = size; }

    /// Runs `f` on the presenting thread's telemetry window, as it is (no session sync).
    #[cfg(not(target_os = "macos"))]
    fn with_window_raw<R>(f: impl FnOnce(&mut PresentWindow) -> R) -> R {
        WINDOW.with(|w| f(&mut w.borrow_mut()))
    }
    #[cfg(target_os = "macos")]
    fn with_window_raw<R>(f: impl FnOnce(&mut PresentWindow) -> R) -> R {
        f(&mut lock(&MACOS_WINDOW))
    }

    /// Every guarded value here stays consistent across a panic (plain replacement), so a
    /// poisoned lock is simply taken over.
    fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
        m.lock().unwrap_or_else(|p| p.into_inner())
    }

    // ------------------------------------------------------------------ presentation telemetry

    /// Commits whose feedback may still come (paired by `commit_seq`).
    const COMMIT_SLOTS: usize = 16;
    /// The render thread publishes its summary after this many pictures, or this often.
    const PUBLISH_EVERY_FRAMES: u32 = 15;
    const PUBLISH_EVERY_NS: i64 = 250_000_000;
    /// A swap that blocked longer than this waited on the compositor.
    const SWAP_BLOCKED_MS: f32 = 2.0;
    /// Gaps longer than this (a seek, a stall) are not frame intervals.
    const MAX_INTERVAL_MS: f32 = 2000.0;
    // Compositor feedback (`report_feedback`) comes from Wayland and Core Animation only; Windows
    // and Android estimate presentation from their swaps.
    /// `wp_presentation_feedback.kind` bits.
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    const KIND_VSYNC: u32 = 0x1;
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    const KIND_ZERO_COPY: u32 = 0x8;

    /// The host's monotonic clock (CLOCK_MONOTONIC; QueryPerformanceCounter on Windows), the
    /// clock the runners stamp their samples with.
    pub(crate) fn monotonic_ns() -> i64 {
        veylo_player::time::host_clock_ns()
    }

    fn ns_to_ms(ns: i64) -> f32 {
        (ns as f64 / 1e6) as f32
    }

    /// Whether a picture held for `interval_ms` on a display refreshing every `refresh_ms` broke
    /// the content's cadence: its refresh count must be the floor or ceiling of
    /// `content_ms / refresh_ms` (2 or 3 for 23.976 fps at 60 Hz; exactly the multiple when the
    /// rates divide evenly). False whenever a figure is unknown.
    pub(super) fn irregular_hold(interval_ms: f32, refresh_ms: f32, content_ms: f32) -> bool {
        if !(interval_ms > 0.0 && refresh_ms > 0.0 && content_ms > 0.0) {
            return false;
        }
        let holds = (interval_ms / refresh_ms).round();
        if holds < 1.0 {
            return false;
        }
        let ratio = content_ms / refresh_ms;
        let (lo, hi) = if (ratio - ratio.round()).abs() < 0.01 {
            (ratio.round(), ratio.round())
        } else {
            (ratio.floor(), ratio.ceil())
        };
        holds != lo && holds != hi
    }

    #[derive(Clone, Copy, Debug, Default)]
    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    struct CommitSlot {
        seq: u64,
        render_start_ns: i64,
        /// A new picture of a playing session (not a clear or a still redraw).
        frame: bool,
    }

    /// What the render thread publishes for the `diag` payload (a plain copy).
    #[derive(Clone, Copy, Debug, Default)]
    pub(super) struct PresentSummary {
        pub generation: u64,
        pub render_ms: WindowStats,
        pub swap_ms: WindowStats,
        pub interval_ms: WindowStats,
        pub display_interval_ms: WindowStats,
        pub latency_ms: WindowStats,
        pub handoff_ms: WindowStats,
        pub upload_ms: WindowStats,
        pub import_ms: WindowStats,
        pub gpu_ms: WindowStats,
        pub refresh_ms: f32,
        /// Pictures the compositor reported presented, or swapped ones without feedback.
        pub presented: u64,
        pub discarded: u64,
        pub render_errors: u64,
        pub swap_blocked: u64,
        pub irregular_holds: u64,
        pub vsync: bool,
        pub zero_copy_scanout: bool,
        /// The compositor sent presentation feedback this session.
        pub feedback: bool,
        pub spark_interval: Ring,
        pub spark_display: Ring,
        pub spark_render: Ring,
    }

    /// One render thread's presentation telemetry: fixed rings and counters, no allocation.
    pub(super) struct PresentWindow {
        generation: u64,
        render_ms: Ring,
        swap_ms: Ring,
        /// Between successive new pictures' swap ends.
        interval_ms: Ring,
        /// Between successive presented pictures (compositor feedback).
        display_interval_ms: Ring,
        /// Render start to presentation.
        latency_ms: Ring,
        /// The pump storing a picture to its draw starting.
        handoff_ms: Ring,
        upload_ms: Ring,
        import_ms: Ring,
        gpu_ms: Ring,
        commits: [CommitSlot; COMMIT_SLOTS],
        next_slot: usize,
        last_swap_end_ns: i64,
        last_presented_ns: i64,
        refresh_ms: f32,
        swapped: u64,
        presented: u64,
        discarded: u64,
        render_errors: u64,
        swap_blocked: u64,
        irregular_holds: u64,
        vsync: bool,
        zero_copy_scanout: bool,
        feedback: bool,
        dirty: bool,
        since_publish: u32,
        last_publish_ns: i64,
    }

    impl PresentWindow {
        pub(super) const fn new(generation: u64) -> Self {
            Self {
                generation,
                render_ms: Ring::new(),
                swap_ms: Ring::new(),
                interval_ms: Ring::new(),
                display_interval_ms: Ring::new(),
                latency_ms: Ring::new(),
                handoff_ms: Ring::new(),
                upload_ms: Ring::new(),
                import_ms: Ring::new(),
                gpu_ms: Ring::new(),
                commits: [CommitSlot { seq: 0, render_start_ns: 0, frame: false }; COMMIT_SLOTS],
                next_slot: 0,
                last_swap_end_ns: 0,
                last_presented_ns: 0,
                refresh_ms: 0.0,
                swapped: 0,
                presented: 0,
                discarded: 0,
                render_errors: 0,
                swap_blocked: 0,
                irregular_holds: 0,
                vsync: false,
                zero_copy_scanout: false,
                feedback: false,
                dirty: false,
                since_publish: 0,
                last_publish_ns: 0,
            }
        }

        /// Starts over when a session opened or closed since the last call.
        pub(super) fn sync(&mut self, generation: u64) {
            if self.generation != generation {
                *self = Self::new(generation);
            }
        }

        /// Forgets the interval baselines (the presenter went away).
        #[cfg_attr(windows, allow(dead_code))]
        pub(super) fn reset_baselines(&mut self) {
            self.last_swap_end_ns = 0;
            self.last_presented_ns = 0;
            self.commits = [CommitSlot::default(); COMMIT_SLOTS];
        }

        pub(super) fn push_handoff(&mut self, ms: f32) {
            self.handoff_ms.push(ms);
        }

        /// The host's own word on the display's refresh period (Android's
        /// `Display.getRefreshRate`), used while the compositor sends no feedback, which
        /// carries the period itself. A refresh rate switch (frame-rate matching) follows.
        #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
        pub(super) fn note_host_refresh(&mut self, refresh_ms: f32) {
            if !self.feedback && refresh_ms.is_finite() && refresh_ms > 0.0 {
                self.refresh_ms = refresh_ms;
            }
        }

        /// The renderer's figures for a picture it just drew.
        pub(super) fn note_draw(&mut self, info: &DrawInfo) {
            match info.path {
                DrawPath::CpuUpload => self.upload_ms.push(info.upload_ms),
                DrawPath::DmaBuf(_) => self.import_ms.push(info.import_ms),
                DrawPath::None => {}
            }
            if let Some(gpu) = info.gpu_ms {
                self.gpu_ms.push(gpu);
            }
        }

        /// One render_gl call as the runner timed it. `still`: the session holds its picture
        /// (paused or ended), so a draw is a redraw and starts no interval.
        pub(super) fn on_present(&mut self, s: &VeyloPresentSample, content_ms: f32, still: bool) {
            self.dirty = true;
            match s.rc {
                1 => {
                    self.swapped += 1;
                    self.since_publish += 1;
                    self.render_ms.push(ns_to_ms(s.render_end_ns - s.render_start_ns));
                    let swap = ns_to_ms(s.swap_end_ns - s.render_end_ns);
                    self.swap_ms.push(swap);
                    if swap > SWAP_BLOCKED_MS {
                        self.swap_blocked += 1;
                    }
                    if still {
                        self.last_swap_end_ns = 0;
                        self.last_presented_ns = 0;
                    } else {
                        if self.last_swap_end_ns > 0 {
                            let interval = ns_to_ms(s.swap_end_ns - self.last_swap_end_ns);
                            if interval > 0.0 && interval <= MAX_INTERVAL_MS {
                                self.interval_ms.push(interval);
                                // Without compositor feedback the swaps stand in for the display.
                                if !self.feedback && irregular_hold(interval, self.refresh_ms, content_ms) {
                                    self.irregular_holds += 1;
                                }
                            }
                        }
                        self.last_swap_end_ns = s.swap_end_ns;
                    }
                    self.remember(s, !still);
                }
                0 => self.remember(s, false),
                -2 => {}
                _ => self.render_errors += 1,
            }
        }

        fn remember(&mut self, s: &VeyloPresentSample, frame: bool) {
            if s.commit_seq == 0 {
                return;
            }
            self.commits[self.next_slot] =
                CommitSlot { seq: s.commit_seq, render_start_ns: s.render_start_ns, frame };
            self.next_slot = (self.next_slot + 1) % COMMIT_SLOTS;
        }

        /// The compositor's word on a commit; feedback for a commit not remembered (an earlier
        /// session, or overwritten) is ignored.
        #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
        pub(super) fn on_feedback(&mut self, f: &VeyloPresentFeedback, content_ms: f32) {
            self.dirty = true;
            self.feedback = true;
            let Some(slot) = self.commits.iter_mut().find(|c| c.seq != 0 && c.seq == f.commit_seq) else {
                return;
            };
            let commit = std::mem::take(slot);
            if !commit.frame {
                return;
            }
            if f.discarded != 0 {
                self.discarded += 1;
                return;
            }
            self.presented += 1;
            if f.refresh_ns > 0 {
                self.refresh_ms = f.refresh_ns as f32 / 1e6;
            }
            self.vsync = f.flags & KIND_VSYNC != 0;
            self.zero_copy_scanout = f.flags & KIND_ZERO_COPY != 0;
            let latency = f.presented_ns - commit.render_start_ns;
            if latency >= 0 {
                self.latency_ms.push(ns_to_ms(latency));
            }
            if self.last_presented_ns > 0 && f.presented_ns > self.last_presented_ns {
                let interval = ns_to_ms(f.presented_ns - self.last_presented_ns);
                if interval <= MAX_INTERVAL_MS {
                    self.display_interval_ms.push(interval);
                    if irregular_hold(interval, self.refresh_ms, content_ms) {
                        self.irregular_holds += 1;
                    }
                }
            }
            self.last_presented_ns = f.presented_ns;
        }

        /// Whether a summary is due at `now_ns`: every [`PUBLISH_EVERY_FRAMES`] pictures, every
        /// [`PUBLISH_EVERY_NS`], or once no commit awaits feedback any more.
        pub(super) fn due(&self, now_ns: i64) -> bool {
            self.dirty
                && (self.since_publish >= PUBLISH_EVERY_FRAMES
                    || now_ns - self.last_publish_ns >= PUBLISH_EVERY_NS
                    || (self.feedback && self.commits.iter().all(|c| c.seq == 0)))
        }

        pub(super) fn published(&mut self, now_ns: i64) {
            self.dirty = false;
            self.since_publish = 0;
            self.last_publish_ns = now_ns;
        }

        pub(super) fn summary(&self) -> PresentSummary {
            PresentSummary {
                generation: self.generation,
                render_ms: self.render_ms.stats(),
                swap_ms: self.swap_ms.stats(),
                interval_ms: self.interval_ms.stats(),
                display_interval_ms: self.display_interval_ms.stats(),
                latency_ms: self.latency_ms.stats(),
                handoff_ms: self.handoff_ms.stats(),
                upload_ms: self.upload_ms.stats(),
                import_ms: self.import_ms.stats(),
                gpu_ms: self.gpu_ms.stats(),
                refresh_ms: self.refresh_ms,
                presented: if self.feedback { self.presented } else { self.swapped },
                discarded: self.discarded,
                render_errors: self.render_errors,
                swap_blocked: self.swap_blocked,
                irregular_holds: self.irregular_holds,
                vsync: self.vsync,
                zero_copy_scanout: self.zero_copy_scanout,
                feedback: self.feedback,
                spark_interval: self.interval_ms,
                spark_display: self.display_interval_ms,
                spark_render: self.render_ms,
            }
        }
    }

    fn content_frame_ms() -> f32 {
        f32::from_bits(CONTENT_FRAME_MS_BITS.load(Ordering::Relaxed))
    }

    /// Runs `f` on this thread's window, synced to the current session.
    fn with_window<R>(f: impl FnOnce(&mut PresentWindow) -> R) -> R {
        with_window_raw(|w| {
            w.sync(PRESENT_GEN.load(Ordering::Acquire));
            f(w)
        })
    }

    /// Publishes the window's summary when due, without ever waiting for the lock.
    fn maybe_publish(w: &mut PresentWindow) {
        let now = monotonic_ns();
        if !w.due(now) {
            return;
        }
        if let Ok(mut slot) = PRESENT.try_lock() {
            *slot = Some(w.summary());
            w.published(now);
        }
    }

    /// Reads a runner struct that starts with its own `size`; `None` for null or a struct
    /// smaller than this build's.
    ///
    /// SAFETY: `p` is null or points at a readable struct of at least its `size` bytes.
    unsafe fn read_sized<T: Copy>(p: *const T) -> Option<T> {
        if p.is_null() {
            return None;
        }
        let size = unsafe { std::ptr::read_unaligned(p.cast::<u32>()) };
        if (size as usize) < std::mem::size_of::<T>() {
            return None;
        }
        Some(unsafe { std::ptr::read_unaligned(p) })
    }

    extern "C" fn report_present(sample: *const VeyloPresentSample) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: the runner passes a VeyloPresentSample on its stack (or null).
            let Some(s) = (unsafe { read_sized(sample) }) else { return };
            let still = PICTURE_STILL.load(Ordering::Acquire);
            with_window(|w| {
                #[cfg(target_os = "android")]
                w.note_host_refresh(f32::from_bits(HOST_REFRESH_MS_BITS.load(Ordering::Relaxed)));
                w.on_present(&s, content_frame_ms(), still);
                maybe_publish(w);
            });
        }));
    }

    #[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
    extern "C" fn report_feedback(feedback: *const VeyloPresentFeedback) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: the runner passes a VeyloPresentFeedback on its stack (or null).
            let Some(f) = (unsafe { read_sized(feedback) }) else { return };
            with_window(|w| {
                w.on_feedback(&f, content_frame_ms());
                maybe_publish(w);
            });
        }));
    }

    extern "C" fn report_surface(info: *const VeyloSurfaceInfo) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: the runner passes a VeyloSurfaceInfo it owns (or null).
            let Some(info) = (unsafe { read_sized(info) }) else { return };
            // Wayland's presenter owns its EGL context on its own thread; the X11 texture draws
            // in Flutter's shared raster context.
            #[cfg(target_os = "linux")]
            EXCLUSIVE_GL.store(info.path == super::SURFACE_PATH_WAYLAND, Ordering::Release);
            SURFACE_DEPTH.store(surface_depth(info.depth), Ordering::Release);
            *lock(&SURFACE) = Some(info);
        }));
    }

    /// A reported surface depth the renderer can dither for (8, 10, 16 for a float target...),
    /// 0 for none.
    pub(super) fn surface_depth(depth: i32) -> u32 {
        if (1..=32).contains(&depth) { depth as u32 } else { 0 }
    }

    #[cfg_attr(windows, allow(dead_code))]
    const RENDER_ERROR_LOG_EVERY: u64 = 300;

    #[cfg_attr(windows, allow(dead_code))]
    /// Writes a presenter message where the platform shows it (logcat on Android, stderr
    /// elsewhere: the runners and CI capture it).
    fn presenter_log(message: &str) {
        #[cfg(target_os = "android")]
        crate::android::log(&format!("rust video: {message}"));
        #[cfg(not(target_os = "android"))]
        eprintln!("veylo: rust video: {message}");
    }

    #[cfg_attr(windows, allow(dead_code))]
    /// Records a renderer failure (`what`: the step that failed): kept for the state JSON and
    /// logged rate-limited, so a presenter that never draws says why instead of a silent `-1`.
    fn note_render_error(what: &str, error: &dyn std::fmt::Display) {
        let message = redact(&format!("{what}: {error}"));
        let n = RENDER_ERRORS.fetch_add(1, Ordering::Relaxed) + 1;
        let changed = {
            let mut last = lock(&RENDER_ERROR);
            let changed = last.as_deref() != Some(message.as_str());
            if changed { *last = Some(message.clone()); }
            changed
        };
        if n == 1 || changed || n.is_multiple_of(RENDER_ERROR_LOG_EVERY) {
            presenter_log(&format!("{message} (render error {n} this session)"));
        }
    }

    /// The renderer's last error this session, if any (redacted).
    fn last_render_error() -> Option<String> {
        lock(&RENDER_ERROR).clone()
    }

    /// Forgets the presentation figures of the session that ended (or is about to start).
    fn reset_present_diagnostics() {
        RENDER_ERRORS.store(0, Ordering::Relaxed);
        *lock(&RENDER_ERROR) = None;
        SUPERSEDED.store(0, Ordering::Relaxed);
        CONTENT_FRAME_MS_BITS.store(0, Ordering::Relaxed);
        PRESENT_GEN.fetch_add(1, Ordering::AcqRel);
        *lock(&PRESENT) = None;
        *lock(&DRAW_INFO) = None;
        *lock(&DIRECT_STATS_BASE) = veylo_player::hwdec::direct_output::direct_stats();
    }

    /// What the render thread needs from a state read: whether the picture holds still and
    /// (when read) the engine's per-picture time budget.
    fn note_state(state: &EngineState, content_frame_ms: Option<f32>) {
        PICTURE_STILL.store(state.paused || state.ended, Ordering::Release);
        if let Some(ms) = content_frame_ms {
            let ms = if ms.is_finite() && ms > 0.0 { ms } else { 0.0 };
            CONTENT_FRAME_MS_BITS.store(ms.to_bits(), Ordering::Relaxed);
        }
    }

    /// How often the frame pump looks at the engine's state revision while no picture arrives
    /// (paused, ended, buffering), so [`PICTURE_STILL`] follows a pause, the end or a resume
    /// within this long instead of at the next state poll.
    const STILL_WATCH_INTERVAL: Duration = Duration::from_millis(40);

    /// The frame pump's view of the engine's published state: refreshes [`PICTURE_STILL`]
    /// whenever the state revision moves (an atomic load per wake; the state itself is shared,
    /// never copied).
    struct StillWatch {
        watch: StateWatch,
        rev: Option<u64>,
    }

    impl StillWatch {
        fn new(watch: StateWatch) -> Self { Self { watch, rev: None } }

        fn check(&mut self) {
            let rev = self.watch.rev();
            if self.rev == Some(rev) { return; }
            self.rev = Some(rev);
            let st = self.watch.state_arc();
            let still = st.paused || st.ended;
            if PICTURE_STILL.swap(still, Ordering::AcqRel) != still {
                // A picture that went still must be redrawn and kept; one that moves again
                // has the next frame coming anyway.
                wake();
            }
        }
    }

    /// Delay before the plane pool and the allocator are trimmed after a session ends. An open
    /// within it (switching titles) cancels the trim: the new session reuses the warm buffers
    /// and its start never waits on `munmap` / `malloc_trim`.
    const TEARDOWN_TRIM_DELAY: Duration = Duration::from_millis(250);
    /// Bumped by every session end (which schedules a trim) and every open (which cancels it).
    static TEARDOWN_GEN: AtomicU64 = AtomicU64::new(0);

    /// Cancels a pending [`schedule_trim`].
    pub(super) fn cancel_trim() { TEARDOWN_GEN.fetch_add(1, Ordering::AcqRel); }

    /// Hands the pooled plane buffers and the allocator's free arenas back to the OS shortly,
    /// on a background thread, unless a session opens (or another one ends) before then.
    pub(super) fn schedule_trim() -> u64 {
        let generation = TEARDOWN_GEN.fetch_add(1, Ordering::AcqRel) + 1;
        let spawned = std::thread::Builder::new().name("veylo-trim".into()).spawn(move || {
            std::thread::sleep(TEARDOWN_TRIM_DELAY);
            run_trim_if_current(generation);
        });
        // No thread to spare: leave the (bounded) pool as it is.
        drop(spawned);
        generation
    }

    /// The deferred trim itself; `false` when a newer open or close superseded it.
    pub(super) fn run_trim_if_current(generation: u64) -> bool {
        if TEARDOWN_GEN.load(Ordering::Acquire) != generation || lock(&SESSION).is_some() {
            return false;
        }
        veylo_player::pool::clear();
        veylo_player::pool::trim_process_memory();
        true
    }

    // ------------------------------------------------------------------ render hooks

    /// Installs the presenter's wakeup (`None` removes it). A removal that names its user data
    /// only removes that presenter's own wakeup: a presenter detached after a newer one attached
    /// (the X11 texture passes itself) must not leave the newer one without wakeups, which would
    /// freeze its picture on the first frame. A removal with null user data always clears.
    extern "C" fn set_wakeup(cb: Option<WakeupFn>, user_data: *mut c_void) {
        let _ = catch_unwind(|| {
            let mut wakeup = lock(&WAKEUP);
            if cb.is_none() && !user_data.is_null() && wakeup.1 != user_data as usize {
                return;
            }
            *wakeup = (cb, user_data as usize);
            if lock(&PENDING).is_some() {
                if let Some(cb) = cb { cb(user_data); }
            }
        });
    }

    /// Calls the wakeup callback, holding the lock so that once `set_wakeup` replaced it the
    /// old one (and its user data) is never called again.
    fn wake() {
        let wakeup = lock(&WAKEUP);
        if let (Some(cb), data) = *wakeup { cb(data as *mut c_void); }
    }

    #[cfg(not(windows))]
    extern "C" fn init_gl(egl_display: *mut c_void) -> i32 {
        catch_unwind(AssertUnwindSafe(|| {
            with_renderer(|slot| {
                // A second init replaces the renderer (its context is current).
                slot.take();
                match unsafe { new_renderer(egl_display) } {
                    Ok(renderer) => {
                        *slot = Some(renderer);
                        // VeyloVideo.swift's CGL context is its own (never shared with
                        // Flutter), and Core Animation sets the framebuffer and viewport before
                        // every draw: skip saving and restoring the GL state around each one.
                        #[cfg(target_os = "macos")]
                        if let Some(renderer) = slot.as_mut() { renderer.set_exclusive_context(true); }
                        0
                    }
                    Err(e) => {
                        note_render_error("init_gl", &e);
                        -1
                    }
                }
            })
        })).unwrap_or(-1)
    }

    /// A renderer for the GL context current on this thread.
    ///
    /// SAFETY: wayland_video.cc / the X11 texture / android_rust_video.rs call `init_gl` with
    /// their EGL context current on this thread and keep it current for every later hook call,
    /// including shutdown_gl. VeyloVideo.swift holds its CGL context locked and current around
    /// every hook call.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    unsafe fn new_renderer(egl_display: *mut c_void) -> veylo_player::Result<EglDmaBufRenderer> {
        unsafe { EglDmaBufRenderer::new_in_current_gl_context(egl_display) }
    }
    #[cfg(target_os = "macos")]
    unsafe fn new_renderer(_egl_display: *mut c_void) -> veylo_player::Result<EglDmaBufRenderer> {
        unsafe { EglDmaBufRenderer::new_in_current_cgl_context() }
    }

    fn fit_mode(mode: i32) -> FitMode {
        match mode { 1 => FitMode::Fill, 2 => FitMode::Stretch, _ => FitMode::Fit }
    }

    /// Whether the session's picture holds still (paused, ended, or no session), so the last
    /// picture must be kept for redraws. An atomic: drawing never clones the engine's state.
    /// (Windows draws CPU pictures only, which are always kept.)
    #[cfg_attr(windows, allow(dead_code))]
    fn picture_still() -> bool {
        PICTURE_STILL.load(Ordering::Acquire)
    }

    /// Records a picture drawn by any presenter: its measured HDR peak, the drawn flag, the size
    /// and its draw figures for the diagnostics.
    fn note_drawn(peak: Option<f32>, info: DrawInfo, handoff: Option<Duration>) {
        let peak = peak.filter(|n| n.is_finite() && *n > 0.0).map(f32::to_bits).unwrap_or(0);
        DETECTED_PEAK_NITS.store(peak, Ordering::Release);
        HAS_DRAWN.store(true, Ordering::Release);
        with_window(|win| {
            if let Some(handoff) = handoff {
                win.push_handoff(handoff.as_secs_f32() * 1000.0);
            }
            win.note_draw(&info);
        });
        if let Ok(mut slot) = DRAW_INFO.try_lock() { *slot = Some(info); }
    }

    /// render_gl's picture: the newest one the pump stored (and how long it waited), else the
    /// one drawn last. Taken out of [`LATEST_FRAME`], so no lock is held across the GL work;
    /// [`put_back_frame`] returns it. Also the [`FRAME_GEN`] seen.
    #[cfg(not(windows))]
    fn take_frame_to_draw() -> (Option<EngineFrame>, Option<Duration>, u64) {
        let mut latest = lock(&LATEST_FRAME);
        let generation = FRAME_GEN.load(Ordering::Acquire);
        let mut pending = lock(&PENDING);
        DRAWN_DUE_NS.store(0, Ordering::Relaxed);
        match pending.take() {
            Some((frame, at)) => {
                DRAWN_DUE_NS.store(PENDING_DUE_NS.swap(0, Ordering::Relaxed), Ordering::Relaxed);
                // The newer picture replaces the one kept for redraws.
                latest.take();
                (Some(frame), Some(at.elapsed()), generation)
            }
            None => (latest.take(), None, generation),
        }
    }

    /// Keeps `frame` for redraws, unless the session's pictures were cleared while it was drawn
    /// (a close or a new open), or another picture took its place.
    #[cfg(not(windows))]
    fn put_back_frame(frame: EngineFrame, generation: u64) {
        let mut latest = lock(&LATEST_FRAME);
        if FRAME_GEN.load(Ordering::Acquire) == generation && latest.is_none() {
            *latest = Some(frame);
        }
    }

    #[cfg(not(windows))]
    extern "C" fn render_gl(width: i32, height: i32, fit: i32) -> i32 {
        catch_unwind(AssertUnwindSafe(|| {
            with_renderer(|slot| {
                let Some(renderer) = slot.as_mut() else {
                    // Once per session: the presenter calls without a renderer (init failed, or
                    // render_gl runs on another thread than init_gl did).
                    if RENDER_ERRORS.load(Ordering::Relaxed) == 0 {
                        note_render_error("render_gl", &"no renderer on this thread (init_gl failed or ran elsewhere)");
                    }
                    return -1;
                };
                if width <= 0 || height <= 0 { return 0; }
                let settings = *lock(&VIDEO_SETTINGS);
                renderer.set_settings(settings);
                // Dither one LSB of the surface the runner described (10-bit, float...).
                let depth = SURFACE_DEPTH.load(Ordering::Acquire);
                if depth != 0 {
                    renderer.set_output_depth(u8::try_from(depth).unwrap_or(u8::MAX));
                }
                // Wayland's own context skips the ~25 glGet* state queries a shared one needs.
                #[cfg(target_os = "linux")]
                renderer.set_exclusive_context(EXCLUSIVE_GL.load(Ordering::Acquire));
                let (fit, flip_y) = split_fit(fit);
                let (w, h) = (width as u32, height as u32);
                let still = picture_still();
                let (frame, handoff, generation) = take_frame_to_draw();
                let Some(frame) = frame else {
                    // macOS never keeps what is on screen: Core Animation hands every draw a
                    // fresh buffer, so "nothing new" would show black.
                    if cfg!(not(target_os = "macos"))
                        && HAS_DRAWN.load(Ordering::Acquire)
                        && last_surface_size() == (w, h)
                    {
                        // Nothing new at the same size: keep what is on screen.
                        return -2;
                    }
                    // Before the first picture, or resized between two pictures (the drawn
                    // hardware picture is already released): present black at the new size
                    // now, and the next picture replaces it within a frame.
                    #[cfg(target_os = "android")]
                    if !HAS_DRAWN.load(Ordering::Acquire) {
                        warm_up_before_first_picture(renderer);
                    }
                    renderer.clear_current_fb(w, h);
                    set_last_surface_size((w, h));
                    return 0;
                };
                // Drawn with no frame lock held: the pump and a close never wait on the GPU.
                let drawn = if flip_y {
                    renderer.render_engine_frame_to_current_fb_flipped(&frame, w, h, fit)
                } else {
                    renderer.render_engine_frame_to_current_fb(&frame, w, h, fit)
                };
                let rc = match drawn {
                    Ok(()) => 1,
                    Err(e) => {
                        note_render_error("render_gl", &e);
                        -1
                    }
                };
                if rc == 1 {
                    set_last_surface_size((w, h));
                    note_drawn(renderer.dynamic_peak_nits(), renderer.draw_info(), handoff);
                }
                // The draw is submitted (the renderer flushes), so the GPU's read fence is on the
                // DMA-BUF and the decoder waits for it before writing the surface again. macOS
                // keeps every picture (CPU frames only) so each redraw of the layer has one.
                let release = cfg!(not(target_os = "macos")) && !still && matches!(frame, EngineFrame::ZeroCopy(_));
                if !release {
                    put_back_frame(frame, generation);
                }
                rc
            })
        })).unwrap_or(-1)
    }

    /// Android: builds the shader programs the session's first picture will need while the GL
    /// thread waits for it, so that picture does not wait for the compiler (seconds on a slow
    /// TV GPU). SDR always; HDR too unless the codec cannot carry it (H.264) or a picture is
    /// already waiting. Each settings / transfer pair is built once
    /// (`EglDmaBufRenderer::warm_up`).
    #[cfg(target_os = "android")]
    fn warm_up_before_first_picture(renderer: &mut EglDmaBufRenderer) {
        let started = Instant::now();
        if let Err(e) = renderer.warm_up(TransferFunction::Sdr) {
            presenter_log(&format!("render warm-up (SDR) skipped: {e}"));
            return;
        }
        // A decoder taking the window for direct output needs no HDR shaders, and waits for
        // this thread to let go of it.
        let picture_waiting = || {
            lock(&PENDING).is_some() || lock(&LATEST_FRAME).is_some() || crate::android_rust_video::direct_requested()
        };
        let may_be_hdr = lock(&SESSION).as_ref().is_none_or(|s| s.handle.state_arc().codec != "h264");
        if may_be_hdr && !picture_waiting() {
            if let Err(e) = renderer.warm_up(TransferFunction::Pq) {
                presenter_log(&format!("render warm-up (HDR) skipped: {e}"));
            }
        }
        let ms = started.elapsed().as_millis();
        if ms >= 1 {
            presenter_log(&format!("render warm-up: {ms} ms before the first picture"));
        }
    }

    #[cfg(not(windows))]
    extern "C" fn shutdown_gl() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            with_renderer(|slot| drop(slot.take()));
            #[cfg(target_os = "linux")]
            EXCLUSIVE_GL.store(false, Ordering::Release);
            set_last_surface_size((0, 0));
            with_window_raw(|w| w.reset_baselines());
            FRAME_GEN.fetch_add(1, Ordering::AcqRel);
            lock(&LATEST_FRAME).take();
            DETECTED_PEAK_NITS.store(0, Ordering::Release);
            // The presenter is gone: the next one describes its own surface.
            SURFACE_DEPTH.store(0, Ordering::Release);
            *lock(&SURFACE) = None;
        }));
    }

    // ------------------------------------------------------------------ Android render thread

    /// android_rust_video.rs: `cb(token)` whenever a new picture is due (`None` clears only if
    /// `token` matches the currently installed wakeup, so a departing GL thread cannot wipe a
    /// newer session's wakeup).
    #[cfg(target_os = "android")]
    pub(crate) fn android_set_wakeup(cb: Option<WakeupFn>, token: usize) {
        set_wakeup(cb, token as *mut c_void);
    }

    /// android_rust_video.rs: a renderer for the EGL context current on its `veylo-gl` thread.
    #[cfg(target_os = "android")]
    pub(crate) fn android_init_gl(egl_display: *mut c_void) -> i32 {
        let rc = init_gl(egl_display);
        if rc == 0 {
            // The `veylo-gl` thread owns its EGL context and does no GL of its own between
            // draws: skip saving and restoring the GL state (~25 glGet* calls) every frame.
            with_renderer(|slot| {
                if let Some(renderer) = slot.as_mut() {
                    renderer.set_exclusive_context(true);
                    // MediaCodec renders into an AImageReader only while this renderer can
                    // sample its AHardwareBuffers (a later draw failure turns it off for good).
                    veylo_player::hwdec::android_image::set_gpu_import_supported(
                        renderer.supports_dmabuf_import(),
                    );
                }
            });
        }
        rc
    }

    /// android_rust_video.rs: when the picture the last `android_render_gl` drew is due
    /// (`CLOCK_MONOTONIC` ns), for `eglPresentationTimeANDROID`; 0 for a redraw.
    #[cfg(target_os = "android")]
    pub(crate) fn android_drawn_due_ns() -> i64 {
        DRAWN_DUE_NS.load(Ordering::Relaxed)
    }

    /// The frame pump's side of Android's timed presentation: the present lead it asks the
    /// engine for and each picture's due time.
    ///
    /// The lead is about SurfaceFlinger's latency (it latches a buffer roughly one refresh
    /// before showing it, after the GPU drew it): 1.5 refreshes plus 8 ms. It stays under
    /// three quarters of the content's frame interval so the engine never hands over two
    /// pictures at once (the pump keeps only the newest), and is 0 while the display's refresh
    /// rate is unknown.
    #[cfg(target_os = "android")]
    struct PumpPacing {
        clock: Arc<veylo_player::sync::MasterClock>,
        last_pts: f64,
        /// Smoothed content frame interval (s; 0: unknown).
        interval: f64,
        lead: f64,
        /// Direct-to-display output's release times, on the refresh grid like the EGL stamps.
        pacer: super::PresentPacer,
    }

    #[cfg(target_os = "android")]
    impl PumpPacing {
        fn new(clock: Arc<veylo_player::sync::MasterClock>) -> Self {
            Self { clock, last_pts: f64::NAN, interval: 0.0, lead: 0.0, pacer: super::PresentPacer::default() }
        }

        /// How far (ns) the picture at `pts` is behind the clock (0 while paused; negative when
        /// handed over ahead of its time).
        fn late_ns(&self, pts: f64) -> i64 {
            if self.clock.is_paused() || !pts.is_finite() {
                return 0;
            }
            let speed = self.clock.speed().max(0.01);
            let late = (self.clock.current_time() - pts) / speed * 1e9;
            if late.is_finite() { late as i64 } else { 0 }
        }

        /// Direct output: the release time for a picture due at `due_ns`, put on the display's
        /// refresh grid ([`super::PresentPacer`]); `due_ns` itself without a grid or a stamp.
        fn release_ns(&mut self, due_ns: i64, now_ns: i64) -> i64 {
            let ms = f32::from_bits(HOST_REFRESH_MS_BITS.load(Ordering::Relaxed));
            self.pacer.set_refresh_hz(if ms > 0.0 { 1000.0 / ms } else { 0.0 });
            match self.pacer.stamp(due_ns, now_ns) {
                Some(stamp) => {
                    self.pacer.stamped(stamp);
                    stamp
                }
                None => due_ns,
            }
        }

        /// `pts`'s due time on `CLOCK_MONOTONIC` (ns), after updating the lead.
        fn due_ns(&mut self, pts: f64) -> i64 {
            let step = pts - self.last_pts;
            // Steps outside 2..250 ms (a seek, a gap, a reordered picture) leave it as it is,
            // and so does a step over the gap of a superseded or dropped picture (2+ intervals).
            if step.is_finite() && step > 0.002 && step < 0.25 {
                if self.interval <= 0.0 || step < self.interval * 0.6 {
                    self.interval = step;
                } else if step < self.interval * 1.6 {
                    self.interval = self.interval * 0.9 + step * 0.1;
                }
            }
            self.last_pts = pts;
            // The lead only helps where the GL thread can stamp the swap with its due time;
            // without it the picture would just show early.
            // Direct output's releaseOutputBufferAtTime is a stamp too.
            let stamping = crate::android_rust_video::PRESENT_STAMPING.load(Ordering::Relaxed)
                || veylo_player::hwdec::direct_output::direct_active();
            let refresh_ms = f32::from_bits(HOST_REFRESH_MS_BITS.load(Ordering::Relaxed));
            // The interval is in media seconds; the lead is wall time.
            let speed = self.clock.speed();
            let wall_interval = if speed > 0.0 { self.interval / speed } else { self.interval };
            let lead = if stamping { super::present_lead_secs(f64::from(refresh_ms), wall_interval) } else { 0.0 };
            if (lead - self.lead).abs() > 0.0005 {
                self.lead = lead;
                self.clock.set_present_lead(lead);
            }
            let due_in = self.clock.due_in(pts);
            veylo_player::time::host_clock_ns().saturating_add((due_in * 1e9) as i64)
        }
    }

    /// Direct-to-display output: a picture still in its MediaCodec output buffer is released to
    /// the display at its due time (on the refresh grid) with `releaseOutputBufferAtTime`, or
    /// without rendering when it is more than `LATE_DROP_NS` late; it never reaches the GL thread
    /// (which has let go of the window). Every other picture comes back.
    #[cfg(target_os = "android")]
    fn present_direct(pace: &mut PumpPacing, mut frame: EngineFrame, due_ns: i64) -> Option<EngineFrame> {
        use veylo_player::hwdec::direct_output::{note_late, release_for, Release};
        let lease = match &mut frame {
            EngineFrame::ZeroCopy(zc) => zc.dmabuf.direct.take(),
            EngineFrame::Cpu(_) => None,
        };
        let Some(lease) = lease else { return Some(frame) };
        drop(frame);
        let now = veylo_player::time::host_clock_ns();
        match release_for(due_ns, pace.late_ns(lease.pts_secs()), now) {
            // Dropping the lease releases the buffer unrendered.
            Release::Drop => note_late(),
            Release::At(at) => {
                let at = pace.release_ns(at, now).max(now);
                lease.present_at(at);
            }
        }
        None
    }

    /// android_rust_video.rs: draws into the current EGL window surface (see `render_gl`).
    #[cfg(target_os = "android")]
    pub(crate) fn android_render_gl(width: i32, height: i32, fit: i32) -> i32 {
        render_gl(width, height, fit)
    }

    /// android_rust_video.rs: drops the renderer while its context is still current.
    #[cfg(target_os = "android")]
    pub(crate) fn android_shutdown_gl() {
        shutdown_gl();
    }

    #[cfg(target_os = "android")]
    pub(crate) fn android_report_present(sample: &VeyloPresentSample) {
        report_present(sample);
    }

    #[cfg(target_os = "android")]
    pub(crate) fn android_report_surface(info: &VeyloSurfaceInfo) {
        report_surface(info);
    }

    /// android_rust_video.rs: the display's refresh rate in Hz (`VeyloVideo.kt`, at attach and
    /// on every display change); 0 or nonsense means unknown.
    #[cfg(target_os = "android")]
    pub(crate) fn android_set_display_refresh(hz: f32) {
        let ms = if hz.is_finite() && (10.0..=500.0).contains(&hz) { 1000.0 / hz } else { 0.0 };
        HOST_REFRESH_MS_BITS.store(ms.to_bits(), Ordering::Relaxed);
    }

    // ------------------------------------------------------------------ Windows presenter

    /// Windows: the Direct3D 11 presenter `video_window.cpp` drives through
    /// [`veylo_rust_player_win_presenter`], in one of two modes:
    ///
    /// - window: a flip-model swap chain on the see-through top-level window (HDR10 when allowed),
    ///   drawn by a `veylo-d3d11` thread that sleeps until a picture, a resize or a colour change
    ///   is due;
    /// - texture: a shared BGRA8 texture Flutter samples, drawn on Flutter's raster thread in
    ///   `texture_frame` after `cb(user)` (from `set_texture_wakeup`) announced a new picture.
    ///
    /// The structs mirror `video_window.h` (which static_asserts the same layout).
    #[cfg(windows)]
    pub(crate) mod win {
        use super::{
            fit_mode, lock, monotonic_ns, note_drawn, read_sized, report_present, report_surface, set_wakeup,
            WakeupFn, HAS_DRAWN, LATEST_FRAME, PENDING, SURFACE, DETECTED_PEAK_NITS, VIDEO_SETTINGS,
        };
        use super::super::{VeyloPresentSample, VeyloSurfaceInfo, SURFACE_PATH_WINDOWS_TEXTURE, SURFACE_PATH_WINDOWS_WINDOW};
        use std::ffi::c_void;
        use std::mem::{offset_of, size_of};
        use std::panic::{catch_unwind, AssertUnwindSafe};
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{Condvar, Mutex};
        use std::thread::JoinHandle;
        use std::time::{Duration, Instant};
        use veylo_player::engine::EngineFrame;
        use veylo_player::render::d3d11::{D3d11Renderer, HdrSurfaceState};
        use veylo_player::TransferFunction;

        #[repr(C)]
        #[derive(Clone, Copy, Debug)]
        pub struct VeyloWinSharedTex {
            pub size: u32,
            /// DXGI shared handle of a BGRA8 texture (D3D11_RESOURCE_MISC_SHARED).
            pub shared_handle: *mut c_void,
            pub width: i32,
            pub height: i32,
            pub visible_w: i32,
            pub visible_h: i32,
        }

        #[repr(C)]
        #[derive(Clone, Copy, Debug, Default)]
        pub struct VeyloWinColorReq {
            pub size: u32,
            /// 0 or 1.
            pub hdr: i32,
            /// 0 SDR, 1 PQ, 2 HLG.
            pub transfer: i32,
            /// 0 auto, 1 BT.709, 2 Display P3.
            pub gamut: i32,
        }

        #[repr(C)]
        #[derive(Clone, Copy, Debug, Default)]
        pub struct VeyloWinColorRes {
            pub size: u32,
            pub hdr_active: u8,
            pub p3_active: u8,
            pub wide_gamut: u8,
            pub _pad: u8,
            /// 0 SDR, 1 PQ, 2 HLG.
            pub transfer: i32,
        }

        #[repr(C)]
        #[derive(Clone, Copy, Debug, Default)]
        pub struct VeyloWinPicture {
            pub size: u32,
            pub hdr: u8,
            pub _pad: [u8; 3],
            /// 0 SDR, 1 PQ, 2 HLG.
            pub transfer: i32,
            pub peak_nits: i32,
            pub frames_presented: i64,
        }

        /// The presenter vtable (`VeyloRustWinPresenter` in video_window.h).
        #[repr(C)]
        pub struct VeyloRustWinPresenter {
            /// Layout version (1).
            pub version: u32,
            pub attach_window: extern "C" fn(*mut c_void, u64, u32) -> i32,
            pub attach_texture: extern "C" fn(u64) -> i32,
            pub set_texture_wakeup: extern "C" fn(Option<WakeupFn>, *mut c_void),
            pub texture_frame: extern "C" fn(i32, i32, *mut VeyloWinSharedTex) -> i32,
            pub set_size: extern "C" fn(i32, i32),
            pub set_fit: extern "C" fn(i32),
            pub set_color: extern "C" fn(*const VeyloWinColorReq, *mut VeyloWinColorRes),
            pub display_changed: extern "C" fn(),
            pub refresh: extern "C" fn(*mut VeyloWinPicture),
            pub detach: extern "C" fn(u32) -> i32,
        }

        // video_window.h's static_asserts (the presenter ABI is 64-bit only).
        const _: () = assert!(size_of::<*mut c_void>() == 8);
        const _: () = assert!(size_of::<VeyloWinSharedTex>() == 32);
        const _: () = assert!(offset_of!(VeyloWinSharedTex, shared_handle) == 8);
        const _: () = assert!(offset_of!(VeyloWinSharedTex, width) == 16);
        const _: () = assert!(offset_of!(VeyloWinSharedTex, height) == 20);
        const _: () = assert!(offset_of!(VeyloWinSharedTex, visible_w) == 24);
        const _: () = assert!(offset_of!(VeyloWinSharedTex, visible_h) == 28);
        const _: () = assert!(size_of::<VeyloWinColorReq>() == 16);
        const _: () = assert!(offset_of!(VeyloWinColorReq, hdr) == 4);
        const _: () = assert!(offset_of!(VeyloWinColorReq, transfer) == 8);
        const _: () = assert!(offset_of!(VeyloWinColorReq, gamut) == 12);
        const _: () = assert!(size_of::<VeyloWinColorRes>() == 12);
        const _: () = assert!(offset_of!(VeyloWinColorRes, hdr_active) == 4);
        const _: () = assert!(offset_of!(VeyloWinColorRes, p3_active) == 5);
        const _: () = assert!(offset_of!(VeyloWinColorRes, wide_gamut) == 6);
        const _: () = assert!(offset_of!(VeyloWinColorRes, transfer) == 8);
        const _: () = assert!(size_of::<VeyloWinPicture>() == 24);
        const _: () = assert!(offset_of!(VeyloWinPicture, hdr) == 4);
        const _: () = assert!(offset_of!(VeyloWinPicture, transfer) == 8);
        const _: () = assert!(offset_of!(VeyloWinPicture, peak_nits) == 12);
        const _: () = assert!(offset_of!(VeyloWinPicture, frames_presented) == 16);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, attach_window) == 8);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, attach_texture) == 16);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, set_texture_wakeup) == 24);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, texture_frame) == 32);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, set_size) == 40);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, set_fit) == 48);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, set_color) == 56);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, display_changed) == 64);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, refresh) == 72);
        const _: () = assert!(offset_of!(VeyloRustWinPresenter, detach) == 80);
        const _: () = assert!(size_of::<VeyloRustWinPresenter>() == 88);

        static PRESENTER: VeyloRustWinPresenter = VeyloRustWinPresenter {
            version: 1,
            attach_window,
            attach_texture,
            set_texture_wakeup,
            texture_frame,
            set_size,
            set_fit,
            set_color,
            display_changed,
            refresh,
            detach,
        };

        /// The Windows presenter (`attachRust` in video_window.cpp).
        #[no_mangle]
        pub extern "C" fn veylo_rust_player_win_presenter() -> *const VeyloRustWinPresenter {
            &PRESENTER
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Mode {
            Detached,
            Window,
            Texture,
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        struct ColorReq {
            hdr: bool,
            transfer: TransferFunction,
        }

        /// What the window thread is asked to do, guarded by [`CTL`] and signalled on [`CV`].
        struct Ctl {
            mode: Mode,
            /// The window thread should let go and end.
            stop: bool,
            /// The window thread has ended (renderer and swap chain released).
            exited: bool,
            /// Something to draw (a picture, a resize, a fit or settings change).
            dirty: bool,
            /// Physical pixels of the window or texture (0: not known yet).
            size: (u32, u32),
            fit: i32,
            /// The colour asked for last (re-applied after a display change).
            color: Option<ColorReq>,
            color_seq: u64,
            color_done: u64,
            display_changed: bool,
        }

        static CTL: Mutex<Ctl> = Mutex::new(Ctl {
            mode: Mode::Detached,
            stop: false,
            exited: true,
            dirty: false,
            size: (0, 0),
            fit: 0,
            color: None,
            color_seq: 0,
            color_done: 0,
            display_changed: false,
        });
        static CV: Condvar = Condvar::new();
        /// The window mode's `veylo-d3d11` thread.
        static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);

        /// The texture mode's presenter, used by Flutter's raster thread in `texture_frame`.
        struct TextureState {
            renderer: D3d11Renderer,
            last_size: (u32, u32),
            commit_seq: u64,
        }
        static TEXTURE: Mutex<Option<TextureState>> = Mutex::new(None);
        /// `cb(user)`: Flutter's MarkTextureFrameAvailable for the texture mode.
        static TEXTURE_WAKE: Mutex<(Option<WakeupFn>, usize)> = Mutex::new((None, 0));

        /// The output surface after the last colour change (window mode).
        static SURFACE_STATE: Mutex<Option<HdrSurfaceState>> = Mutex::new(None);
        /// Pictures presented since the last attach.
        static FRAMES: AtomicU64 = AtomicU64::new(0);

        /// How long `set_color` waits for the window thread to switch the swap chain.
        const COLOR_TIMEOUT: Duration = Duration::from_millis(1500);
        /// How long an attach waits for an earlier presenter to end.
        const ATTACH_DETACH_TIMEOUT_MS: u32 = 250;

        fn transfer_from_code(code: i32) -> TransferFunction {
            match code { 1 => TransferFunction::Pq, 2 => TransferFunction::Hlg, _ => TransferFunction::Sdr }
        }

        fn transfer_code(t: TransferFunction) -> i32 {
            match t { TransferFunction::Sdr => 0, TransferFunction::Pq => 1, TransferFunction::Hlg => 2 }
        }

        /// Handles the messages other threads sent to this thread's windows: DXGI sends some to
        /// the swap chain's window (owned by the platform thread) and waits for them.
        fn pump_sent_messages() {
            use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_NOREMOVE, PM_QS_SENDMESSAGE};
            let mut msg = MSG::default();
            // SAFETY: plain message peek into an owned MSG; PM_NOREMOVE leaves posted messages.
            let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE | PM_QS_SENDMESSAGE) };
        }

        /// Calls the texture mode's frame callback (holding the lock, so a replaced one is never
        /// called again).
        fn wake_texture() {
            let wake = lock(&TEXTURE_WAKE);
            if let (Some(cb), user) = *wake { cb(user as *mut c_void); }
        }

        /// The player's wakeup while a presenter is attached: a new picture or new settings.
        extern "C" fn win_wake(_: *mut c_void) {
            let _ = catch_unwind(|| {
                let mode = {
                    let mut c = lock(&CTL);
                    c.dirty = true;
                    c.mode
                };
                CV.notify_all();
                if mode == Mode::Texture { wake_texture(); }
            });
        }

        /// Marks a redraw (a resize, a fit or a display change) and wakes whoever draws.
        fn redraw(change: impl FnOnce(&mut Ctl)) {
            let mode = {
                let mut c = lock(&CTL);
                change(&mut c);
                c.dirty = true;
                c.mode
            };
            CV.notify_all();
            if mode == Mode::Texture { wake_texture(); }
        }

        fn report_surface_state(path: u8, state: &HdrSurfaceState) {
            let info = VeyloSurfaceInfo {
                size: size_of::<VeyloSurfaceInfo>() as u32,
                depth: state.depth.max(8) as i32,
                transfer: transfer_code(state.transfer),
                peak_nits: if state.peak_nits.is_finite() && state.peak_nits > 0.0 { state.peak_nits as u32 } else { 0 },
                path,
                color_management: u8::from(path == SURFACE_PATH_WINDOWS_WINDOW),
                presentation_feedback: 0,
                hdr_active: u8::from(state.hdr_active),
                p3_active: 0,
                wide_gamut: u8::from(state.wide_gamut || state.hdr_active),
                can_pq: u8::from(state.hdr_active),
                can_hlg: 0,
                can_p3: 0,
                rejected_descriptions: 0,
            };
            report_surface(&info);
        }

        fn report_sample(rc: i32, commit_seq: u64, start: i64, end: i64, swap_end: i64) {
            let sample = VeyloPresentSample {
                size: size_of::<VeyloPresentSample>() as u32,
                rc,
                commit_seq,
                render_start_ns: start,
                render_end_ns: end,
                swap_end_ns: swap_end,
            };
            report_present(&sample);
        }

        /// Draws the newest picture into `renderer` at `size`: `1` drew, `0` cleared (before the
        /// first picture), `-2` nothing new at the size drawn last (unless `force`), `-1` error.
        /// The caller presents when the result is not negative.
        fn draw(renderer: &mut D3d11Renderer, size: (u32, u32), fit: i32, force: bool, last_size: &mut (u32, u32)) -> i32 {
            let (w, h) = size;
            renderer.set_settings(*lock(&VIDEO_SETTINGS));
            let mut latest = lock(&LATEST_FRAME);
            let mut handoff = None;
            if let Some((frame, at)) = lock(&PENDING).take() {
                handoff = Some(at.elapsed());
                *latest = Some(frame);
            }
            let Some(frame) = latest.as_ref() else {
                if !force && HAS_DRAWN.load(Ordering::Acquire) && *last_size == size {
                    return -2;
                }
                if renderer.clear(w, h).is_err() { return -1; }
                *last_size = size;
                return 0;
            };
            // Windows pictures are CPU frames (DMA-BUFs exist on Linux only); they stay in
            // LATEST_FRAME, so a resize or a settings change redraws the shown one.
            let rc = match frame {
                EngineFrame::Cpu(f) => match renderer.render_frame(f, w, h, fit_mode(fit)) {
                    Ok(()) => 1,
                    Err(_) => -1,
                },
                EngineFrame::ZeroCopy(_) => -1,
            };
            if rc == 1 {
                *last_size = size;
                note_drawn(None, renderer.draw_info(), handoff);
            }
            rc
        }

        /// Applies `req` (SDR when none was asked for yet) to the window's swap chain.
        fn apply_color(renderer: &mut D3d11Renderer, req: Option<ColorReq>) {
            let req = req.unwrap_or(ColorReq { hdr: false, transfer: TransferFunction::Sdr });
            let state = renderer.set_hdr_output(req.hdr, req.transfer);
            *lock(&SURFACE_STATE) = Some(state);
            report_surface_state(SURFACE_PATH_WINDOWS_WINDOW, &state);
        }

        /// The window mode's `veylo-d3d11` thread: draws and presents whenever asked, then
        /// releases the renderer (and its swap chain) on this thread.
        fn window_thread(mut renderer: D3d11Renderer) {
            let mut last_size = (0u32, 0u32);
            let mut commit_seq = 0u64;
            loop {
                let mut c = lock(&CTL);
                while !c.stop && !c.dirty && c.color_seq == c.color_done && !c.display_changed {
                    c = CV.wait(c).unwrap_or_else(|p| p.into_inner());
                }
                if c.stop { break; }
                let (size, fit, color) = (c.size, c.fit, c.color);
                let color_job = (c.color_seq != c.color_done).then_some(c.color_seq);
                let display = std::mem::take(&mut c.display_changed);
                c.dirty = false;
                drop(c);

                let _ = catch_unwind(AssertUnwindSafe(|| {
                    let mut force = false;
                    if color_job.is_some() || display {
                        // A display change can turn Windows HDR on or off: ask again.
                        apply_color(&mut renderer, color);
                        force = true;
                    }
                    if let Some(seq) = color_job {
                        let mut c = lock(&CTL);
                        c.color_done = c.color_done.max(seq);
                        drop(c);
                        CV.notify_all();
                    }
                    if size.0 == 0 || size.1 == 0 { return; }
                    let start = monotonic_ns();
                    let mut rc = draw(&mut renderer, size, fit, force, &mut last_size);
                    let end = monotonic_ns();
                    if rc >= 0 && renderer.present().is_err() { rc = -1; }
                    let swap_end = monotonic_ns();
                    if rc == -2 { return; }
                    let seq = if rc >= 0 { commit_seq += 1; commit_seq } else { 0 };
                    report_sample(rc, seq, start, end, swap_end);
                    if rc == 1 { FRAMES.fetch_add(1, Ordering::AcqRel); }
                }));
            }
            // Released here, on the thread that presented (DXGI may message the platform thread,
            // which `detach` callers keep pumping).
            drop(renderer);
            lock(&CTL).exited = true;
            CV.notify_all();
        }

        /// Stops whatever presenter is attached, waiting up to `timeout_ms` for the window
        /// thread; `-1` while it is still busy (call again), `0` once everything is released.
        fn detach_inner(timeout_ms: u32) -> i32 {
            // No more wakeups into this presenter, nor frame callbacks into Flutter.
            set_wakeup(None, std::ptr::null_mut());
            *lock(&TEXTURE_WAKE) = (None, 0);
            lock(&CTL).stop = true;
            CV.notify_all();
            // The texture renderer: waits for a `texture_frame` in flight.
            drop(lock(&TEXTURE).take());
            let mut thread = lock(&THREAD);
            if thread.is_some() {
                let deadline = Instant::now() + Duration::from_millis(u64::from(timeout_ms));
                let mut c = lock(&CTL);
                while !c.exited {
                    let now = Instant::now();
                    if now >= deadline { break; }
                    c = CV.wait_timeout(c, deadline - now).map(|(g, _)| g).unwrap_or_else(|p| p.into_inner().0);
                }
                let exited = c.exited;
                drop(c);
                if !exited { return -1; }
                if let Some(handle) = thread.take() { let _ = handle.join(); }
            }
            drop(thread);
            {
                let mut c = lock(&CTL);
                c.mode = Mode::Detached;
                c.dirty = false;
                c.display_changed = false;
                c.color_done = c.color_seq;
            }
            CV.notify_all();
            *lock(&SURFACE_STATE) = None;
            *lock(&SURFACE) = None;
            lock(&LATEST_FRAME).take();
            DETECTED_PEAK_NITS.store(0, Ordering::Release);
            0
        }

        /// Readies the shared state for a new presenter in `mode` (the old one is gone).
        fn begin(mode: Mode) {
            let mut c = lock(&CTL);
            c.mode = mode;
            c.stop = false;
            c.exited = mode != Mode::Window;
            c.dirty = true;
            c.size = (0, 0);
            c.color = None;
            c.color_done = c.color_seq;
            c.display_changed = false;
            drop(c);
            *lock(&SURFACE_STATE) = None;
            FRAMES.store(0, Ordering::Release);
        }

        extern "C" fn attach_window(hwnd: *mut c_void, adapter_luid: u64, flags: u32) -> i32 {
            catch_unwind(AssertUnwindSafe(|| {
                if detach_inner(ATTACH_DETACH_TIMEOUT_MS) < 0 { return -3; }
                if hwnd.is_null() { return -1; }
                // Created here, on the thread that owns `hwnd`: creating the swap chain sends
                // messages to the window, which a thread blocked waiting on another could not
                // answer. The renderer then moves to its own thread.
                let renderer = match D3d11Renderer::new_for_hwnd(hwnd, (adapter_luid != 0).then_some(adapter_luid), flags & 1 != 0) {
                    Ok(r) => r,
                    Err(_) => return -1,
                };
                begin(Mode::Window);
                let spawned = std::thread::Builder::new()
                    .name("veylo-d3d11".into())
                    .spawn(move || window_thread(renderer));
                match spawned {
                    Ok(handle) => *lock(&THREAD) = Some(handle),
                    Err(_) => {
                        let mut c = lock(&CTL);
                        c.mode = Mode::Detached;
                        c.exited = true;
                        return -1;
                    }
                }
                report_surface_state(SURFACE_PATH_WINDOWS_WINDOW, &HdrSurfaceState { depth: 8, ..HdrSurfaceState::default() });
                set_wakeup(Some(win_wake), std::ptr::null_mut());
                0
            })).unwrap_or(-1)
        }

        extern "C" fn attach_texture(adapter_luid: u64) -> i32 {
            catch_unwind(AssertUnwindSafe(|| {
                if detach_inner(ATTACH_DETACH_TIMEOUT_MS) < 0 { return -3; }
                let renderer = match D3d11Renderer::new_for_shared_texture((adapter_luid != 0).then_some(adapter_luid)) {
                    Ok(r) => r,
                    Err(_) => return -1,
                };
                begin(Mode::Texture);
                *lock(&TEXTURE) = Some(TextureState { renderer, last_size: (0, 0), commit_seq: 0 });
                report_surface_state(SURFACE_PATH_WINDOWS_TEXTURE, &HdrSurfaceState { depth: 8, ..HdrSurfaceState::default() });
                set_wakeup(Some(win_wake), std::ptr::null_mut());
                0
            })).unwrap_or(-1)
        }

        extern "C" fn set_texture_wakeup(cb: Option<WakeupFn>, user: *mut c_void) {
            let _ = catch_unwind(|| {
                *lock(&TEXTURE_WAKE) = (cb, user as usize);
                // A picture already waiting: Flutter asks for it now.
                if cb.is_some() && lock(&PENDING).is_some() { wake_texture(); }
            });
        }

        extern "C" fn texture_frame(width: i32, height: i32, out: *mut VeyloWinSharedTex) -> i32 {
            catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: the runner passes its own VeyloWinSharedTex (or null).
                let Some(mut frame) = (unsafe { read_sized(out) }) else { return -1 };
                let (asked, fit) = {
                    let c = lock(&CTL);
                    (c.size, c.fit)
                };
                // Flutter's texture size; the last setSize when Flutter gives none.
                let size = if width > 0 && height > 0 { (width as u32, height as u32) } else { asked };
                if size.0 == 0 || size.1 == 0 { return -1; }
                let mut slot = lock(&TEXTURE);
                let Some(t) = slot.as_mut() else { return -1 };
                let force = t.renderer.shared_handle().is_none();
                let start = monotonic_ns();
                let mut rc = draw(&mut t.renderer, size, fit, force, &mut t.last_size);
                let end = monotonic_ns();
                if rc >= 0 && t.renderer.present().is_err() { rc = -1; }
                let swap_end = monotonic_ns();
                if rc != -2 {
                    let seq = if rc >= 0 { t.commit_seq += 1; t.commit_seq } else { 0 };
                    report_sample(rc, seq, start, end, swap_end);
                }
                if rc == 1 { FRAMES.fetch_add(1, Ordering::AcqRel); }
                if rc == -1 { return -1; }
                let Some((handle, w, h)) = t.renderer.shared_handle() else { return -1 };
                let (w, h) = (i32::try_from(w).unwrap_or(i32::MAX), i32::try_from(h).unwrap_or(i32::MAX));
                frame.shared_handle = handle;
                frame.width = w;
                frame.height = h;
                frame.visible_w = w;
                frame.visible_h = h;
                // SAFETY: `out` is the runner's struct, at least this build's size (read_sized).
                unsafe { out.write_unaligned(frame) };
                i32::from(rc >= 0)
            })).unwrap_or(-1)
        }

        extern "C" fn set_size(width: i32, height: i32) {
            let _ = catch_unwind(|| {
                if width <= 0 || height <= 0 { return; }
                redraw(|c| c.size = (width as u32, height as u32));
            });
        }

        extern "C" fn set_fit(fit: i32) {
            let _ = catch_unwind(|| redraw(|c| c.fit = fit.clamp(0, 2)));
        }

        extern "C" fn set_color(req: *const VeyloWinColorReq, res: *mut VeyloWinColorRes) {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: the runner passes its own structs (or null).
                let req = unsafe { read_sized(req) }.unwrap_or_default();
                let asked = ColorReq { hdr: req.hdr != 0, transfer: transfer_from_code(req.transfer) };
                let seq = {
                    let mut c = lock(&CTL);
                    if c.mode == Mode::Window && !c.stop {
                        c.color = Some(asked);
                        c.color_seq += 1;
                        Some(c.color_seq)
                    } else {
                        None
                    }
                };
                let state = match seq {
                    Some(seq) => {
                        CV.notify_all();
                        // The window thread switches the swap chain; DXGI may message this
                        // (the window's) thread meanwhile, so sent messages are handled.
                        let deadline = Instant::now() + COLOR_TIMEOUT;
                        loop {
                            let c = lock(&CTL);
                            if c.color_done >= seq || c.stop || c.exited { break; }
                            let (c, _) = CV.wait_timeout(c, Duration::from_millis(5)).unwrap_or_else(|p| p.into_inner());
                            drop(c);
                            pump_sent_messages();
                            if Instant::now() >= deadline { break; }
                        }
                        lock(&SURFACE_STATE).unwrap_or_default()
                    }
                    // The shared texture is always SDR (BGRA8).
                    None => HdrSurfaceState::default(),
                };
                // SAFETY: the runner passes its own VeyloWinColorRes (or null).
                if let Some(mut out) = unsafe { read_sized(res) } {
                    out.hdr_active = u8::from(state.hdr_active);
                    out.p3_active = 0;
                    out.wide_gamut = u8::from(state.wide_gamut || state.hdr_active);
                    out._pad = 0;
                    out.transfer = if state.hdr_active { transfer_code(state.transfer) } else { 0 };
                    // SAFETY: at least this build's size (read_sized).
                    unsafe { res.write_unaligned(out) };
                }
            }));
        }

        extern "C" fn display_changed() {
            let _ = catch_unwind(|| redraw(|c| c.display_changed = c.mode == Mode::Window));
        }

        extern "C" fn refresh(out: *mut VeyloWinPicture) {
            let _ = catch_unwind(AssertUnwindSafe(|| {
                // SAFETY: the runner passes its own VeyloWinPicture (or null).
                let Some(mut picture) = (unsafe { read_sized(out) }) else { return };
                // Never waits on the window thread: its state lock is only held for a copy.
                let state = lock(&SURFACE_STATE).unwrap_or_default();
                picture.hdr = u8::from(state.hdr_active);
                picture._pad = [0; 3];
                picture.transfer = if state.hdr_active { transfer_code(state.transfer) } else { 0 };
                picture.peak_nits =
                    if state.peak_nits.is_finite() && state.peak_nits > 0.0 { state.peak_nits as i32 } else { 0 };
                picture.frames_presented = i64::try_from(FRAMES.load(Ordering::Acquire)).unwrap_or(i64::MAX);
                // SAFETY: at least this build's size (read_sized).
                unsafe { out.write_unaligned(picture) };
            }));
        }

        extern "C" fn detach(timeout_ms: u32) -> i32 {
            catch_unwind(|| detach_inner(timeout_ms)).unwrap_or(-1)
        }
    }

    // ------------------------------------------------------------------ session lifecycle

    /// Ends `session`: stops and joins the engine, then the frame pump (which ends with the
    /// engine's frame channel), and forgets every picture so nothing stale is drawn.
    fn shut_down(session: ActiveSession) {
        let ActiveSession { handle, pump, temp_files, .. } = session;
        handle.join();
        if let Some(pump) = pump { let _ = pump.join(); }
        clear_frames();
        for file in temp_files { let _ = std::fs::remove_file(file); }
        // The decoder's and the frames' buffers are gone: hand the pooled planes and the
        // allocator's free arenas back to the OS soon, off this (the next open's) path, unless
        // a new session opens first and can reuse them.
        let _ = schedule_trim();
    }

    fn clear_frames() {
        // First, so a picture render_gl is drawing right now is not put back afterwards.
        FRAME_GEN.fetch_add(1, Ordering::AcqRel);
        lock(&PENDING).take();
        lock(&LATEST_FRAME).take();
        // The next view draws black until the next session's first picture (with HAS_DRAWN
        // false render_gl presents at any size, so the render thread's LAST_SURFACE_SIZE needs
        // no reset from here).
        HAS_DRAWN.store(false, Ordering::Release);
        DETECTED_PEAK_NITS.store(0, Ordering::Release);
        PICTURE_STILL.store(true, Ordering::Release);
    }

    fn close_active(expected_session: Option<u64>) -> bool {
        if expected_session.is_none() {
            OPEN_EPOCH.fetch_add(1, Ordering::AcqRel);
        }
        let _life = lock(&LIFECYCLE);
        let old = {
            let mut guard = lock(&SESSION);
            if let Some(want) = expected_session {
                if guard.as_ref().is_none_or(|s| s.id != want) {
                    return false;
                }
            }
            guard.take()
        };
        let had = old.is_some();
        if let Some(old) = old { shut_down(old); }
        clear_frames();
        reset_present_diagnostics();
        // Let the view draw black instead of the last picture.
        wake();
        had
    }

    /// Why an engine error lets libmpv take over, as a short code for Dart.
    fn error_kind(e: &PlayerError) -> &'static str {
        match e {
            PlayerError::UnsupportedCodec(_) => "unsupported_codec",
            PlayerError::Demux(_) => "demux",
            PlayerError::HwDec(_) => "hwdec",
            PlayerError::Network(_) => "network",
            PlayerError::Io(_) => "io",
            PlayerError::Bitstream(_) => "bitstream",
            PlayerError::Audio(_) => "audio",
            PlayerError::Render(_) => "render",
            PlayerError::Subtitle(_) => "subtitle",
            PlayerError::EndOfStream => "end_of_stream",
        }
    }

    fn redact(msg: &str) -> String { crate::backend::redact_diagnostic(msg) }

    /// The answer to an open that a newer open or a close superseded.
    fn superseded_open(temp_files: Vec<PathBuf>) -> Value {
        for file in temp_files { let _ = std::fs::remove_file(file); }
        json!({ "opened": false, "fallback": false, "reason": "closed" })
    }

    /// Starts `config` as the active session, closing any previous one first.
    ///
    /// `LIFECYCLE` is held only to retire the old session and to install the new one, never
    /// across [`PlayerEngine::start`] (network open, probing, decoder setup): a Back press or a
    /// newer open never waits behind a slow source. Every open and unconditional close bumps
    /// [`OPEN_EPOCH`], so an engine that finishes starting after it was superseded is stopped
    /// (outside the lock) instead of taking over.
    fn open_session(config: EngineConfig, temp_files: Vec<PathBuf>, epoch: u64) -> Value {
        let is_current = || OPEN_EPOCH.load(Ordering::Acquire) == epoch;
        {
            let _life = lock(&LIFECYCLE);
            if !is_current() {
                return superseded_open(temp_files);
            }
            // Taken first so SESSION is not held while the old engine is joined (render_gl asks it).
            let old = lock(&SESSION).take();
            if let Some(old) = old { shut_down(old); }
            // Opening: keep the warm plane pool for this session.
            cancel_trim();
            clear_frames();
            reset_present_diagnostics();
        }
        let started = PlayerEngine::start(config);
        if !is_current() {
            // Superseded while starting: a failure is no reason to fall back any more.
            if let Ok((handle, _, _)) = started { handle.join(); }
            return superseded_open(temp_files);
        }
        let (handle, frame_rx, _state_rx) = match started {
            Ok(parts) => parts,
            Err(e) => {
                for file in temp_files { let _ = std::fs::remove_file(file); }
                // Every start failure (no hardware decoder, a container or codec it does not
                // know, a stream its HTTP reader cannot open) is worth a try with libmpv.
                return json!({
                    "opened": false,
                    "fallback": true,
                    "kind": error_kind(&e),
                    "reason": redact(&e.to_string()),
                });
            }
        };
        let life = lock(&LIFECYCLE);
        if !is_current() {
            // A close or a newer open got in between the check above and the lock. The engine is
            // stopped first (cheap, no wait) and joined once the lock is released.
            handle.stop();
            drop(life);
            handle.join();
            return superseded_open(temp_files);
        }
        // Nothing else installs a session for this epoch, but never leak one if it did.
        let other = lock(&SESSION).take();
        if let Some(other) = other { shut_down(other); }
        // `_state_rx` is dropped: the engine keeps a drain receiver of its own (and stops copying
        // states into it once nobody reads), Dart reads `handle.state_arc()` snapshots and the
        // pump follows the published state through a `StateWatch`.
        let mut still = StillWatch::new(handle.state_watch());
        #[cfg(target_os = "android")]
        let mut pace = PumpPacing::new(handle.clock());
        let pump = std::thread::Builder::new()
            .name("veylo-frame-pump".into())
            .spawn(move || {
                loop {
                    still.check();
                    let mut frame = match frame_rx.recv_timeout(STILL_WATCH_INTERVAL) {
                        Ok(frame) => frame,
                        Err(e) if e.is_timeout() => continue,
                        Err(_) => break,
                    };
                    // Only the newest picture matters; the others count as superseded.
                    while let Ok(newer) = frame_rx.try_recv() {
                        frame = newer;
                        SUPERSEDED.fetch_add(1, Ordering::Relaxed);
                    }
                    #[cfg(target_os = "android")]
                    let due_ns = pace.due_ns(frame.pts_secs());
                    // Direct-to-display pictures go to the display from here.
                    #[cfg(target_os = "android")]
                    let Some(frame) = present_direct(&mut pace, frame, due_ns) else { continue };
                    let mut slot = lock(&PENDING);
                    #[cfg(target_os = "android")]
                    PENDING_DUE_NS.store(due_ns, Ordering::Relaxed);
                    let undrawn = slot.replace((frame, Instant::now()));
                    drop(slot);
                    if undrawn.is_some() { SUPERSEDED.fetch_add(1, Ordering::Relaxed); }
                    // Released outside the lock.
                    drop(undrawn);
                    wake();
                }
            });
        let pump = match pump {
            Ok(pump) => pump,
            Err(e) => {
                handle.join();
                for file in temp_files { let _ = std::fs::remove_file(file); }
                return json!({ "opened": false, "fallback": true, "kind": "io", "reason": redact(&e.to_string()) });
            }
        };
        let id = SESSION_SEQ.fetch_add(1, Ordering::Relaxed);
        // Revisions before the state they describe: a newer state only makes the next poll full.
        let (rev, meta_rev) = (handle.state_rev(), handle.meta_rev());
        let st = handle.state_arc();
        note_state(&st, None);
        let presenter = PresenterSnapshot::current();
        let state = state_to_json_with(&st, true, &presenter);
        // Again, in case a close slipped in between (it found no session to retire).
        cancel_trim();
        *lock(&SESSION) = Some(ActiveSession { id, handle, pump: Some(pump), temp_files });
        note_sent(id, rev, presenter);
        json!({ "opened": true, "fallback": false, "session": id, "rev": rev, "meta_rev": meta_rev, "state": state })
    }

    // ------------------------------------------------------------------ JSON

    fn audio_codec(c: &AudioCodec) -> String {
        match c {
            AudioCodec::Aac => "aac".into(),
            AudioCodec::Mp3 => "mp3".into(),
            AudioCodec::Flac => "flac".into(),
            AudioCodec::Opus => "opus".into(),
            AudioCodec::Vorbis => "vorbis".into(),
            AudioCodec::Ac3 => "ac3".into(),
            AudioCodec::Eac3 => "eac3".into(),
            AudioCodec::Pcm => "pcm".into(),
            AudioCodec::Unknown(s) => s.clone(),
        }
    }

    fn subtitle_codec(c: &SubtitleCodec) -> String {
        match c {
            SubtitleCodec::Srt => "srt".into(),
            SubtitleCodec::WebVtt => "webvtt".into(),
            SubtitleCodec::Ass => "ass".into(),
            SubtitleCodec::Tx3g => "tx3g".into(),
            SubtitleCodec::Pgs => "pgs".into(),
            SubtitleCodec::VobSub => "vobsub".into(),
            SubtitleCodec::Unknown(s) => s.clone(),
        }
    }

    fn transfer(t: TransferFunction) -> &'static str {
        match t { TransferFunction::Sdr => "sdr", TransferFunction::Pq => "pq", TransferFunction::Hlg => "hlg" }
    }

    fn color_space(c: ColorSpace) -> &'static str {
        match c {
            ColorSpace::Bt709 => "bt709",
            ColorSpace::Bt601 => "bt601",
            ColorSpace::Bt2020 => "bt2020",
            ColorSpace::DolbyVisionIpt => "dv_ipt",
        }
    }

    fn align(a: SubtitleAlign) -> &'static str {
        match a { SubtitleAlign::Top => "top", SubtitleAlign::Middle => "middle", SubtitleAlign::Bottom => "bottom" }
    }

    fn styled_to_json(s: &StyledSubtitle) -> Value {
        json!({
            "align": align(s.align),
            "spans": s.spans.iter().map(|span| json!({
                "text": span.text,
                "bold": span.bold,
                "italic": span.italic,
                "underline": span.underline,
                "color_rgba": span.color_rgba,
            })).collect::<Vec<_>>(),
        })
    }

    fn http_stats_to_json(h: &HttpStats) -> Value {
        json!({
            "ram_cached_bytes": h.ram_cached_bytes,
            "ram_capacity_bytes": h.ram_capacity_bytes,
            "prefetch_ahead_bytes": h.prefetch_ahead_bytes,
            "disk_cached_bytes": h.disk_cached_bytes,
            "disk_capacity_bytes": h.disk_capacity_bytes,
            "disk_hits": h.disk_hits,
            "total_downloaded_bytes": h.total_downloaded_bytes,
            "throughput_bps": h.throughput_bps,
            "http_requests": h.http_requests,
        })
    }

    pub(super) fn bitmap_to_json(b: &SubtitleBitmap) -> Value {
        use base64::Engine as _;
        json!({
            "id": b.id,
            "width": b.width,
            "height": b.height,
            "x": b.x,
            "y": b.y,
            "video_width": b.video_width,
            "video_height": b.video_height,
            "rgba_base64": base64::engine::general_purpose::STANDARD.encode(&b.rgba),
        })
    }

    fn tone_map_name(m: HdrToneMapMode) -> &'static str {
        match m {
            HdrToneMapMode::Bt2390 => "bt2390",
            HdrToneMapMode::Hable => "hable",
            HdrToneMapMode::Reinhard => "reinhard",
            HdrToneMapMode::Passthrough => "passthrough",
            HdrToneMapMode::Spline => "spline",
        }
    }

    fn output_gamut_name(g: OutputGamut) -> &'static str {
        match g {
            OutputGamut::Bt709 => "bt709",
            OutputGamut::DisplayP3 => "p3",
        }
    }

    fn video_settings_to_json(v: &VideoRenderSettings) -> Value {
        json!({
            "brightness": v.brightness,
            "contrast": v.contrast,
            "saturation": v.saturation,
            "gamma": v.gamma,
            "sharpness": v.sharpness,
            "deband": v.deband,
            "hdr_target_nits": v.hdr_target_nits,
            "hdr_tone_map": tone_map_name(v.hdr_tone_map),
            "output_gamut": output_gamut_name(v.output_gamut),
            "dynamic_peak": v.dynamic_peak,
            "contrast_recovery": v.contrast_recovery,
            "perceptual_gamut": v.perceptual_gamut,
            "high_quality_scaling": v.high_quality_scaling,
            "zoom": v.zoom,
            "pan_x": v.pan_x,
            "pan_y": v.pan_y,
            "aspect_override": v.aspect_override,
        })
    }

    /// `current` with the fields `req` carries replaced, clamped to their ranges.
    pub(super) fn merge_video_settings(current: VideoRenderSettings, req: &Value) -> Result<VideoRenderSettings> {
        let mut v = current;
        for (key, field) in [
            ("brightness", &mut v.brightness),
            ("contrast", &mut v.contrast),
            ("saturation", &mut v.saturation),
            ("gamma", &mut v.gamma),
            ("sharpness", &mut v.sharpness),
            ("deband", &mut v.deband),
            ("hdr_target_nits", &mut v.hdr_target_nits),
            ("contrast_recovery", &mut v.contrast_recovery),
            ("zoom", &mut v.zoom),
            ("pan_x", &mut v.pan_x),
            ("pan_y", &mut v.pan_y),
        ] {
            if !req[key].is_null() {
                *field = finite(req, key)? as f32;
            }
        }
        for (key, field) in [
            ("high_quality_scaling", &mut v.high_quality_scaling),
            ("dynamic_peak", &mut v.dynamic_peak),
            ("perceptual_gamut", &mut v.perceptual_gamut),
        ] {
            match &req[key] {
                Value::Null => {}
                b => *field = b.as_bool().ok_or_else(|| anyhow!("`{key}` must be true or false"))?,
            }
        }
        // Explicit `null` or `0` resets the aspect ratio to the picture's own; absent keeps it.
        if let Some(aspect) = req.get("aspect_override") {
            v.aspect_override = match aspect {
                Value::Null => None,
                _ => {
                    let r = finite(req, "aspect_override")?;
                    if r == 0.0 {
                        None
                    } else if r > 0.0 {
                        Some(r as f32)
                    } else {
                        bail!("`aspect_override` must be a positive ratio, 0 or null");
                    }
                }
            };
        }
        match &req["hdr_tone_map"] {
            Value::Null => {}
            mode => {
                v.hdr_tone_map = match mode.as_str() {
                    Some("bt2390") => HdrToneMapMode::Bt2390,
                    Some("hable") => HdrToneMapMode::Hable,
                    Some("reinhard") => HdrToneMapMode::Reinhard,
                    Some("passthrough") => HdrToneMapMode::Passthrough,
                    Some("spline") => HdrToneMapMode::Spline,
                    _ => bail!("`hdr_tone_map` must be spline, bt2390, hable, reinhard or passthrough"),
                }
            }
        }
        match &req["output_gamut"] {
            Value::Null => {}
            gamut => {
                v.output_gamut = match gamut.as_str() {
                    Some("bt709") => OutputGamut::Bt709,
                    Some("p3") => OutputGamut::DisplayP3,
                    _ => bail!("`output_gamut` must be bt709 or p3"),
                }
            }
        }
        Ok(v.clamped())
    }

    /// `current` with the fields `req` carries replaced.
    fn merge_audio_dsp(current: AudioDspSettings, req: &Value) -> Result<AudioDspSettings> {
        let mut dsp = current;
        if !req["dialogue_boost_db"].is_null() {
            dsp.dialogue_boost_db = finite(req, "dialogue_boost_db")? as f32;
        }
        for (key, field) in [("night_mode", &mut dsp.night_mode), ("spatial_audio", &mut dsp.spatial_audio)] {
            match &req[key] {
                Value::Null => {}
                v => *field = v.as_bool().ok_or_else(|| anyhow!("`{key}` must be true or false"))?,
            }
        }
        Ok(dsp.sanitized())
    }

    pub(super) fn state_to_json(s: &EngineState) -> Value {
        state_to_json_with(s, true, &PresenterSnapshot::current())
    }

    /// The state JSON; without `with_meta` the track and chapter lists are left out (the caller
    /// holds them already: its `meta_rev` is current) and `"meta_unchanged": true` says so.
    pub(super) fn state_to_json_with(s: &EngineState, with_meta: bool, presenter: &PresenterSnapshot) -> Value {
        let mut state = json!({
            "loaded": s.loaded,
            "position_secs": s.position_secs,
            "duration_secs": s.duration_secs,
            "paused": s.paused,
            "ended": s.ended,
            "speed": s.speed,
            "volume": s.volume,
            "muted": s.muted,
            "codec": s.codec,
            "hwdec": s.hwdec,
            "width": s.width,
            "height": s.height,
            "pixel_format": s.pixel_format,
            "transfer": transfer(s.transfer),
            "hdr": s.transfer != TransferFunction::Sdr,
            "color_space": color_space(s.color_space),
            "selected_audio_id": s.selected_audio_id,
            "selected_subtitle_id": s.selected_subtitle_id,
            "has_external_subtitle": s.has_external_subtitle,
            "using_external_subtitle": s.using_external_subtitle,
            "subtitle_enabled": s.subtitle_enabled,
            "subtitle_delay_secs": s.subtitle_delay_secs,
            "subtitle_text": s.subtitle_text,
            "subtitle_styled": s.subtitle_styled.as_ref().map(styled_to_json),
            "subtitle_regions": s.subtitle_regions.iter().map(styled_to_json).collect::<Vec<_>>(),
            "subtitle_bitmap_id": s.subtitle_bitmap_id,
            "audio_delay_secs": s.audio_delay_secs,
            "audio_dsp": {
                "dialogue_boost_db": s.audio_dsp.dialogue_boost_db,
                "night_mode": s.audio_dsp.night_mode,
                "spatial_audio": s.audio_dsp.spatial_audio,
            },
            "audio_sync_offset_ms": s.audio_sync_offset_ms,
            "fps": s.fps,
            "http_stats": s.http_stats.as_ref().map(http_stats_to_json),
            "decoded_frames": s.decoded_frames,
            "dropped_frames": s.dropped_frames,
            "zero_copy_active": s.zero_copy_active,
            "error": s.error.as_deref().map(redact),
            "buffering": s.buffering,
            "buffered_ahead_secs": s.buffered_ahead_secs,
            "audio_error": s.audio_error.as_deref().map(redact),
        });
        // Added outside `json!`, whose expansion of this object is at the recursion limit.
        if with_meta {
            state["audio_tracks"] = s.audio_tracks.iter().map(|t| json!({
                "id": t.track_id,
                "codec": audio_codec(&t.codec),
                "lang": t.lang,
                "title": t.title,
                "default": t.default,
                "forced": t.forced,
                "channels": t.channels,
                "sample_rate": t.sample_rate,
            })).collect::<Value>();
            state["subtitle_tracks"] = s.subtitle_tracks.iter().map(|t| json!({
                "id": t.track_id,
                "codec": subtitle_codec(&t.codec),
                "lang": t.lang,
                "title": t.title,
                "default": t.default,
                "forced": t.forced,
            })).collect::<Value>();
            state["chapters"] = s.chapters.iter().map(|c| json!({
                "time": c.start_secs,
                "end": c.end_secs,
                "title": c.title,
            })).collect::<Value>();
        } else {
            state["meta_unchanged"] = json!(true);
        }
        // The nominal frame rate for display refresh matching (Dart snaps it to a standard one);
        // state polls fill in the per-picture budget's rate when the container names none.
        state["video_fps"] = json!(super::reported_video_fps(s.video_fps, 0.0));
        let peak = if s.transfer == TransferFunction::Sdr { None } else { presenter.peak_nits() };
        state["detected_peak_nits"] = json!(peak);
        // Why the presenter draws nothing (init or draw failures), redacted; null while fine.
        state["render_error"] = json!(presenter.render_error);
        state
    }

    // ------------------------------------------------------------------ diagnostics JSON

    /// Two decimals, and 0 for NaN / infinities (JSON has neither).
    fn r2(v: f64) -> f64 {
        if v.is_finite() { (v * 100.0).round() / 100.0 } else { 0.0 }
    }

    fn r2f(v: f32) -> f64 {
        r2(f64::from(v))
    }

    fn stats_json(s: &WindowStats) -> Value {
        json!({ "p50": r2f(s.p50), "p95": r2f(s.p95), "max": r2f(s.max), "mean": r2f(s.mean), "n": s.n })
    }

    /// `null` for a window without samples (a figure this setup never measures).
    fn opt_stats_json(s: &WindowStats) -> Value {
        if s.n == 0 { Value::Null } else { stats_json(s) }
    }

    fn ring_json(r: &Ring) -> Value {
        let (values, len, _) = r.tail();
        Value::from(values[..usize::from(len)].iter().map(|v| r2f(*v)).collect::<Vec<f64>>())
    }

    fn draw_path_name(p: DrawPath) -> &'static str {
        match p {
            DrawPath::None => "none",
            DrawPath::CpuUpload => "cpu_upload",
            DrawPath::DmaBuf(DmaBufImportPath::TwoPlaneTexture2D) => "dmabuf_two_plane",
            DrawPath::DmaBuf(DmaBufImportPath::ExternalOes) => "dmabuf_external_oes",
            DrawPath::DmaBuf(DmaBufImportPath::HardwareBufferYuv) => "dmabuf_ahb_yuv",
            DrawPath::DmaBuf(DmaBufImportPath::HardwareBufferExternal) => "dmabuf_ahb_driver",
        }
    }

    /// The name of a `VeyloSurfaceInfo::path` code.
    fn surface_path_name(path: u8) -> &'static str {
        match path {
            super::SURFACE_PATH_X11_TEXTURE => "x11_texture",
            super::SURFACE_PATH_MACOS_LAYER => "macos_layer",
            super::SURFACE_PATH_WINDOWS_WINDOW => "windows_window",
            super::SURFACE_PATH_ANDROID_SURFACE => "android_surface",
            super::SURFACE_PATH_WINDOWS_TEXTURE => "windows_texture",
            super::SURFACE_PATH_WAYLAND => "wayland",
            _ => "unknown",
        }
    }

    fn surface_transfer_name(t: i32) -> &'static str {
        match t { 1 => "pq", 2 => "hlg", _ => "sdr" }
    }

    /// Everything the `diag` payload is built from: plain copies, no strings.
    #[derive(Clone, Copy, Default)]
    pub(super) struct DiagInputs {
        pub engine: PlaybackDiagnostics,
        pub http: Option<HttpStats>,
        /// The render thread's summary of this session (`None` before its first one).
        pub present: Option<PresentSummary>,
        pub draw: Option<DrawInfo>,
        pub surface: Option<VeyloSurfaceInfo>,
        pub superseded: u64,
        pub detected_peak_nits: Option<f32>,
        /// Direct-to-display output this session (`None` while the GPU draws): pictures the
        /// codec released to the display, and those released without rendering.
        pub direct: Option<veylo_player::hwdec::direct_output::DirectStats>,
    }

    /// `direct_output::direct_stats()` when this session opened (the session's own counts are
    /// the difference).
    static DIRECT_STATS_BASE: Mutex<veylo_player::hwdec::direct_output::DirectStats> =
        Mutex::new(veylo_player::hwdec::direct_output::DirectStats { rendered: 0, discarded: 0, late: 0 });

    /// This session's direct-output counts while direct output is on.
    fn session_direct_stats() -> Option<veylo_player::hwdec::direct_output::DirectStats> {
        use veylo_player::hwdec::direct_output as direct;
        if !direct::direct_active() {
            return None;
        }
        let now = direct::direct_stats();
        let base = *lock(&DIRECT_STATS_BASE);
        Some(direct::DirectStats {
            rendered: now.rendered.saturating_sub(base.rendered),
            discarded: now.discarded.saturating_sub(base.discarded),
            late: now.late.saturating_sub(base.late),
        })
    }

    impl DiagInputs {
        /// The current figures of the open session whose engine reported `engine`.
        fn current(engine: PlaybackDiagnostics, state: &EngineState) -> Self {
            let generation = PRESENT_GEN.load(Ordering::Acquire);
            Self {
                engine,
                http: state.http_stats,
                present: (*lock(&PRESENT)).filter(|p| p.generation == generation),
                draw: *lock(&DRAW_INFO),
                surface: *lock(&SURFACE),
                superseded: SUPERSEDED.load(Ordering::Relaxed),
                detected_peak_nits: if state.transfer == TransferFunction::Sdr { None } else { detected_peak_nits() },
                direct: session_direct_stats(),
            }
        }
    }

    /// The `diag` object of `rust_player_state`, in the schema `rust_player_diagnostics.dart`
    /// parses: numbers, flags and fixed names only (never a URL, host, header, path, title or
    /// error text).
    pub(super) fn diag_json(i: &DiagInputs) -> Value {
        let d = &i.engine;
        let p = i.present.unwrap_or_default();
        let draw = i.draw.unwrap_or_default();
        let net = i.http.unwrap_or_default();
        let surface = i.surface;
        let sf = surface.unwrap_or(VeyloSurfaceInfo { depth: 8, ..VeyloSurfaceInfo::default() });
        let rb = &d.rebuffer;
        let engine = json!({
            "content_frame_ms": r2f(d.content_frame_ms),
            "decode_ms": stats_json(&d.decode_ms),
            "late_ms": stats_json(&d.late_ms),
            "deliver_interval_ms": stats_json(&d.deliver_interval_ms),
            "drops": {
                "late_sync": d.drops.late_sync,
                "host_overflow": d.drops.host_overflow,
                "decode_error": d.drops.decode_error,
                "fallback_flush": d.drops.fallback_flush,
                "preroll_discarded": d.drops.preroll_discarded,
            },
            "rebuffer": {
                "count": rb.count,
                "total_ms": rb.total_ms,
                "current_ms": rb.current_ms,
                "last_cause": rb.last_cause.as_str(),
                "startup_ms": rb.startup_ms,
                "last_seek_ms": rb.last_seek_ms,
                "reconnect_attempts": rb.reconnect_attempts,
                "reconnect_successes": rb.reconnect_successes,
            },
            "decoder": {
                "hw": d.decoder.hw_active,
                "hw_faults": d.decoder.hw_faults,
                "initial_hw_failures": d.decoder.initial_hw_failures,
                "fallback_reason": d.decoder.fallback_reason.as_str(),
                "fallback_at_secs": r2(d.decoder.fallback_at_secs),
                "fallback_after_frames": d.decoder.fallback_after_frames,
                "zc_tight": d.decoder.zc_allocation_tight,
            },
            "audio": {
                "underruns": d.audio.underruns,
                "short_callbacks": d.audio.short_callbacks,
                "underrun_ms": r2f(d.audio.underrun_ms),
                "clock_snaps": d.audio.clock_snaps,
                "gap_fills": d.audio.gap_fills,
                "gap_fill_ms": r2f(d.audio.gap_fill_ms),
                "device_latency_ms": r2f(d.audio.device_latency_ms),
                "output_latency_ms": r2f(d.audio.output_latency_ms),
                "buffered_ms": r2f(d.audio.buffered_ms),
                "callback_interval_ms": stats_json(&d.audio.callback_interval),
                "server_near_underruns": d.audio.server_near_underruns,
            },
            "queues": {
                "video": d.queues.video,
                "video_max": d.queues.video_max,
                "pending_packets": d.queues.pending_packets,
                "pending_max": d.queues.pending_max,
                "frame_channel": d.queues.frame_channel,
                "audio_ms": r2f(d.queues.audio_ms),
                "audio_high_water_ms": r2f(d.queues.audio_high_water_ms),
                "http_ahead_secs": r2f(d.queues.http_ahead_secs),
            },
            "net": {
                "retries": net.retries,
                "connection_resets": net.connection_resets,
                "read_stalls": net.read_stalls,
                "read_stall_ms": net.read_stall_ms,
                "failed_requests": net.failed_requests,
            },
            "source": {
                "bit_depth": d.source.bit_depth,
                "range": if d.source.full_range { "full" } else { "limited" },
                "primaries": color_space(d.source.primaries),
                "transfer": transfer(d.source.transfer),
                "max_cll": d.source.max_cll,
                "max_fall": d.source.max_fall,
                "mastering_max_nits": d.source.mastering_max_nits,
                "dolby_vision": d.source.dolby_vision,
            },
        });
        // Tone mapping only applies to an HDR picture that is not passed through.
        let tone_map = if d.source.transfer == TransferFunction::Sdr || draw.passthrough {
            "none"
        } else {
            match draw.tone_map {
                HdrToneMapMode::Passthrough => "none",
                mode => tone_map_name(mode),
            }
        };
        let render = json!({
            "ms": stats_json(&p.render_ms),
            "gpu_ms": opt_stats_json(&p.gpu_ms),
            "upload_ms": opt_stats_json(&p.upload_ms),
            "import_ms": opt_stats_json(&p.import_ms),
            "handoff_ms": stats_json(&p.handoff_ms),
            // Direct-to-display output: MediaCodec renders into the display's window, nothing
            // is drawn here.
            "path": if i.direct.is_some() { "mediacodec_surface" } else { draw_path_name(draw.path) },
            "tone_map": tone_map,
            "passthrough": draw.passthrough,
            "target_nits": r2f(draw.target_nits),
            "source_peak_nits": r2f(draw.source_peak_nits),
            "detected_peak_nits": i.detected_peak_nits.filter(|n| n.is_finite()).map(r2f),
            "output_gamut": output_gamut_name(draw.output_gamut),
            "perceptual_gamut": draw.perceptual_gamut,
            "ten_bit_upload": draw.ten_bit_upload,
            "errors": p.render_errors,
        });
        let present = json!({
            "path": surface.map_or("none", |s| surface_path_name(s.path)),
            "feedback": p.feedback,
            "estimated": !p.feedback,
            "swap_ms": stats_json(&p.swap_ms),
            "interval_ms": stats_json(&p.interval_ms),
            "display_interval_ms": opt_stats_json(&p.display_interval_ms),
            "refresh_ms": r2f(p.refresh_ms),
            "latency_ms": opt_stats_json(&p.latency_ms),
            // Direct output: buffers released with render / without (superseded, late, flushed).
            "presented": p.presented + i.direct.map_or(0, |s| s.rendered),
            "discarded": p.discarded + i.direct.map_or(0, |s| s.discarded),
            "superseded": i.superseded,
            "swap_blocked": p.swap_blocked,
            "irregular_holds": p.irregular_holds,
            "vsync": p.vsync,
            "zero_copy_scanout": p.zero_copy_scanout,
        });
        let surface_json = json!({
            "depth": sf.depth,
            "color_management": sf.color_management != 0,
            "hdr_active": sf.hdr_active != 0,
            "transfer": surface_transfer_name(sf.transfer),
            "peak_nits": sf.peak_nits,
            "p3_active": sf.p3_active != 0,
            "wide_gamut": sf.wide_gamut != 0,
            "can_pq": sf.can_pq != 0,
            "can_hlg": sf.can_hlg != 0,
            "can_p3": sf.can_p3 != 0,
            "rejected_descriptions": sf.rejected_descriptions,
        });
        // The display's own intervals when the compositor reports them, else the swaps'.
        let interval_ring = if p.feedback { &p.spark_display } else { &p.spark_interval };
        let spark = json!({
            // One counter for the three lists: it grows with whichever grows fastest.
            "seq": interval_ring.seq().max(p.spark_render.seq()).max(d.spark_decode.seq()),
            "interval_ms": ring_json(interval_ring),
            "decode_ms": ring_json(&d.spark_decode),
            "render_ms": ring_json(&p.spark_render),
        });
        json!({
            "v": 1,
            "seq": d.seq,
            "uptime_ms": d.uptime_ms,
            "engine": engine,
            "render": render,
            "present": present,
            "surface": surface_json,
            "spark": spark,
        })
    }

    fn parse_headers(v: &Value) -> Vec<(String, String)> {
        match v {
            Value::Array(pairs) => pairs.iter().filter_map(|p| {
                let p = p.as_array()?;
                Some((p.first()?.as_str()?.to_owned(), p.get(1)?.as_str()?.to_owned()))
            }).collect(),
            Value::Object(map) => map.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect(),
            _ => Vec::new(),
        }
    }

    fn finite(v: &Value, key: &str) -> Result<f64> {
        v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
            .ok_or_else(|| anyhow!("`{key}` must be a number"))
    }

    // ------------------------------------------------------------------ subtitles

    /// A local path for a subtitle given as a path, a `file://` URL or an `http(s)://` URL (fetched
    /// into a temporary file, which is returned as the second value so it can be removed later).
    /// `headers` go with an HTTP(S) download; neither they nor the link reach a log or an error.
    pub(super) async fn subtitle_path(source: &str, headers: &[(String, String)]) -> Result<(PathBuf, Option<PathBuf>)> {
        let source = source.trim();
        if source.starts_with("http://") || source.starts_with("https://") {
            let url = url::Url::parse(source).map_err(|_| anyhow!("The subtitle link is not valid."))?;
            let ext = subtitle_ext(&url);
            let client = reqwest::Client::builder().timeout(Duration::from_secs(20)).build()
                .map_err(|_| anyhow!("The subtitle could not be downloaded."))?;
            let resp = client.get(url).headers(header_map(headers)).send().await
                .map_err(|e| anyhow!("The subtitle could not be downloaded ({}).", redact(&e.without_url().to_string())))?;
            if !resp.status().is_success() {
                bail!("The subtitle could not be downloaded (HTTP {}).", resp.status().as_u16());
            }
            if resp.content_length().is_some_and(|n| n > MAX_SUBTITLE_BYTES as u64) {
                bail!("The subtitle file is too large.");
            }
            let bytes = resp.bytes().await
                .map_err(|e| anyhow!("The subtitle could not be downloaded ({}).", redact(&e.without_url().to_string())))?;
            if bytes.len() > MAX_SUBTITLE_BYTES { bail!("The subtitle file is too large."); }
            let path = subtitle_temp_dir().join(format!(
                "veylo-native-sub-{}-{}.{ext}", std::process::id(), TEMP_SEQ.fetch_add(1, Ordering::Relaxed),
            ));
            std::fs::write(&path, &bytes)?;
            return Ok((path.clone(), Some(path)));
        }
        if source.starts_with("file://") {
            let path = url::Url::parse(source).ok().and_then(|u| u.to_file_path().ok())
                .ok_or_else(|| anyhow!("The subtitle path is not valid."))?;
            return Ok((path, None));
        }
        if source.is_empty() { bail!("No subtitle path was given."); }
        Ok((PathBuf::from(source), None))
    }

    /// Where downloaded subtitles go: `<cache root>/subtitles` (the app's own cache, set from
    /// `set_data_dir`; on Android the system temp dir, `/data/local/tmp`, is not writable by
    /// apps), else the system temp dir.
    pub(super) fn subtitle_temp_dir() -> PathBuf {
        veylo_player::io::cache_root()
            .map(|root| root.join("subtitles"))
            .filter(|dir| std::fs::create_dir_all(dir).is_ok())
            .unwrap_or_else(std::env::temp_dir)
    }

    /// The file extension a downloaded subtitle keeps (its parser goes by it): the link's own
    /// when it is a known subtitle format (PGS `.sup` included), `srt` otherwise.
    pub(super) fn subtitle_ext(url: &url::Url) -> String {
        url.path_segments()
            .and_then(|mut s| s.next_back().map(str::to_owned))
            .and_then(|name| name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()))
            .filter(|e| matches!(e.as_str(), "srt" | "vtt" | "ass" | "ssa" | "sup"))
            .unwrap_or_else(|| "srt".into())
    }

    /// Request headers for a subtitle download, every value marked sensitive; a malformed name or
    /// value is left out (silently: it may be a secret).
    fn header_map(headers: &[(String, String)]) -> reqwest::header::HeaderMap {
        use reqwest::header::{HeaderMap, HeaderName, HeaderValue};
        let mut map = HeaderMap::new();
        for (name, value) in headers {
            let (Ok(name), Ok(mut value)) = (HeaderName::from_bytes(name.trim().as_bytes()), HeaderValue::from_str(value.trim()))
            else { continue };
            value.set_sensitive(true);
            map.append(name, value);
        }
        map
    }

    // ------------------------------------------------------------------ ops

    async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
        tokio::task::spawn_blocking(f).await.map_err(|_| anyhow!("The native player hit an internal error."))
    }

    /// This OS's name in the probe.
    fn platform() -> &'static str {
        if cfg!(target_os = "android") {
            "android"
        } else if cfg!(target_os = "macos") {
            "macos"
        } else if cfg!(windows) {
            "windows"
        } else {
            "linux"
        }
    }

    /// The keys every OS's probe answers: the hardware decoder (VA-API, VideoToolbox, Media
    /// Foundation or MediaCodec), the software decoders and Opus.
    fn probe_common(hw: &veylo_player::Result<veylo_player::hwdec::HwProbe>, sw_codecs: &[&'static str]) -> Value {
        json!({
            "platform": platform(),
            "hw_backend": hw.as_ref().ok().map(|p| p.backend),
            "hw_codecs": hw.as_ref().map(|p| p.codecs.clone()).unwrap_or_default(),
            "swdec_codecs": sw_codecs,
            "opus": veylo_player::audio::opus::available(),
            "zero_copy": hw.as_ref().is_ok_and(|p| p.zero_copy),
        })
    }

    #[cfg(target_os = "linux")]
    fn probe() -> Value {
        let vaapi = veylo_player::hwdec::probe_vaapi();
        let egl = veylo_player::render::dmabuf_egl::probe_egl_dmabuf();
        let export_ok = vaapi.is_ok() && veylo_player::hwdec::probe_vaapi_dmabuf().is_ok();
        let egl_import = egl.as_ref().is_ok_and(|p| p.has_dmabuf_import);
        let (device, vendor, profiles) = match &vaapi {
            // The render node path (e.g. /dev/dri/renderD128) is not personal: kept as is.
            Ok(info) => (Value::from(info.device_path.clone()), Value::from(info.vendor.clone()), json!(info.profiles)),
            Err(_) => (Value::Null, Value::Null, json!([])),
        };
        // Software decoders (OpenH264, libde265, libvpx, dav1d) cover what VA-API lacks.
        let sw_codecs = veylo_player::swdec::probe_software();
        let hw = if vaapi.is_ok() {
            veylo_player::hwdec::probe()
        } else {
            Err(PlayerError::HwDec("no VA-API".into()))
        };
        let mut out = probe_common(&hw, &sw_codecs);
        let zero_copy_ready = export_ok && egl_import;
        let extra = json!({
            // Usable with a VA-API driver or any software decoder; otherwise opens fall back to libmpv.
            "supported": vaapi.is_ok() || !sw_codecs.is_empty(),
            "sw_codecs": sw_codecs,
            "vaapi_device": device,
            "vaapi_vendor": vendor,
            "vaapi_error": vaapi.as_ref().err().map(|e| redact(&e.to_string())),
            "profiles": profiles,
            "egl_renderer": egl.as_ref().ok().map(|p| p.gl_renderer.clone()),
            "egl_error": egl.as_ref().err().map(|e| redact(&e.to_string())),
            "zero_copy_ready": zero_copy_ready,
            // VA-API export and EGL import both work: pictures reach the GPU without a copy.
            "zero_copy": zero_copy_ready,
        });
        merge(&mut out, extra);
        out
    }

    /// macOS, Windows and Android: the OS decoder (VideoToolbox, Media Foundation, MediaCodec,
    /// the latter as registered by VeyloVideo.kt) and the software decoders.
    #[cfg(not(target_os = "linux"))]
    fn probe() -> Value {
        let hw = veylo_player::hwdec::probe();
        let sw_codecs = veylo_player::swdec::probe_software();
        let mut out = probe_common(&hw, &sw_codecs);
        let hw_codecs = hw.as_ref().map(|p| p.codecs.len()).unwrap_or(0);
        let supported = hw_codecs > 0 || !sw_codecs.is_empty();
        // Device and vendor names are hardware descriptions, not personal.
        let extra = json!({
            "supported": supported,
            "sw_codecs": sw_codecs,
            "hw_device": hw.as_ref().ok().map(|p| p.device.clone()),
            "hw_vendor": hw.as_ref().ok().map(|p| p.vendor.clone()),
            "hw_error": hw.as_ref().err().map(|e| redact(&e.to_string())),
            "profiles": hw.as_ref().map(|p| p.profiles.clone()).unwrap_or_default(),
            "zero_copy_ready": hw.as_ref().is_ok_and(|p| p.zero_copy),
            "reason": (!supported).then_some("no video decoder"),
        });
        merge(&mut out, extra);
        out
    }

    fn merge(out: &mut Value, extra: Value) {
        if let (Some(out), Value::Object(extra)) = (out.as_object_mut(), extra) {
            out.extend(extra);
        }
    }

    /// Windows: runs `f` on a short-lived thread of its own, so COM apartments Media Foundation
    /// or cpal set up (`CoInitializeEx`) never stick to one of tokio's blocking threads.
    #[cfg(windows)]
    fn on_own_thread<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Result<T> {
        std::thread::Builder::new()
            .name("veylo-probe".into())
            .spawn(f)
            .map_err(|_| anyhow!("The native player hit an internal error."))?
            .join()
            .map_err(|_| anyhow!("The native player hit an internal error."))
    }

    /// Fetches the head of `req["url"]` so the next stream starts fast. Never fails the call: a
    /// transient failure answers `ok: false`. The URL and headers are never logged or echoed.
    fn prewarm(req: &Value) -> Value {
        let url = req["url"].as_str().map(str::trim).unwrap_or("");
        if url.is_empty() {
            return json!({ "ok": false, "error": "No stream was given to prewarm." });
        }
        let bytes = req["bytes"].as_u64().unwrap_or(PREWARM_DEFAULT_BYTES).min(PREWARM_MAX_BYTES);
        let config = HttpConfig { headers: parse_headers(&req["headers"]), ..HttpConfig::default() };
        match veylo_player::io::prewarm_head(url, &config, bytes) {
            Ok(data) => json!({ "ok": true, "bytes": data.len() }),
            Err(e) => json!({ "ok": false, "error": redact(&e.to_string()) }),
        }
    }

    /// The audio outputs, for the device picker. Device names are not personal: sent as they are.
    fn audio_devices() -> Value {
        let devices = veylo_player::audio::list_output_devices();
        json!({
            "devices": devices.iter().map(|d| json!({
                "id": d.id,
                "name": d.name,
                "is_default": d.is_default,
                "max_channels": d.max_channels,
            })).collect::<Vec<_>>(),
        })
    }

    /// Whether [`engine_command`] reads `current` for `cmd` (the others get a default state, so
    /// a command does not copy the engine's state twice).
    pub(super) fn command_reads_state(cmd: &str) -> bool {
        matches!(cmd, "toggle_pause" | "audio_dsp")
    }

    pub(super) fn engine_command(req: &Value, current: &EngineState) -> Result<EngineCommand> {
        let cmd = req["cmd"].as_str().unwrap_or("");
        Ok(match cmd {
            "play" => EngineCommand::Play,
            "pause" => EngineCommand::Pause,
            "toggle_pause" => EngineCommand::TogglePause,
            "seek" => EngineCommand::SeekAbsolute(finite(req, "secs")?.max(0.0)),
            "seek_by" => EngineCommand::SeekRelative(finite(req, "delta")?),
            "speed" => EngineCommand::SetSpeed(finite(req, "speed")?),
            "volume" => EngineCommand::SetVolume(finite(req, "volume")?.clamp(0.0, 1.5)),
            "muted" => EngineCommand::SetMuted(req["muted"].as_bool().ok_or_else(|| anyhow!("`muted` must be true or false"))?),
            "toggle_mute" => EngineCommand::ToggleMute,
            "select_audio" => EngineCommand::SelectAudio(
                req["id"].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| anyhow!("`id` must be a track id"))?,
            ),
            "select_subtitle" => EngineCommand::SelectSubtitle(match &req["id"] {
                Value::Null => None,
                v => Some(v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| anyhow!("`id` must be a track id or null"))?),
            }),
            "subtitle_enabled" => EngineCommand::SetSubtitleEnabled(
                req["enabled"].as_bool().ok_or_else(|| anyhow!("`enabled` must be true or false"))?,
            ),
            "subtitle_delay" => EngineCommand::SetSubtitleDelay(finite(req, "secs")?),
            "audio_delay" => EngineCommand::SetAudioDelay(finite(req, "secs")?),
            "audio_dsp" => EngineCommand::SetAudioDsp(merge_audio_dsp(current.audio_dsp, req)?),
            "step_frame" => EngineCommand::StepFrame,
            "stop" => EngineCommand::Stop,
            other => bail!("unknown native player command: {other}"),
        })
    }

    pub(super) async fn request(op: &str, req: Value) -> Result<Value> {
        match op {
            #[cfg(windows)]
            "rust_player_probe" => blocking(|| on_own_thread(probe)).await?,
            #[cfg(not(windows))]
            "rust_player_probe" => blocking(probe).await,
            "rust_player_open" => {
                let url = req["url"].as_str().map(str::trim).unwrap_or("");
                if url.is_empty() { bail!("No stream was given to the native player."); }
                let start = req["start_secs"].as_f64().filter(|s| s.is_finite() && *s > 0.0).unwrap_or(0.0);
                let mut config = EngineConfig::new(url);
                config.headers = parse_headers(&req["headers"]);
                config.start_secs = start;
                config.prefer_dmabuf = req["prefer_dmabuf"].as_bool().unwrap_or(true);
                config.enable_audio_output = req["audio_output"].as_bool().unwrap_or(true);
                config.disk_cache_bytes = req["disk_cache_bytes"].as_u64().unwrap_or(0);
                config.parallel_connections = req["parallel_connections"].as_u64().map(|n| n as usize).unwrap_or(1);
                config.prefer_multichannel = req["prefer_multichannel"].as_bool().unwrap_or(false);
                config.audio_device = req["audio_device"].as_str().map(str::trim).filter(|d| !d.is_empty()).map(str::to_owned);
                // A separate audio stream; never logged or echoed.
                config.audio_url = req["audio_url"].as_str().map(str::trim).filter(|u| !u.is_empty()).map(str::to_owned);
                config.prefer_hwdec = req["prefer_hwdec"].as_bool().unwrap_or(true);
                // "Video output" (auto / gpu / direct), for this and later streams.
                if let Some(pref) = req["video_output"].as_str().and_then(veylo_player::hwdec::direct_output::VideoOutputPref::parse) {
                    veylo_player::hwdec::direct_output::set_video_output_pref(pref);
                }
                // The app's own cache home for the stream's disk cache (`<root>/veylo/stream-cache`);
                // None: the platform default.
                config.cache_dir = veylo_player::io::cache_root();
                let epoch = OPEN_EPOCH.fetch_add(1, Ordering::AcqRel) + 1;
                let mut temp_files = Vec::new();
                let mut subtitle_error = None;
                if let Some(sub) = req["external_sub"].as_str().filter(|s| !s.trim().is_empty()) {
                    // A subtitle that cannot be had never stops the video: it plays without it.
                    match subtitle_path(sub, &config.headers).await {
                        Ok((path, temp)) => {
                            config.external_sub = Some(path);
                            temp_files.extend(temp);
                        }
                        Err(e) => subtitle_error = Some(redact(&format!("{e:#}"))),
                    }
                }
                let mut out = blocking(move || open_session(config, temp_files, epoch)).await?;
                if let Some(e) = subtitle_error { out["subtitle_error"] = e.into(); }
                Ok(out)
            }
            "rust_player_state" => {
                let want_diag = req.get("diag").and_then(Value::as_bool).unwrap_or(false);
                let want_session = req.get("session").and_then(Value::as_u64);
                let since = req.get("since").and_then(Value::as_u64);
                let have_meta = req.get("meta_rev").and_then(Value::as_u64);
                enum Snapshot {
                    Unchanged { id: u64, rev: u64, meta_rev: u64 },
                    Full {
                        id: u64,
                        rev: u64,
                        meta_rev: u64,
                        st: Arc<EngineState>,
                        frame_ms: f32,
                        engine: Option<Box<PlaybackDiagnostics>>,
                    },
                }
                let snapshot = lock(&SESSION).as_ref().and_then(|s| {
                    if want_session.is_some_and(|w| w != s.id) { return None; }
                    // Lock-free revision reads, before the state they describe: a state newer
                    // than its revision only makes the next poll a full one.
                    let (rev, meta_rev) = (s.handle.state_rev(), s.handle.meta_rev());
                    if is_unchanged_poll(want_diag, since, want_session, s.id, rev) {
                        // Nothing moved: no state clone, no JSON.
                        return Some(Snapshot::Unchanged { id: s.id, rev, meta_rev });
                    }
                    // The diagnostics are copied only when asked for; ordinary polls need just
                    // the frame budget. The state is the engine's shared snapshot, not a copy.
                    let engine = want_diag.then(|| Box::new(s.handle.diagnostics()));
                    let frame_ms = engine.as_ref().map_or_else(|| s.handle.content_frame_ms(), |d| d.content_frame_ms);
                    Some(Snapshot::Full { id: s.id, rev, meta_rev, st: s.handle.state_arc(), frame_ms, engine })
                });
                Ok(match snapshot {
                    Some(Snapshot::Unchanged { id, rev, meta_rev }) => {
                        json!({ "active": true, "session": id, "rev": rev, "meta_rev": meta_rev, "unchanged": true })
                    }
                    Some(Snapshot::Full { id, rev, meta_rev, st, frame_ms, engine }) => {
                        note_state(&st, Some(frame_ms));
                        let with_meta = have_meta != Some(meta_rev);
                        let presenter = PresenterSnapshot::current();
                        let mut state = state_to_json_with(&st, with_meta, &presenter);
                        state["video_fps"] = json!(super::reported_video_fps(st.video_fps, frame_ms));
                        note_sent(id, rev, presenter);
                        // Only when asked: ordinary polls stay small.
                        if let Some(engine) = engine { state["diag"] = diag_json(&DiagInputs::current(*engine, &st)); }
                        let mut out = json!({ "active": true, "session": id, "rev": rev, "meta_rev": meta_rev, "state": state });
                        if !with_meta { out["meta_unchanged"] = json!(true); }
                        out
                    }
                    None => json!({ "active": false, "state": Value::Null }),
                })
            }
            "rust_player_command" if req["cmd"].as_str() == Some("video_settings") => {
                // Renderer-side: works with or without a session.
                let settings = {
                    let mut current = lock(&VIDEO_SETTINGS);
                    *current = merge_video_settings(*current, &req)?;
                    *current
                };
                // Direct-to-display output cannot sharpen, deband, adjust or zoom: such settings
                // keep later streams on the GPU.
                veylo_player::hwdec::direct_output::set_gl_processing_wanted(
                    veylo_player::hwdec::direct_output::needs_gl(&settings),
                );
                // Redraw the shown picture with the new settings (a paused one included).
                wake();
                Ok(json!({ "ok": true, "video_settings": video_settings_to_json(&settings) }))
            }
            "rust_player_command" => {
                // What the command does to a still picture, before the engine's state says so.
                let mut still_after = None;
                let command = if req["cmd"].as_str() == Some("load_subtitle") {
                    let source = req["path"].as_str().unwrap_or("");
                    let (path, temp) = subtitle_path(source, &parse_headers(&req["headers"])).await?;
                    let mut session = lock(&SESSION);
                    let Some(s) = session.as_mut() else {
                        if let Some(t) = temp { let _ = std::fs::remove_file(t); }
                        bail!("The native player is not playing anything.");
                    };
                    s.temp_files.extend(temp);
                    EngineCommand::LoadExternalSubtitle(path)
                } else {
                    // Only the commands that read the current state pay for a copy of it.
                    let current = if command_reads_state(req["cmd"].as_str().unwrap_or("")) {
                        lock(&SESSION).as_ref().map(|s| s.handle.state_arc()).unwrap_or_default()
                    } else {
                        Arc::default()
                    };
                    let command = engine_command(&req, &current)?;
                    still_after = match command {
                        EngineCommand::Pause | EngineCommand::StepFrame | EngineCommand::Stop => Some(true),
                        EngineCommand::Play => Some(false),
                        EngineCommand::TogglePause => Some(!current.paused),
                        _ => None,
                    };
                    command
                };
                let session = lock(&SESSION);
                let Some(s) = session.as_ref() else { bail!("The native player is not playing anything."); };
                s.handle.send(command).map_err(|e| anyhow!("The native player stopped ({}).", redact(&e.to_string())))?;
                let (id, rev, meta_rev) = (s.id, s.handle.state_rev(), s.handle.meta_rev());
                let st = s.handle.state_arc();
                drop(session);
                note_state(&st, None);
                if let Some(still) = still_after { PICTURE_STILL.store(still, Ordering::Release); }
                let presenter = PresenterSnapshot::current();
                let state = state_to_json_with(&st, true, &presenter);
                note_sent(id, rev, presenter);
                Ok(json!({ "ok": true, "session": id, "rev": rev, "meta_rev": meta_rev, "state": state }))
            }
            "rust_player_close" => {
                let want_session = req.get("session").and_then(Value::as_u64);
                let had = blocking(move || close_active(want_session)).await?;
                Ok(json!({ "closed": true, "was_active": had }))
            }
            "rust_player_subtitle_bitmap" => {
                // Shared, not copied: the picture can be several MB of RGBA.
                let bitmap = lock(&SESSION).as_ref().and_then(|s| s.handle.subtitle_bitmap_arc());
                Ok(json!({ "bitmap": bitmap.as_deref().map(bitmap_to_json) }))
            }
            "rust_player_prewarm" => blocking(move || prewarm(&req)).await,
            #[cfg(windows)]
            "rust_player_audio_devices" => blocking(|| on_own_thread(audio_devices)).await?,
            #[cfg(not(windows))]
            "rust_player_audio_devices" => blocking(audio_devices).await,
            _ => bail!("unknown op: {op}"),
        }
    }

    #[cfg(test)]
    pub(super) fn video_settings() -> VideoRenderSettings { *lock(&VIDEO_SETTINGS) }
    #[cfg(test)]
    pub(super) fn is_active() -> bool { lock(&SESSION).is_some() }
    #[cfg(test)]
    pub(super) fn has_frame() -> bool { lock(&PENDING).is_some() || lock(&LATEST_FRAME).is_some() }
    #[cfg(test)]
    pub(super) fn surface() -> Option<VeyloSurfaceInfo> { *lock(&SURFACE) }
    #[cfg(test)]
    pub(super) fn picture_still_for_test() -> bool { picture_still() }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use std::process::Command;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    /// The player is one global session: these tests take turns.
    static SERIAL: Mutex<()> = Mutex::new(());

    fn serial() -> std::sync::MutexGuard<'static, ()> {
        SERIAL.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn rt() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
    }

    fn call(rt: &tokio::runtime::Runtime, op: &str, req: Value) -> Value {
        rt.block_on(request(op, req)).unwrap()
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("veylo-bridge-native-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A 2 s 320x240 clip made by ffmpeg, or None without ffmpeg / the encoder.
    fn clip(name: &str, codec_args: &[&str]) -> Option<PathBuf> {
        let out = temp_dir().join(name);
        let status = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i", "testsrc=size=320x240:rate=25:duration=2"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=2"])
            .args(codec_args)
            .args(["-c:a", "aac", "-ac", "2", "-shortest"])
            .arg(&out)
            .status()
            .ok()?;
        (status.success() && out.exists()).then_some(out)
    }

    fn sw_has(codec: &str) -> bool {
        veylo_player::swdec::probe_software().contains(&codec)
    }

    fn vaapi_has(prefix: &str) -> bool {
        veylo_player::hwdec::probe_vaapi().is_ok_and(|i| i.profiles.iter().any(|p| p.starts_with(prefix)))
    }

    fn wait_for(rt: &tokio::runtime::Runtime, what: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = call(rt, "rust_player_state", json!({}));
            if ok(&st) { return st; }
            assert!(Instant::now() < deadline, "timed out waiting for {what}: {st}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn rust_player_state_json_carries_track_metadata_and_chapters() {
        use veylo_player::engine::EngineState;
        use veylo_player::{AudioCodec, AudioTrackInfo, ChapterInfo, SubtitleCodec, SubtitleTrackInfo};
        let st = EngineState {
            audio_tracks: vec![AudioTrackInfo {
                track_id: 2,
                codec: AudioCodec::Eac3,
                sample_rate: 48_000,
                channels: 6,
                extra_data: Vec::new(),
                duration_secs: 60.0,
                lang: "ita".into(),
                title: "Italian E-AC-3 5.1".into(),
                default: true,
                forced: false,
                pcm_format: None,
            }],
            selected_audio_id: Some(2),
            subtitle_tracks: vec![SubtitleTrackInfo {
                track_id: 3,
                codec: SubtitleCodec::Srt,
                lang: "eng".into(),
                title: "Signs".into(),
                default: false,
                forced: true,
                extra_data: Vec::new(),
            }],
            chapters: vec![
                ChapterInfo { start_secs: 0.0, end_secs: Some(90.5), title: "Intro".into() },
                ChapterInfo { start_secs: 90.5, end_secs: None, title: "Episode".into() },
            ],
            ..EngineState::default()
        };
        let v = imp::state_to_json(&st);
        let a = &v["audio_tracks"][0];
        assert_eq!(a["id"], 2);
        assert_eq!(a["lang"], "ita");
        assert_eq!(a["title"], "Italian E-AC-3 5.1");
        assert_eq!(a["default"], true);
        assert_eq!(a["forced"], false);
        assert_eq!(a["channels"], 6);
        assert_eq!(a["sample_rate"], 48_000);
        assert!(a["codec"].is_string());
        let s = &v["subtitle_tracks"][0];
        assert_eq!((s["id"].clone(), s["lang"].clone(), s["title"].clone()), (json!(3), json!("eng"), json!("Signs")));
        assert_eq!((s["default"].clone(), s["forced"].clone()), (json!(false), json!(true)));
        assert_eq!(
            v["chapters"],
            json!([
                { "time": 0.0, "end": 90.5, "title": "Intro" },
                { "time": 90.5, "end": null, "title": "Episode" },
            ])
        );
    }

    #[test]
    fn state_json_carries_buffering_and_a_redacted_audio_error() {
        use veylo_player::engine::EngineState;
        let v = imp::state_to_json(&EngineState::default());
        assert_eq!((v["buffering"].clone(), v["audio_error"].clone()), (json!(false), Value::Null));
        assert_eq!(v["buffered_ahead_secs"], 0.0);
        let st = EngineState {
            buffering: true,
            buffered_ahead_secs: 12.5,
            audio_error: Some("ALSA open failed for https://cdn.example/a.mkv?token=AUDIOSECRET".into()),
            ..EngineState::default()
        };
        let v = imp::state_to_json(&st);
        assert_eq!(v["buffering"], true);
        assert_eq!(v["buffered_ahead_secs"], 12.5);
        let err = v["audio_error"].as_str().expect("audio_error is a string");
        assert!(err.contains("ALSA open failed") && !err.contains("AUDIOSECRET"), "{err}");
    }

    #[test]
    fn known_meta_rev_leaves_the_track_and_chapter_lists_out() {
        use veylo_player::engine::EngineState;
        use veylo_player::ChapterInfo;
        let st = EngineState {
            chapters: vec![ChapterInfo { start_secs: 0.0, end_secs: None, title: "Intro".into() }],
            selected_audio_id: Some(1),
            ..EngineState::default()
        };
        let presenter = imp::PresenterSnapshot::current();
        let full = imp::state_to_json_with(&st, true, &presenter);
        for key in ["audio_tracks", "subtitle_tracks", "chapters"] {
            assert!(full[key].is_array(), "{key}: {full}");
        }
        assert!(full.get("meta_unchanged").is_none(), "{full}");
        // Same as the long-standing entry point.
        assert_eq!(full, imp::state_to_json(&st));
        let delta = imp::state_to_json_with(&st, false, &presenter);
        for key in ["audio_tracks", "subtitle_tracks", "chapters"] {
            assert!(delta.get(key).is_none(), "{key}: {delta}");
        }
        assert_eq!(delta["meta_unchanged"], true);
        // Everything else is there as before.
        assert_eq!(delta["selected_audio_id"], 1);
        let mut without = full.as_object().unwrap().clone();
        for key in ["audio_tracks", "subtitle_tracks", "chapters"] { without.remove(key); }
        without.insert("meta_unchanged".into(), json!(true));
        assert_eq!(Value::Object(without), delta);
    }

    #[test]
    fn fit_flip_y_flag_keeps_the_fit_mode_in_the_low_byte() {
        use veylo_player::FitMode;
        assert_eq!(imp::FIT_FLIP_Y_FLAG, 0x100);
        for (raw, mode) in [(0, FitMode::Fit), (1, FitMode::Fill), (2, FitMode::Stretch), (7, FitMode::Fit)] {
            assert_eq!(imp::split_fit(raw), (mode, false), "{raw}");
            assert_eq!(imp::split_fit(raw | imp::FIT_FLIP_Y_FLAG), (mode, true), "{raw} flipped");
        }
    }

    #[test]
    fn only_state_reading_commands_copy_the_state() {
        for cmd in ["toggle_pause", "audio_dsp"] {
            assert!(imp::command_reads_state(cmd), "{cmd}");
        }
        for cmd in [
            "play", "pause", "seek", "seek_by", "speed", "volume", "muted", "toggle_mute", "select_audio",
            "select_subtitle", "subtitle_enabled", "subtitle_delay", "audio_delay", "step_frame", "stop",
        ] {
            assert!(!imp::command_reads_state(cmd), "{cmd}");
        }
    }

    #[test]
    fn deferred_trim_runs_only_without_a_newer_open_or_close() {
        let _g = serial();
        let rt = rt();
        call(&rt, "rust_player_close", json!({}));
        // Superseded by an open (or another close) before it fires: skipped.
        let stale = imp::schedule_trim();
        imp::cancel_trim();
        assert!(!imp::run_trim_if_current(stale));
        let older = imp::schedule_trim();
        let newer = imp::schedule_trim();
        assert!(!imp::run_trim_if_current(older));
        // The newest one, with no session open, trims.
        assert!(imp::run_trim_if_current(newer));
    }

    #[test]
    fn picture_still_follows_the_engine_without_polls() {
        let _g = serial();
        let rt = rt();
        call(&rt, "rust_player_close", json!({}));
        let Some(path) = audio_clip(&temp_dir().join("still")) else {
            eprintln!("skipping the still watch: ffmpeg could not make the clip");
            return;
        };
        let out = call(&rt, "rust_player_open", json!({ "url": path.to_string_lossy(), "audio_output": false }));
        assert_eq!(out["opened"], true, "{out}");
        let session = out["session"].as_u64().expect("session");
        // Playing: the picture moves (set eagerly by the command).
        call(&rt, "rust_player_command", json!({ "cmd": "play" }));
        assert!(!imp::picture_still_for_test());
        // Nobody polls the state: the end still reaches the presenter, through the pump.
        let deadline = Instant::now() + Duration::from_secs(15);
        while !imp::picture_still_for_test() {
            assert!(Instant::now() < deadline, "the end never reached PICTURE_STILL");
            std::thread::sleep(Duration::from_millis(20));
        }
        let st = call(&rt, "rust_player_state", json!({ "session": session }));
        assert_eq!(st["session"], session, "{st}");
        assert!(st["state"]["ended"] == true || st["state"]["paused"] == true, "{st}");
        call(&rt, "rust_player_close", json!({}));
        assert!(imp::picture_still_for_test());
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn state_since_rev_answers_unchanged_until_something_moves() {
        let _g = serial();
        let rt = rt();
        call(&rt, "rust_player_close", json!({}));
        imp::set_detected_peak_nits_for_test(None);
        // No session: `since` changes nothing.
        assert_eq!(call(&rt, "rust_player_state", json!({ "since": 0 })), json!({ "active": false, "state": null }));
        let Some(path) = audio_clip(&temp_dir().join("since")) else {
            eprintln!("skipping state revisions: ffmpeg could not make the clip");
            return;
        };
        let out = call(&rt, "rust_player_open", json!({ "url": path.to_string_lossy(), "audio_output": false }));
        assert_eq!(out["opened"], true, "{out}");
        assert!(out["rev"].is_u64() && out["meta_rev"].is_u64(), "{out}");
        let r = call(&rt, "rust_player_command", json!({ "cmd": "pause" }));
        assert!(r["rev"].is_u64() && r["meta_rev"].is_u64() && r["state"]["audio_tracks"].is_array(), "{r}");

        // Paused, the engine settles: a poll naming the current revision gets the short answer.
        let deadline = Instant::now() + Duration::from_secs(10);
        let (full, rev) = loop {
            let full = call(&rt, "rust_player_state", json!({}));
            assert_eq!(full["active"], true, "{full}");
            let rev = full["rev"].as_u64().expect("rev");
            assert!(full["state"]["audio_tracks"].is_array(), "no meta_rev sent: full lists {full}");
            let again = call(&rt, "rust_player_state", json!({ "since": rev }));
            if again["unchanged"] == true {
                assert_eq!(again["rev"], rev);
                assert_eq!(again["session"], full["session"]);
                assert_eq!(again["active"], true);
                assert!(again.get("state").is_none(), "no state in a short answer: {again}");
                break (full, rev);
            }
            assert!(Instant::now() < deadline, "the paused engine never settled: {again}");
            std::thread::sleep(Duration::from_millis(50));
        };
        // The revision is per session: naming the active one keeps the short answer, naming
        // another never gets `unchanged` (a stale poll from a closed session).
        let session = full["session"].as_u64().expect("session");
        let same = call(&rt, "rust_player_state", json!({ "since": rev, "session": session }));
        assert_eq!(same["unchanged"], true, "{same}");
        assert_eq!(same["session"], session, "{same}");
        let other = call(&rt, "rust_player_state", json!({ "since": rev, "session": session + 1_000 }));
        assert!(other.get("unchanged").is_none(), "{other}");
        // A stale revision, or diagnostics, always get the full state.
        let stale = call(&rt, "rust_player_state", json!({ "since": rev.wrapping_add(1_000_000) }));
        assert!(stale.get("unchanged").is_none() && stale["state"].is_object(), "{stale}");
        let diag = call(&rt, "rust_player_state", json!({ "since": rev, "diag": true }));
        assert!(diag.get("unchanged").is_none() && diag["state"]["diag"].is_object(), "{diag}");

        // A presenter change the engine's revision does not see (a measured peak) is not missed.
        let rev = loop {
            let st = call(&rt, "rust_player_state", json!({}));
            let rev = st["rev"].as_u64().unwrap();
            if call(&rt, "rust_player_state", json!({ "since": rev }))["unchanged"] == true { break rev; }
            assert!(Instant::now() < deadline, "the paused engine never settled");
        };
        imp::set_detected_peak_nits_for_test(Some(640.0));
        let moved = call(&rt, "rust_player_state", json!({ "since": rev }));
        assert!(moved.get("unchanged").is_none() && moved["state"].is_object(), "{moved}");
        imp::set_detected_peak_nits_for_test(None);

        // The metadata revision: lists left out while the caller's is current.
        let meta_rev = full["meta_rev"].as_u64().expect("meta_rev");
        let delta = loop {
            let delta = call(&rt, "rust_player_state", json!({ "meta_rev": meta_rev }));
            if delta["meta_rev"] == meta_rev { break delta; }
            assert!(Instant::now() < deadline, "metadata kept changing: {delta}");
        };
        assert_eq!(delta["meta_unchanged"], true, "{delta}");
        assert_eq!(delta["state"]["meta_unchanged"], true, "{delta}");
        for key in ["audio_tracks", "subtitle_tracks", "chapters"] {
            assert!(delta["state"].get(key).is_none(), "{key}: {delta}");
        }
        assert!(delta["state"]["position_secs"].is_number(), "{delta}");
        let other = call(&rt, "rust_player_state", json!({ "meta_rev": meta_rev.wrapping_add(1_000_000) }));
        assert!(other.get("meta_unchanged").is_none(), "{other}");
        assert!(other["state"]["audio_tracks"].is_array() && other["state"]["chapters"].is_array(), "{other}");

        call(&rt, "rust_player_close", json!({}));
        assert_eq!(call(&rt, "rust_player_state", json!({ "since": rev })), json!({ "active": false, "state": null }));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn step_frame_command_maps_to_the_engine() {
        use veylo_player::engine::{EngineCommand, EngineState};
        let cmd = imp::engine_command(&json!({ "cmd": "step_frame" }), &EngineState::default()).unwrap();
        assert!(matches!(cmd, EngineCommand::StepFrame));
    }

    #[test]
    fn downloaded_subtitles_keep_their_format_extension() {
        for (link, ext) in [
            ("https://subs.example/a/b/movie.sup?token=x", "sup"),
            ("https://subs.example/MOVIE.SUP", "sup"),
            ("https://subs.example/m.ass", "ass"),
            ("https://subs.example/m.vtt", "vtt"),
            ("https://subs.example/m.ssa", "ssa"),
            ("https://subs.example/m.srt", "srt"),
            ("https://subs.example/download?id=7", "srt"),
            ("https://subs.example/m.exe", "srt"),
        ] {
            assert_eq!(imp::subtitle_ext(&url::Url::parse(link).unwrap()), ext, "{link}");
        }
    }

    /// An HTTP subtitle is fetched with the stream's headers, keeps `.sup`, and a failed fetch
    /// names neither the link's secrets nor the headers.
    #[test]
    fn subtitle_download_sends_headers_and_never_echoes_secrets() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 1024];
            while !req.windows(4).any(|w| w == b"\r\n\r\n") {
                match sock.read(&mut buf) { Ok(0) | Err(_) => break, Ok(n) => req.extend_from_slice(&buf[..n]) }
            }
            let body = b"PG\x00\x00";
            let _ = write!(sock, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
            let _ = sock.write_all(body);
            String::from_utf8_lossy(&req).to_ascii_lowercase()
        });
        let rt = rt();
        let headers = vec![("Authorization".to_owned(), "Bearer SUBHEADER".to_owned()), ("bad name".to_owned(), "x".to_owned())];
        let (path, temp) = rt.block_on(imp::subtitle_path(&format!("http://127.0.0.1:{port}/s/movie.sup?token=SUBTOKEN"), &headers)).unwrap();
        let sent = server.join().unwrap();
        assert!(sent.contains("authorization: bearer subheader"), "{sent}");
        assert_eq!(path.extension().and_then(|e| e.to_str()), Some("sup"));
        assert_eq!(std::fs::read(&path).unwrap(), b"PG\x00\x00");
        assert_eq!(temp.as_deref(), Some(path.as_path()));
        let _ = std::fs::remove_file(&path);

        let err = rt.block_on(imp::subtitle_path(
            "http://127.0.0.1:9/s/movie.sup?token=SUBTOKEN",
            &[("Authorization".to_owned(), "Bearer SUBHEADER".to_owned())],
        )).unwrap_err();
        let text = format!("{err:#}");
        assert!(!text.contains("SUBTOKEN") && !text.contains("SUBHEADER") && !text.contains("127.0.0.1:9"), "secret leaked: {text}");

        // The same through the op: load_subtitle forwards `headers` and its error stays clean.
        let _g = serial();
        call(&rt, "rust_player_close", json!({}));
        let err = rt.block_on(request("rust_player_command", json!({
            "cmd": "load_subtitle", "path": "http://127.0.0.1:9/s.srt?token=SUBTOKEN",
            "headers": [["Authorization", "Bearer SUBHEADER"]],
        }))).unwrap_err();
        let text = format!("{err:#}");
        assert!(!text.contains("SUBTOKEN") && !text.contains("SUBHEADER"), "secret leaked: {text}");
    }

    #[test]
    fn render_hooks_vtable() {
        let _g = serial();
        let hooks = veylo_rust_player_render_hooks();
        assert!(!hooks.is_null());
        let hooks = unsafe { &*hooks };
        assert_eq!(hooks.version, 2);
        // No renderer on this thread: drawing reports an error, shutdown is harmless.
        assert_eq!((hooks.render_gl)(640, 360, 0), -1);
        (hooks.shutdown_gl)();
        // The v2 hooks ignore null and too-small structs, and never panic across the FFI.
        (hooks.report_present)(std::ptr::null());
        (hooks.report_feedback)(std::ptr::null());
        (hooks.report_surface)(std::ptr::null());
        let short = VeyloSurfaceInfo { size: 8, depth: 10, ..VeyloSurfaceInfo::default() };
        (hooks.report_surface)(&short);
        assert_eq!(imp::surface(), None);
        let sample = VeyloPresentSample { size: 4, rc: 1, ..VeyloPresentSample::default() };
        (hooks.report_present)(&sample);
        let info = VeyloSurfaceInfo {
            size: std::mem::size_of::<VeyloSurfaceInfo>() as u32,
            depth: 10,
            transfer: 1,
            peak_nits: 1000,
            hdr_active: 1,
            color_management: 1,
            ..VeyloSurfaceInfo::default()
        };
        (hooks.report_surface)(&info);
        assert_eq!(imp::surface(), Some(info));
        // A presenter going away forgets its surface.
        (hooks.shutdown_gl)();
        assert_eq!(imp::surface(), None);
    }

    // ------------------------------------------------------------------ presentation window

    const MS: i64 = 1_000_000;

    fn sample(rc: i32, seq: u64, start_ms: f64, render_ms: f64, swap_ms: f64) -> VeyloPresentSample {
        let start = (start_ms * MS as f64) as i64;
        let end = start + (render_ms * MS as f64) as i64;
        VeyloPresentSample {
            size: std::mem::size_of::<VeyloPresentSample>() as u32,
            rc,
            commit_seq: seq,
            render_start_ns: start,
            render_end_ns: end,
            swap_end_ns: end + (swap_ms * MS as f64) as i64,
        }
    }

    fn presented(seq: u64, at_ms: f64, refresh_ms: f64, flags: u32) -> VeyloPresentFeedback {
        VeyloPresentFeedback {
            size: std::mem::size_of::<VeyloPresentFeedback>() as u32,
            commit_seq: seq,
            presented_ns: (at_ms * MS as f64) as i64,
            refresh_ns: (refresh_ms * MS as f64) as u32,
            flags,
            discarded: 0,
        }
    }

    #[test]
    fn irregular_hold_follows_the_content_cadence() {
        let (refresh, film) = (1000.0 / 60.0, 1000.0 / 23.976);
        // 3:2 pulldown: 2 and 3 refreshes are the cadence, 1 and 4 break it.
        assert!(!imp::irregular_hold(2.0 * refresh, refresh, film));
        assert!(!imp::irregular_hold(3.0 * refresh, refresh, film));
        assert!(imp::irregular_hold(refresh, refresh, film));
        assert!(imp::irregular_hold(4.0 * refresh, refresh, film));
        // An exact multiple (25 fps at 50 Hz) has a single expected hold.
        assert!(!imp::irregular_hold(40.0, 20.0, 40.0));
        assert!(imp::irregular_hold(60.0, 20.0, 40.0));
        // Unknown figures never count.
        assert!(!imp::irregular_hold(100.0, 0.0, 40.0));
        assert!(!imp::irregular_hold(100.0, 16.7, 0.0));
        assert!(!imp::irregular_hold(0.0, 16.7, 40.0));
    }

    #[test]
    fn present_window_pairs_feedback_and_counts_irregular_holds() {
        let (refresh, film) = (1000.0 / 60.0, 1000.0 / 23.976);
        let mut w = imp::PresentWindow::new(7);
        // Five pictures, presented 2, 3, 2 and then 1 refresh apart (the last one judders).
        let holds = [0.0, 2.0, 3.0, 2.0, 1.0];
        let mut at = 1000.0;
        for (i, hold) in holds.iter().enumerate() {
            at += hold * refresh;
            let seq = i as u64 + 1;
            w.on_present(&sample(1, seq, at - 20.0, 3.0, 0.5), film as f32, false);
            w.on_feedback(&presented(seq, at, refresh, 0x1 | 0x8), film as f32);
        }
        let s = w.summary();
        assert!(s.feedback);
        assert_eq!(s.presented, 5);
        assert_eq!(s.irregular_holds, 1, "{s:?}");
        assert!(s.vsync && s.zero_copy_scanout);
        assert!((s.refresh_ms - refresh as f32).abs() < 0.01, "{s:?}");
        assert_eq!(s.display_interval_ms.n, 4);
        assert_eq!(s.render_ms.n, 5);
        assert!((s.render_ms.p50 - 3.0).abs() < 0.01, "{s:?}");
        // Render start 20 ms before presentation.
        assert_eq!(s.latency_ms.n, 5);
        assert!((s.latency_ms.p50 - 20.0).abs() < 0.01, "{s:?}");
        assert_eq!(s.swap_blocked, 0);

        // Feedback for a commit never made (or from an earlier session) is ignored; a
        // repeated one too.
        w.on_feedback(&presented(99, at + 100.0, refresh, 0), film as f32);
        w.on_feedback(&presented(5, at + 100.0, refresh, 0), film as f32);
        assert_eq!(w.summary().presented, 5);

        // A discarded picture, a slow swap, a failed draw and a clear.
        w.on_present(&sample(1, 6, at + 30.0, 2.0, 5.0), film as f32, false);
        w.on_feedback(&VeyloPresentFeedback { discarded: 1, ..presented(6, 0.0, 0.0, 0) }, film as f32);
        w.on_present(&sample(-1, 0, at + 40.0, 1.0, 0.0), film as f32, false);
        w.on_present(&sample(-2, 0, at + 45.0, 0.0, 0.0), film as f32, false);
        w.on_present(&sample(0, 7, at + 50.0, 1.0, 0.0), film as f32, false);
        w.on_feedback(&presented(7, at + 60.0, refresh, 0), film as f32);
        let s = w.summary();
        assert_eq!((s.presented, s.discarded, s.render_errors, s.swap_blocked), (5, 1, 1, 1), "{s:?}");
        assert_eq!(s.generation, 7);
    }

    #[test]
    fn present_window_without_feedback_is_estimated_from_swaps() {
        let mut w = imp::PresentWindow::new(1);
        for i in 0..10u64 {
            w.on_present(&sample(1, i + 1, 1000.0 + i as f64 * 40.0, 2.0, 0.2), 40.0, false);
        }
        let s = w.summary();
        assert!(!s.feedback);
        assert_eq!(s.presented, 10, "swapped pictures stand in for presented ones");
        assert_eq!(s.interval_ms.n, 9);
        assert!((s.interval_ms.p50 - 40.0).abs() < 0.01, "{s:?}");
        assert_eq!(s.display_interval_ms.n, 0);
        assert_eq!(s.latency_ms.n, 0);
        // No refresh rate without feedback: no cadence verdict either.
        assert_eq!(s.irregular_holds, 0);
        // A paused redraw starts no interval, and playback resuming later adds no long gap.
        w.on_present(&sample(1, 11, 5000.0, 2.0, 0.2), 40.0, true);
        w.on_present(&sample(1, 12, 9000.0, 2.0, 0.2), 40.0, false);
        w.on_present(&sample(1, 13, 9040.0, 2.0, 0.2), 40.0, false);
        let s = w.summary();
        assert_eq!(s.interval_ms.n, 10);
        assert!(s.interval_ms.max < 41.0, "{s:?}");
        assert_eq!(s.spark_interval.seq(), 10);
        assert_eq!(s.spark_render.seq(), 13);
    }

    #[test]
    fn present_window_takes_the_host_refresh_until_feedback_comes() {
        let (refresh, film) = (1000.0 / 60.0, 1000.0 / 23.976);
        let mut w = imp::PresentWindow::new(1);
        // Android: no compositor feedback, the display's refresh rate from the host.
        w.note_host_refresh(refresh as f32);
        let mut at = 1000.0;
        for (i, hold) in [0.0, 2.0, 3.0, 2.0, 1.0, 3.0].iter().enumerate() {
            at += hold * refresh;
            w.on_present(&sample(1, i as u64 + 1, at, 2.0, 0.2), film as f32, false);
        }
        let s = w.summary();
        assert!((s.refresh_ms - refresh as f32).abs() < 0.01, "{s:?}");
        assert_eq!(s.irregular_holds, 1, "the single-refresh hold breaks 3:2: {s:?}");
        // A refresh switch (frame-rate matching to 24 Hz) is followed; nonsense is not.
        w.note_host_refresh(film as f32);
        w.note_host_refresh(f32::NAN);
        w.note_host_refresh(0.0);
        assert!((w.summary().refresh_ms - film as f32).abs() < 0.01);
        // Compositor feedback carries the period itself and wins from then on.
        w.on_feedback(&presented(6, at + 20.0, refresh, 0x1), film as f32);
        w.note_host_refresh(20.0);
        assert!((w.summary().refresh_ms - refresh as f32).abs() < 0.01);
    }

    /// Due times for `n` pictures of `fps` content from `t0`, with `jitter_ms` of alternating
    /// wake-up jitter.
    fn due_times(t0: i64, fps: f64, n: usize, jitter_ms: f64) -> Vec<i64> {
        (0..n)
            .map(|i| {
                let jitter = if i % 2 == 0 { jitter_ms } else { -jitter_ms };
                t0 + ((i as f64 / fps * 1000.0 + jitter) * MS as f64) as i64
            })
            .collect()
    }

    #[test]
    fn present_lead_follows_the_refresh_and_stays_under_the_frame_interval() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        // 24p at 120 Hz: 1.5 x 8.33 ms + 8 ms.
        assert!(close(present_lead_secs(1000.0 / 120.0, 1.001 / 24.0), 0.0205));
        // 24p at 60 Hz: 33 ms, under 3/4 of 41.7 ms (31.3 ms).
        assert!(close(present_lead_secs(1000.0 / 60.0, 1.001 / 24.0), 0.75 * 1.001 / 24.0));
        // 60p at 60 Hz: 3/4 of a frame.
        assert!(close(present_lead_secs(1000.0 / 60.0, 1.0 / 60.0), 0.75 / 60.0));
        // 24 Hz panel: capped at 45 ms... and by the frame interval.
        assert!(close(present_lead_secs(1000.0 / 24.0, 1.0 / 24.0), 0.75 / 24.0));
        // Unknown refresh or content rate: none.
        assert_eq!(present_lead_secs(0.0, 1.0 / 24.0), 0.0);
        assert_eq!(present_lead_secs(f64::NAN, 1.0 / 24.0), 0.0);
        assert_eq!(present_lead_secs(1000.0 / 60.0, 0.0), 0.0);
    }

    /// The pacer's stamps for `due`, each drawn a little after it comes due.
    fn stamps(pacer: &mut PresentPacer, due: &[i64]) -> Vec<i64> {
        due.iter()
            .map(|&d| {
                let now = d + 300_000;
                let stamp = pacer.stamp(d, now).expect("a stamp");
                assert!(stamp <= now, "never ahead of now");
                pacer.stamped(stamp);
                stamp
            })
            .collect()
    }

    /// Steps between stamps in whole refresh periods (and how far off whole they are).
    fn steps(stamps: &[i64], hz: f64) -> Vec<f64> {
        let period = 1e9 / hz;
        stamps.windows(2).map(|w| (w[1] - w[0]) as f64 / period).collect()
    }

    #[test]
    fn present_pacer_steps_by_whole_refreshes_in_the_content_cadence() {
        let t0 = 5_000 * MS;
        for (fps, hz, want) in [
            (24000.0 / 1001.0, 60.0, &[2.0, 3.0][..]),
            (24.0, 120.0, &[5.0][..]),
            (30.0, 60.0, &[2.0][..]),
            (25.0, 50.0, &[2.0][..]),
            (60.0, 60.0, &[1.0][..]),
            (24.0, 24.0, &[1.0][..]),
        ] {
            let mut pacer = PresentPacer::default();
            pacer.set_refresh_hz(hz as f32);
            let s = stamps(&mut pacer, &due_times(t0, fps, 48, 1.0));
            let steps = steps(&s, hz);
            for step in &steps {
                assert!((step - step.round()).abs() < 1e-3, "{fps} fps at {hz} Hz: {steps:?}");
                assert!(want.contains(&step.round()), "{fps} fps at {hz} Hz: {steps:?}");
            }
            // Over time the content's own rate.
            let mean = steps.iter().sum::<f64>() / steps.len() as f64;
            assert!((mean - hz / fps).abs() < 0.1, "{fps} fps at {hz} Hz: mean {mean}");
            if want.len() == 2 {
                // 3:2 pulldown alternates.
                assert!(steps.windows(2).all(|w| w[0] != w[1]), "{steps:?}");
            }
        }
    }

    #[test]
    fn present_pacer_passes_through_without_a_refresh_rate_and_starts_over_after_a_gap() {
        let t0 = 5_000 * MS;
        // Unknown refresh rate: the due time as it is (the plain monotonic stamp).
        let mut pacer = PresentPacer::default();
        pacer.set_refresh_hz(0.0);
        let due = due_times(t0, 24.0, 4, 1.0);
        assert_eq!(stamps(&mut pacer, &due), due);
        // A due time in the future is stamped as due, at most MAX_AHEAD_NS ahead of now;
        // unknown ones are skipped.
        assert_eq!(pacer.stamp(t0 + 9_030 * MS, t0 + 9_000 * MS), Some(t0 + 9_030 * MS));
        assert_eq!(
            pacer.stamp(t0 + 10_000 * MS, t0 + 9_000 * MS),
            Some(t0 + 9_000 * MS + PresentPacer::MAX_AHEAD_NS)
        );
        assert_eq!(pacer.stamp(0, t0), None);
        // Stamps only move forward: nothing left before an earlier `now`.
        pacer.stamped(t0 + 9_000 * MS);
        assert_eq!(pacer.stamp(t0 + 100 * MS, t0 + 100 * MS), None);
        // Handed over ahead of time: the grid line it is due on, not the draw time.
        let mut pacer = PresentPacer::default();
        pacer.set_refresh_hz(60.0);
        let period = (1e9f64 / 60.0).round() as i64;
        let first = pacer.stamp(t0, t0 - 30 * MS).expect("a stamp");
        assert_eq!(first, t0 + period / 4 - period / 2);
        pacer.stamped(first);
        let next = pacer.stamp(t0 + 41_708_333, t0 + 41_708_333 - 30 * MS).expect("a stamp");
        assert_eq!((next - first) % period, 0, "whole refreshes after the first");

        // A pause: the grid starts over at the first picture after it.
        let mut pacer = PresentPacer::default();
        pacer.set_refresh_hz(60.0);
        let before = stamps(&mut pacer, &due_times(t0, 24.0, 6, 0.0));
        let resume = t0 + 3_000 * MS + 7 * MS;
        let after = stamps(&mut pacer, &due_times(resume, 24.0, 6, 0.0));
        assert!(after[0] > *before.last().unwrap());
        let period = (1e9f64 / 60.0).round() as i64;
        assert_eq!(after[0], resume + period / 4 - period / 2, "a quarter period before the due time");
        let after_steps = steps(&after, 60.0);
        assert!(
            after_steps.iter().all(|s| (s - s.round()).abs() < 1e-3 && [2.0, 3.0].contains(&s.round())),
            "{after_steps:?}"
        );
        // A refresh switch re-anchors too; nonsense rates mean unknown.
        pacer.set_refresh_hz(f32::NAN);
        let d = resume + 4_000 * MS;
        assert_eq!(pacer.stamp(d, d), Some(d));
    }

    #[test]
    fn video_fps_prefers_the_container_rate() {
        use veylo_player::engine::EngineState;
        assert_eq!(super::reported_video_fps(23.976, 40.0), 23.976);
        assert_eq!(super::reported_video_fps(0.0, 1000.0 / 23.976), 23.976);
        assert_eq!(super::reported_video_fps(f64::NAN, 40.0), 25.0);
        assert_eq!(super::reported_video_fps(0.0, 0.0), 0.0);
        assert_eq!(super::reported_video_fps(0.0, f32::NAN), 0.0);
        let st = EngineState { video_fps: 50.0, ..EngineState::default() };
        assert_eq!(imp::state_to_json(&st)["video_fps"], 50.0);
        assert_eq!(imp::state_to_json(&EngineState::default())["video_fps"], 0.0);
    }

    #[test]
    fn surface_depth_reports_reach_the_dither() {
        assert_eq!(imp::surface_depth(8), 8);
        assert_eq!(imp::surface_depth(10), 10);
        assert_eq!(imp::surface_depth(16), 16);
        for junk in [0, -1, 33, i32::MAX] {
            assert_eq!(imp::surface_depth(junk), 0, "{junk}");
        }
    }

    #[test]
    fn present_window_publishes_in_batches_and_resets_per_generation() {
        let mut w = imp::PresentWindow::new(3);
        assert!(!w.due(i64::MAX / 2), "nothing to publish yet");
        w.on_present(&sample(1, 1, 1000.0, 1.0, 0.1), 40.0, false);
        w.published(1000 * MS);
        for i in 0..14u64 {
            w.on_present(&sample(1, i + 2, 1001.0 + i as f64, 1.0, 0.1), 40.0, false);
            assert!(!w.due(1010 * MS), "frame {i}");
        }
        w.on_present(&sample(1, 16, 1020.0, 1.0, 0.1), 40.0, false);
        assert!(w.due(1020 * MS), "15 pictures");
        w.published(1020 * MS);
        w.on_present(&sample(1, 17, 1030.0, 1.0, 0.1), 40.0, false);
        assert!(!w.due(1030 * MS));
        assert!(w.due(1020 * MS + 250 * MS), "250 ms");
        w.on_feedback(&presented(17, 1040.0, 16.6, 0), 40.0);
        assert!(w.summary().presented > 0);
        // A new session starts everything over.
        w.sync(3);
        assert_eq!(w.summary().render_ms.n, 17);
        w.sync(4);
        let s = w.summary();
        assert_eq!((s.generation, s.render_ms.n, s.presented, s.feedback), (4, 0, 0, false));
        w.on_feedback(&presented(17, 1050.0, 16.6, 0), 40.0);
        assert_eq!(w.summary().presented, 0, "an earlier session's commit");
    }

    // ------------------------------------------------------------------ diag payload

    fn keys(v: &Value) -> Vec<String> {
        let mut k: Vec<String> = v.as_object().unwrap_or_else(|| panic!("not an object: {v}")).keys().cloned().collect();
        k.sort();
        k
    }

    fn assert_keys(v: &Value, expected: &[&str]) {
        let mut e: Vec<String> = expected.iter().map(|s| s.to_string()).collect();
        e.sort();
        assert_eq!(keys(v), e, "{v}");
    }

    fn assert_stats(v: &Value) {
        assert_keys(v, &["max", "mean", "n", "p50", "p95"]);
        for k in ["max", "mean", "p50", "p95"] {
            assert!(v[k].as_f64().is_some_and(f64::is_finite), "{k}: {v}");
        }
        assert!(v["n"].is_u64(), "{v}");
    }

    fn assert_stats_or_null(v: &Value) {
        if !v.is_null() { assert_stats(v); }
    }

    fn assert_one_of(v: &Value, allowed: &[&str]) {
        let s = v.as_str().unwrap_or_else(|| panic!("not a string: {v}"));
        assert!(allowed.contains(&s), "{s:?} not in {allowed:?}");
    }

    fn assert_numbers(v: &Value) {
        for n in v.as_array().unwrap_or_else(|| panic!("not a list: {v}")) {
            assert!(n.as_f64().is_some_and(f64::is_finite), "{v}");
        }
    }

    /// Every key, nested object and fixed name `rust_player_diagnostics.dart` reads.
    fn assert_diag_schema(d: &Value) {
        assert_keys(d, &["engine", "present", "render", "seq", "spark", "surface", "uptime_ms", "v"]);
        assert_eq!(d["v"], 1);
        assert!(d["seq"].is_u64() && d["uptime_ms"].is_u64(), "{d}");
        let e = &d["engine"];
        assert_keys(e, &[
            "audio", "content_frame_ms", "decode_ms", "decoder", "deliver_interval_ms", "drops", "late_ms", "net",
            "queues", "rebuffer", "source",
        ]);
        assert!(e["content_frame_ms"].is_f64());
        for k in ["decode_ms", "late_ms", "deliver_interval_ms"] { assert_stats(&e[k]); }
        assert_keys(&e["drops"], &["decode_error", "fallback_flush", "host_overflow", "late_sync", "preroll_discarded"]);
        let rb = &e["rebuffer"];
        assert_keys(rb, &[
            "count", "current_ms", "last_cause", "last_seek_ms", "reconnect_attempts", "reconnect_successes",
            "startup_ms", "total_ms",
        ]);
        assert_one_of(&rb["last_cause"], &["none", "video", "audio", "network"]);
        assert!(rb["startup_ms"].is_null() || rb["startup_ms"].is_u64());
        let dec = &e["decoder"];
        assert_keys(dec, &[
            "fallback_after_frames", "fallback_at_secs", "fallback_reason", "hw", "hw_faults", "initial_hw_failures",
            "zc_tight",
        ]);
        assert_one_of(&dec["fallback_reason"], &["none", "session_dead", "initial_failures", "no_software_decoder"]);
        assert!(dec["hw"].is_boolean() && dec["zc_tight"].is_boolean());
        let au = &e["audio"];
        assert_keys(au, &[
            "buffered_ms", "callback_interval_ms", "clock_snaps", "device_latency_ms", "gap_fill_ms", "gap_fills",
            "output_latency_ms", "server_near_underruns", "short_callbacks", "underrun_ms", "underruns",
        ]);
        assert_stats(&au["callback_interval_ms"]);
        assert_keys(&e["queues"], &[
            "audio_high_water_ms", "audio_ms", "frame_channel", "http_ahead_secs", "pending_max", "pending_packets",
            "video", "video_max",
        ]);
        assert_keys(&e["net"], &["connection_resets", "failed_requests", "read_stall_ms", "read_stalls", "retries"]);
        let src = &e["source"];
        assert_keys(src, &[
            "bit_depth", "dolby_vision", "mastering_max_nits", "max_cll", "max_fall", "primaries", "range", "transfer",
        ]);
        assert_one_of(&src["range"], &["limited", "full"]);
        assert_one_of(&src["primaries"], &["bt709", "bt601", "bt2020", "dv_ipt"]);
        assert_one_of(&src["transfer"], &["sdr", "pq", "hlg"]);

        let r = &d["render"];
        assert_keys(r, &[
            "detected_peak_nits", "errors", "gpu_ms", "handoff_ms", "import_ms", "ms", "output_gamut", "passthrough",
            "path", "perceptual_gamut", "source_peak_nits", "target_nits", "ten_bit_upload", "tone_map", "upload_ms",
        ]);
        assert_stats(&r["ms"]);
        assert_stats(&r["handoff_ms"]);
        for k in ["gpu_ms", "upload_ms", "import_ms"] { assert_stats_or_null(&r[k]); }
        let path = r["path"].as_str().unwrap();
        assert!(
            ["none", "cpu_upload", "mediacodec_surface"].contains(&path)
                || (path.starts_with("dmabuf") && path.split('_').skip(1).all(|p| (1..=16).contains(&p.len())
                    && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
                    && path.split('_').count() <= 4),
            "{path}"
        );
        assert_one_of(&r["tone_map"], &["spline", "bt2390", "hable", "reinhard", "none"]);
        assert_one_of(&r["output_gamut"], &["bt709", "p3"]);
        assert!(r["detected_peak_nits"].is_null() || r["detected_peak_nits"].is_f64());

        let p = &d["present"];
        assert_keys(p, &[
            "discarded", "display_interval_ms", "estimated", "feedback", "interval_ms", "irregular_holds",
            "latency_ms", "path", "presented", "refresh_ms", "superseded", "swap_blocked", "swap_ms", "vsync",
            "zero_copy_scanout",
        ]);
        assert_one_of(&p["path"], &["wayland", "x11_texture", "none"]);
        assert_stats(&p["swap_ms"]);
        assert_stats(&p["interval_ms"]);
        assert_stats_or_null(&p["display_interval_ms"]);
        assert_stats_or_null(&p["latency_ms"]);
        assert_eq!(p["estimated"].as_bool(), p["feedback"].as_bool().map(|f| !f));

        let s = &d["surface"];
        assert_keys(s, &[
            "can_hlg", "can_p3", "can_pq", "color_management", "depth", "hdr_active", "p3_active", "peak_nits",
            "rejected_descriptions", "transfer", "wide_gamut",
        ]);
        assert_one_of(&s["transfer"], &["sdr", "pq", "hlg"]);

        let sp = &d["spark"];
        assert_keys(sp, &["decode_ms", "interval_ms", "render_ms", "seq"]);
        assert!(sp["seq"].is_u64());
        for k in ["interval_ms", "decode_ms", "render_ms"] { assert_numbers(&sp[k]); }
        assert!(!d.to_string().contains("NaN"));
    }

    #[test]
    fn android_hardware_buffer_paths_have_their_own_diag_names() {
        use veylo_player::render::dmabuf_egl::{DmaBufImportPath, DrawInfo, DrawPath};
        for (path, name) in [
            (DmaBufImportPath::HardwareBufferYuv, "dmabuf_ahb_yuv"),
            (DmaBufImportPath::HardwareBufferExternal, "dmabuf_ahb_driver"),
        ] {
            let inputs = imp::DiagInputs {
                draw: Some(DrawInfo { path: DrawPath::DmaBuf(path), ..Default::default() }),
                ..Default::default()
            };
            let d = imp::diag_json(&inputs);
            // The Dart parser's `dmabuf(_[a-z0-9]{1,16}){0,3}` shape included.
            assert_diag_schema(&d);
            assert_eq!(d["render"]["path"], name);
        }
    }

    #[test]
    fn diag_json_reports_direct_to_display_output() {
        let inputs = imp::DiagInputs {
            draw: Some(veylo_player::render::DrawInfo {
                path: veylo_player::render::DrawPath::CpuUpload,
                ..Default::default()
            }),
            direct: Some(veylo_player::hwdec::direct_output::DirectStats { rendered: 240, discarded: 3, late: 1 }),
            ..Default::default()
        };
        let d = imp::diag_json(&inputs);
        assert_diag_schema(&d);
        assert_eq!(d["render"]["path"], "mediacodec_surface");
        assert_eq!(d["present"]["presented"], 240);
        assert_eq!(d["present"]["discarded"], 3);
    }

    #[test]
    fn diag_json_matches_the_dart_schema() {
        use veylo_player::diag::{FallbackReason, PlaybackDiagnostics, RebufferCause};
        use veylo_player::render::dmabuf_egl::{DmaBufImportPath, DrawInfo, DrawPath, HdrToneMapMode};
        use veylo_player::{ColorSpace, TransferFunction};
        // Defaults (no presenter yet) already have the full shape.
        let empty = imp::diag_json(&imp::DiagInputs::default());
        assert_diag_schema(&empty);
        assert_eq!(empty["present"]["path"], "none");
        assert_eq!(empty["present"]["estimated"], true);
        assert_eq!(empty["surface"]["depth"], 8);
        assert_eq!(empty["render"]["gpu_ms"], Value::Null);
        assert_eq!(empty["engine"]["rebuffer"]["startup_ms"], Value::Null);

        let mut engine = PlaybackDiagnostics { seq: 42, uptime_ms: 9000, content_frame_ms: 41.708, ..Default::default() };
        engine.decoder.fallback_reason = FallbackReason::InitialFailures;
        engine.rebuffer.last_cause = RebufferCause::Network;
        engine.rebuffer.startup_ms = Some(350);
        engine.source.transfer = TransferFunction::Pq;
        engine.source.primaries = ColorSpace::DolbyVisionIpt;
        engine.source.full_range = true;
        engine.audio.underrun_ms = f32::NAN;
        engine.spark_decode.push(4.25);
        let mut w = imp::PresentWindow::new(1);
        w.on_present(&sample(1, 1, 100.0, 3.0, 0.5), 41.708, false);
        w.on_feedback(&presented(1, 125.0, 1000.0 / 60.0, 0x1), 41.708);
        w.note_draw(&DrawInfo {
            path: DrawPath::DmaBuf(DmaBufImportPath::ExternalOes),
            import_ms: 0.4,
            gpu_ms: Some(1.5),
            ..Default::default()
        });
        let inputs = imp::DiagInputs {
            engine,
            present: Some(w.summary()),
            draw: Some(DrawInfo {
                path: DrawPath::DmaBuf(DmaBufImportPath::ExternalOes),
                tone_map: HdrToneMapMode::Bt2390,
                target_nits: 203.0,
                ..Default::default()
            }),
            surface: Some(VeyloSurfaceInfo { depth: 10, transfer: 2, path: 1, can_p3: 1, ..Default::default() }),
            superseded: 3,
            detected_peak_nits: Some(812.456),
            ..Default::default()
        };
        let d = imp::diag_json(&inputs);
        assert_diag_schema(&d);
        assert_eq!((d["seq"].clone(), d["uptime_ms"].clone()), (json!(42), json!(9000)));
        assert_eq!(d["engine"]["content_frame_ms"], 41.71);
        assert_eq!(d["engine"]["decoder"]["fallback_reason"], "initial_failures");
        assert_eq!(d["engine"]["rebuffer"]["last_cause"], "network");
        assert_eq!(d["engine"]["rebuffer"]["startup_ms"], 350);
        assert_eq!(d["engine"]["source"]["primaries"], "dv_ipt");
        assert_eq!(d["engine"]["source"]["range"], "full");
        assert_eq!(d["engine"]["audio"]["underrun_ms"], 0.0, "NaN never reaches JSON");
        assert_eq!(d["render"]["path"], "dmabuf_external_oes");
        assert_eq!(d["render"]["tone_map"], "bt2390");
        assert_eq!(d["render"]["detected_peak_nits"], 812.46);
        assert_eq!(d["render"]["import_ms"]["n"], 1);
        assert_eq!(d["render"]["upload_ms"], Value::Null);
        assert_eq!(d["render"]["gpu_ms"]["p50"], 1.5);
        assert_eq!(d["present"]["path"], "x11_texture");
        assert_eq!(d["present"]["feedback"], true);
        assert_eq!(d["present"]["estimated"], false);
        assert_eq!(d["present"]["presented"], 1);
        assert_eq!(d["present"]["superseded"], 3);
        assert_eq!(d["present"]["vsync"], true);
        assert_eq!(d["present"]["refresh_ms"], 16.67);
        assert_eq!(d["present"]["latency_ms"]["p50"], 25.0);
        assert_eq!(d["surface"]["transfer"], "hlg");
        assert_eq!(d["surface"]["depth"], 10);
        assert_eq!(d["surface"]["can_p3"], true);
        assert_eq!(d["spark"]["decode_ms"], json!([4.25]));
        assert_eq!(d["spark"]["render_ms"], json!([3.0]));
        assert_eq!(d["spark"]["seq"], 1);
        // An SDR picture is not tone mapped, whatever the setting.
        let mut sdr = inputs;
        sdr.engine.source.transfer = TransferFunction::Sdr;
        assert_eq!(imp::diag_json(&sdr)["render"]["tone_map"], "none");
    }

    /// A 3 s audio-only clip in `dir`, or None without ffmpeg.
    fn audio_clip(dir: &std::path::Path) -> Option<PathBuf> {
        std::fs::create_dir_all(dir).ok()?;
        let out = dir.join("native-diag-audio.mka");
        let made = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=3"])
            .args(["-c:a", "aac", "-ac", "2"])
            .arg(&out)
            .status()
            .is_ok_and(|s| s.success());
        made.then_some(out)
    }

    #[test]
    fn state_diag_flag_attaches_schema_and_omits_when_false() {
        let _g = serial();
        let rt = rt();
        call(&rt, "rust_player_close", json!({}));
        // No session: nothing to diagnose.
        assert_eq!(call(&rt, "rust_player_state", json!({ "diag": true })), json!({ "active": false, "state": null }));
        let Some(path) = audio_clip(&temp_dir()) else {
            eprintln!("skipping diag op: ffmpeg could not make the clip");
            return;
        };
        let out = call(&rt, "rust_player_open", json!({ "url": path.to_string_lossy(), "audio_output": false }));
        assert_eq!(out["opened"], true, "{out}");
        assert!(out["state"].get("diag").is_none(), "{out}");
        for req in [json!({}), json!({ "diag": false }), json!({ "diag": "yes" })] {
            let st = call(&rt, "rust_player_state", req.clone());
            assert_eq!(st["active"], true);
            assert!(st["state"].get("diag").is_none(), "{req}: {st}");
        }
        let st = wait_for_diag(&rt);
        assert_diag_schema(&st["state"]["diag"]);
        // The command answer stays small too.
        let r = call(&rt, "rust_player_command", json!({ "cmd": "pause" }));
        assert!(r["state"].get("diag").is_none(), "{r}");
        assert!(imp::picture_still_for_test(), "a pause holds the picture at once");
        call(&rt, "rust_player_close", json!({}));
        assert!(imp::picture_still_for_test());
        let _ = std::fs::remove_file(path);
    }

    /// Polls with `diag` until the engine has published a snapshot.
    fn wait_for_diag(rt: &tokio::runtime::Runtime) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let st = call(rt, "rust_player_state", json!({ "diag": true }));
            if st["state"]["diag"]["seq"].as_u64().unwrap_or(0) > 0 { return st; }
            assert!(Instant::now() < deadline, "no diagnostics snapshot: {st}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn state_diag_redacts_urls_tokens_headers_and_paths() {
        let _g = serial();
        let rt = rt();
        call(&rt, "rust_player_close", json!({}));
        // A stream whose location and headers are full of secrets.
        let dir = temp_dir().join("TOKENSECRET-host.cdn.example.com");
        let Some(path) = audio_clip(&dir) else {
            eprintln!("skipping diag redaction: ffmpeg could not make the clip");
            return;
        };
        let out = call(&rt, "rust_player_open", json!({
            "url": path.to_string_lossy(),
            "headers": [["Authorization", "Bearer HEADERSECRET"], ["Cookie", "session=COOKIESECRET"]],
            "audio_output": false,
        }));
        assert_eq!(out["opened"], true, "{out}");
        let st = wait_for_diag(&rt);
        let diag = st["state"]["diag"].to_string();
        let dir_text = dir.to_string_lossy().into_owned();
        for needle in [
            "://", "TOKENSECRET", "token", "example.com", "cdn.", "HEADERSECRET", "COOKIESECRET", "Bearer",
            "Authorization", "/home", "/tmp", dir_text.as_str(), "native-diag-audio",
        ] {
            assert!(!diag.contains(needle), "{needle:?} leaked into diag: {diag}");
        }
        // Not a single path or URL-like string: every string is a short fixed name.
        fn strings(v: &Value, out: &mut Vec<String>) {
            match v {
                Value::String(s) => out.push(s.clone()),
                Value::Array(a) => a.iter().for_each(|v| strings(v, out)),
                Value::Object(m) => m.values().for_each(|v| strings(v, out)),
                _ => {}
            }
        }
        let mut found = Vec::new();
        strings(&st["state"]["diag"], &mut found);
        for s in found {
            assert!(s.len() <= 32 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'), "{s:?}");
        }
        call(&rt, "rust_player_close", json!({}));
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    static WAKES: AtomicUsize = AtomicUsize::new(0);
    extern "C" fn count_wake(_: *mut libc::c_void) { WAKES.fetch_add(1, Ordering::SeqCst); }

    #[test]
    fn probe_answers() {
        let _g = serial();
        let rt = rt();
        let p = call(&rt, "rust_player_probe", json!({}));
        assert!(p["supported"].is_boolean(), "{p}");
        assert!(p["profiles"].is_array(), "{p}");
        assert!(p["zero_copy_ready"].is_boolean(), "{p}");
        assert!(p["sw_codecs"].is_array(), "{p}");
        let sw: Vec<String> = p["sw_codecs"].as_array().unwrap().iter().map(|c| c.as_str().unwrap().to_owned()).collect();
        assert!(sw.iter().all(|c| ["h264", "hevc", "vp9", "av1"].contains(&c.as_str())), "{p}");
        let vaapi_ok = p["vaapi_device"].is_string();
        assert_eq!(p["supported"], vaapi_ok || !sw.is_empty(), "{p}");
        // The keys every OS answers.
        assert_eq!(p["platform"], "linux", "{p}");
        assert_eq!(p["swdec_codecs"], p["sw_codecs"], "{p}");
        assert!(p["hw_codecs"].is_array(), "{p}");
        assert!(p["opus"].is_boolean(), "{p}");
        assert_eq!(p["zero_copy"], p["zero_copy_ready"], "{p}");
        assert_eq!(p["hw_backend"].is_null(), !vaapi_ok, "{p}");
        let hw: Vec<&str> = p["hw_codecs"].as_array().unwrap().iter().map(|c| c.as_str().unwrap()).collect();
        assert!(hw.iter().all(|c| ["h264", "hevc", "vp9", "av1"].contains(c)), "{p}");
    }

    #[test]
    fn downloaded_subtitles_go_under_the_cache_root() {
        let _g = serial();
        let root = temp_dir().join("cache-root");
        veylo_player::io::set_cache_root(root.clone());
        let dir = imp::subtitle_temp_dir();
        assert_eq!(dir, root.join("subtitles"));
        assert!(dir.is_dir());
        // An unusable root (a file) falls back to the system temp dir.
        let file = temp_dir().join("not-a-dir");
        std::fs::write(&file, b"x").unwrap();
        veylo_player::io::set_cache_root(file);
        assert_eq!(imp::subtitle_temp_dir(), std::env::temp_dir());
        veylo_player::io::set_cache_root(root);
    }

    #[test]
    fn open_with_prefer_hwdec_false_decodes_in_software() {
        let _g = serial();
        let rt = rt();
        let Some(path) = clip("native-sw-h264.mkv", &["-c:v", "libx264", "-g", "10", "-bf", "0", "-pix_fmt", "yuv420p"]) else {
            eprintln!("skipping software open: ffmpeg could not make the clip");
            return;
        };
        let out = call(&rt, "rust_player_open", json!({
            "url": path.to_string_lossy(), "prefer_hwdec": false, "prefer_dmabuf": true, "audio_output": false,
        }));
        if !sw_has("h264") {
            assert_eq!(out["opened"], false, "{out}");
            assert_eq!(out["fallback"], true, "{out}");
            eprintln!("skipping software playback: no OpenH264 ({})", out["reason"]);
            let _ = std::fs::remove_file(path);
            return;
        }
        assert_eq!(out["opened"], true, "{out}");
        let st = wait_for(&rt, "software frames", |s| s["state"]["decoded_frames"].as_u64().unwrap_or(0) > 3);
        assert!(st["state"]["hwdec"].as_str().unwrap_or("").starts_with("sw-"), "expected a software decoder: {st}");
        assert_eq!(st["state"]["zero_copy_active"], false, "{st}");
        call(&rt, "rust_player_close", json!({}));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn open_with_audio_url_plays_and_never_echoes_it() {
        let _g = serial();
        let rt = rt();
        call(&rt, "rust_player_close", json!({}));
        // A broken separate audio stream falls back without echoing its URL.
        let Some(path) = clip("native-dual-h264.mkv", &["-c:v", "libx264", "-pix_fmt", "yuv420p"]) else {
            eprintln!("skipping audio_url: ffmpeg could not make the clip");
            return;
        };
        let out = call(&rt, "rust_player_open", json!({
            "url": path.to_string_lossy(), "audio_url": "http://127.0.0.1:9/a.m4a?token=AUDIOSECRET",
            "audio_output": false,
        }));
        assert_eq!(out["opened"], false, "{out}");
        assert!(!out.to_string().contains("AUDIOSECRET"), "secret leaked: {out}");
        // A blank audio_url is ignored.
        let out = call(&rt, "rust_player_open", json!({
            "url": path.to_string_lossy(), "audio_url": "  ", "prefer_hwdec": false, "audio_output": false,
        }));
        if sw_has("h264") {
            assert_eq!(out["opened"], true, "{out}");
        }
        call(&rt, "rust_player_close", json!({}));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn unsupported_file_falls_back() {
        let _g = serial();
        let rt = rt();
        let junk = temp_dir().join("not-a-video.mp4");
        std::fs::write(&junk, b"this is not a media file at all, just words").unwrap();
        let out = call(&rt, "rust_player_open", json!({ "url": junk.to_string_lossy(), "audio_output": false }));
        assert_eq!(out["opened"], false, "{out}");
        assert_eq!(out["fallback"], true, "{out}");
        assert!(out["reason"].is_string(), "{out}");
        assert!(!out["reason"].as_str().unwrap().contains("not-a-video"), "path leaked: {out}");
        assert_eq!(call(&rt, "rust_player_state", json!({}))["active"], false);
        // A missing file over HTTP-looking secret query falls back without echoing the URL.
        let out = call(&rt, "rust_player_open", json!({
            "url": "http://127.0.0.1:9/stream.mkv?token=TOPSECRET", "headers": [["Authorization", "Bearer HEADERSECRET"]],
            "audio_output": false,
        }));
        assert_eq!(out["fallback"], true, "{out}");
        let text = out.to_string();
        assert!(!text.contains("TOPSECRET") && !text.contains("HEADERSECRET"), "secret leaked: {text}");
        let _ = std::fs::remove_file(junk);
    }

    #[test]
    fn a_frame_drawn_across_a_close_is_not_kept() {
        let _g = serial();
        assert!(imp::frame_kept_after_draw_for_test(false), "kept for redraws");
        assert!(!imp::frame_kept_after_draw_for_test(true), "a close mid-draw wins");
    }

    #[test]
    fn command_without_session_is_an_error() {
        let _g = serial();
        let rt = rt();
        call(&rt, "rust_player_close", json!({}));
        assert!(rt.block_on(request("rust_player_command", json!({ "cmd": "pause" }))).is_err());
        assert!(rt.block_on(request("rust_player_command", json!({ "cmd": "bogus" }))).is_err());
    }

    fn full_session(name: &str, codec_args: &[&str], profile: &str, sw_codec: &str) {
        let _g = serial();
        let rt = rt();
        let Some(path) = clip(name, codec_args) else {
            eprintln!("skipping {name}: ffmpeg could not make the clip");
            return;
        };
        let sub = temp_dir().join(format!("{name}.srt"));
        std::fs::write(&sub, "1\n00:00:00,000 --> 00:00:05,000\nHello native\n\n").unwrap();
        (veylo_rust_player_render_hooks_ref().set_wakeup)(Some(count_wake), std::ptr::null_mut());
        let out = call(&rt, "rust_player_open", json!({
            "url": path.to_string_lossy(), "headers": [], "start_secs": 0.0,
            "external_sub": sub.to_string_lossy(), "prefer_dmabuf": true, "audio_output": false,
        }));
        if !vaapi_has(profile) && !sw_has(sw_codec) {
            // No hardware or software decoder here: libmpv takes over.
            assert_eq!(out["opened"], false, "{out}");
            assert_eq!(out["fallback"], true, "{out}");
            eprintln!("skipping {name} playback: no {profile} VA-API profile or {sw_codec} software decoder ({})", out["reason"]);
            (veylo_rust_player_render_hooks_ref().set_wakeup)(None, std::ptr::null_mut());
            return;
        }
        assert_eq!(out["opened"], true, "{out}");
        assert_eq!(out["fallback"], false);
        let st = wait_for(&rt, "first frames", |s| s["state"]["decoded_frames"].as_u64().unwrap_or(0) > 3);
        assert_eq!(st["active"], true);
        assert!(imp::has_frame(), "the pump stored no picture");
        assert!(WAKES.load(Ordering::SeqCst) > 0, "no wakeup was sent");
        assert_eq!(st["state"]["width"], 320, "{st}");
        assert!(st["state"]["has_external_subtitle"] == true, "{st}");

        let r = call(&rt, "rust_player_command", json!({ "cmd": "pause" }));
        assert_eq!(r["ok"], true);
        wait_for(&rt, "pause", |s| s["state"]["paused"] == true);
        call(&rt, "rust_player_command", json!({ "cmd": "volume", "volume": 9.0 }));
        wait_for(&rt, "volume clamp", |s| (s["state"]["volume"].as_f64().unwrap() - 1.5).abs() < 1e-9);
        call(&rt, "rust_player_command", json!({ "cmd": "subtitle_delay", "secs": 0.5 }));
        wait_for(&rt, "subtitle delay", |s| (s["state"]["subtitle_delay_secs"].as_f64().unwrap() - 0.5).abs() < 1e-9);
        call(&rt, "rust_player_command", json!({ "cmd": "seek", "secs": 1.0 }));
        call(&rt, "rust_player_command", json!({ "cmd": "play" }));
        wait_for(&rt, "seek + play", |s| s["state"]["paused"] == false && s["state"]["position_secs"].as_f64().unwrap() >= 1.0);
        call(&rt, "rust_player_command", json!({ "cmd": "toggle_mute" }));
        wait_for(&rt, "mute", |s| s["state"]["muted"] == true);
        assert!(rt.block_on(request("rust_player_command", json!({ "cmd": "seek", "secs": "x" }))).is_err());

        let closed = call(&rt, "rust_player_close", json!({}));
        assert_eq!(closed["closed"], true);
        assert_eq!(closed["was_active"], true);
        assert!(!imp::is_active());
        assert!(!imp::has_frame(), "pictures outlived the session");
        assert_eq!(call(&rt, "rust_player_state", json!({})), json!({ "active": false, "state": null }));
        (veylo_rust_player_render_hooks_ref().set_wakeup)(None, std::ptr::null_mut());
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(sub);
    }

    #[test]
    fn video_settings_merge_clamp_and_work_without_a_session() {
        let _g = serial();
        let rt = rt();
        call(&rt, "rust_player_close", json!({}));
        // The defaults: the spline curve with dynamic peak, contrast recovery and perceptual
        // gamut mapping to BT.709.
        let d = imp::default_video_settings();
        assert_eq!(d.hdr_tone_map, veylo_player::render::dmabuf_egl::HdrToneMapMode::Spline);
        assert_eq!(d.output_gamut, veylo_player::render::dmabuf_egl::OutputGamut::Bt709);
        assert!(d.high_quality_scaling && d.dynamic_peak && d.perceptual_gamut);
        assert!((d.contrast_recovery - 0.3).abs() < 1e-6);
        let r = call(&rt, "rust_player_command", json!({ "cmd": "video_settings" }));
        let v = &r["video_settings"];
        assert_eq!(v["hdr_tone_map"], "spline", "{r}");
        assert_eq!(v["output_gamut"], "bt709", "{r}");
        assert_eq!(v["dynamic_peak"], true, "{r}");
        assert_eq!(v["perceptual_gamut"], true, "{r}");
        assert!((v["contrast_recovery"].as_f64().unwrap() - 0.3).abs() < 1e-6, "{r}");
        let r = call(&rt, "rust_player_command", json!({
            "cmd": "video_settings", "brightness": 0.2, "saturation": 9.0, "hdr_tone_map": "hable",
        }));
        assert_eq!(r["ok"], true, "{r}");
        let v = &r["video_settings"];
        assert!((v["brightness"].as_f64().unwrap() - 0.2).abs() < 1e-6, "{r}");
        assert_eq!(v["saturation"], 2.0, "clamped: {r}");
        assert_eq!(v["contrast"], 1.0, "untouched: {r}");
        assert_eq!(v["hdr_tone_map"], "hable");
        // A partial update keeps the other fields.
        let r = call(&rt, "rust_player_command", json!({ "cmd": "video_settings", "sharpness": 0.5 }));
        let v = &r["video_settings"];
        assert_eq!(v["sharpness"], 0.5);
        assert_eq!(v["hdr_tone_map"], "hable");
        assert!((v["brightness"].as_f64().unwrap() - 0.2).abs() < 1e-6, "{r}");
        assert_eq!(imp::video_settings().sharpness, 0.5);
        for bad in [json!({ "cmd": "video_settings", "hdr_tone_map": "aces" }), json!({ "cmd": "video_settings", "gamma": "x" })] {
            assert!(rt.block_on(request("rust_player_command", bad)).is_err());
        }
        assert_eq!(imp::video_settings().sharpness, 0.5, "a bad update changes nothing");
        // Back to neutral for the other tests.
        call(&rt, "rust_player_command", json!({
            "cmd": "video_settings", "brightness": 0.0, "contrast": 1.0, "saturation": 1.0, "gamma": 1.0,
            "sharpness": 0.0, "deband": 0.0, "hdr_target_nits": 203.0, "hdr_tone_map": "spline",
        }));
        assert_eq!(imp::video_settings(), imp::default_video_settings());
    }

    #[test]
    fn video_settings_hdr_curve_gamut_and_analysis() {
        use veylo_player::render::dmabuf_egl::{HdrToneMapMode, OutputGamut};
        let _g = serial();
        let rt = rt();
        let d = imp::default_video_settings();
        let r = call(&rt, "rust_player_command", json!({
            "cmd": "video_settings", "hdr_tone_map": "bt2390", "output_gamut": "p3", "dynamic_peak": false,
            "contrast_recovery": 0.75, "perceptual_gamut": false,
        }));
        let v = &r["video_settings"];
        assert_eq!(v["hdr_tone_map"], "bt2390", "{r}");
        assert_eq!(v["output_gamut"], "p3", "{r}");
        assert_eq!(v["dynamic_peak"], false, "{r}");
        assert_eq!(v["perceptual_gamut"], false, "{r}");
        assert!((v["contrast_recovery"].as_f64().unwrap() - 0.75).abs() < 1e-6, "{r}");
        let s = imp::video_settings();
        assert_eq!((s.hdr_tone_map, s.output_gamut), (HdrToneMapMode::Bt2390, OutputGamut::DisplayP3));
        // Back to spline and BT.709; contrast recovery is clamped to 0..=1.
        let r = call(&rt, "rust_player_command", json!({
            "cmd": "video_settings", "hdr_tone_map": "spline", "output_gamut": "bt709", "contrast_recovery": 4.0,
        }));
        let v = &r["video_settings"];
        assert_eq!(v["hdr_tone_map"], "spline", "{r}");
        assert_eq!(v["output_gamut"], "bt709", "{r}");
        assert_eq!(v["contrast_recovery"], 1.0, "clamped: {r}");
        assert_eq!(v["dynamic_peak"], false, "untouched: {r}");
        let r = call(&rt, "rust_player_command", json!({ "cmd": "video_settings", "contrast_recovery": -1.0 }));
        assert_eq!(r["video_settings"]["contrast_recovery"], 0.0, "clamped: {r}");
        let before = imp::video_settings();
        for bad in [
            json!({ "cmd": "video_settings", "output_gamut": "rec2020" }),
            json!({ "cmd": "video_settings", "output_gamut": 1 }),
            json!({ "cmd": "video_settings", "dynamic_peak": "yes" }),
            json!({ "cmd": "video_settings", "perceptual_gamut": 0 }),
            json!({ "cmd": "video_settings", "contrast_recovery": "high" }),
        ] {
            assert!(rt.block_on(request("rust_player_command", bad)).is_err());
        }
        assert_eq!(imp::video_settings(), before, "a bad update changes nothing");
        // Back to the defaults for the other tests.
        call(&rt, "rust_player_command", json!({
            "cmd": "video_settings", "dynamic_peak": true, "contrast_recovery": 0.3, "perceptual_gamut": true,
        }));
        assert_eq!(imp::video_settings(), d);
    }

    #[test]
    fn state_json_reports_the_detected_hdr_peak() {
        use veylo_player::engine::EngineState;
        use veylo_player::TransferFunction;
        let _g = serial();
        let state = |transfer| EngineState { transfer, ..EngineState::default() };
        imp::set_detected_peak_nits_for_test(Some(812.5));
        for t in [TransferFunction::Pq, TransferFunction::Hlg] {
            assert_eq!(imp::state_to_json(&state(t))["detected_peak_nits"], 812.5);
        }
        assert_eq!(imp::state_to_json(&state(TransferFunction::Sdr))["detected_peak_nits"], Value::Null);
        imp::clear_frames_for_test();
        assert_eq!(imp::state_to_json(&state(TransferFunction::Pq))["detected_peak_nits"], Value::Null);
        imp::set_detected_peak_nits_for_test(None);
        assert_eq!(imp::state_to_json(&state(TransferFunction::Hlg))["detected_peak_nits"], Value::Null);
    }

    #[test]
    fn video_settings_scaling_zoom_pan_and_aspect() {
        let _g = serial();
        let rt = rt();
        let d = imp::default_video_settings();
        assert!(d.high_quality_scaling, "the Flutter view keeps bicubic scaling by default");
        assert_eq!((d.zoom, d.pan_x, d.pan_y, d.aspect_override), (1.0, 0.0, 0.0, None));
        let r = call(&rt, "rust_player_command", json!({
            "cmd": "video_settings", "high_quality_scaling": false, "zoom": 9.0, "pan_x": -0.25, "pan_y": 3.0,
            "aspect_override": 16.0 / 9.0,
        }));
        let v = &r["video_settings"];
        assert_eq!(v["high_quality_scaling"], false, "{r}");
        assert_eq!(v["zoom"], 4.0, "clamped: {r}");
        assert_eq!(v["pan_x"], -0.25, "{r}");
        assert_eq!(v["pan_y"], 1.0, "clamped: {r}");
        assert!((v["aspect_override"].as_f64().unwrap() - 16.0 / 9.0).abs() < 1e-5, "{r}");
        // A huge ratio is clamped; an update without the key keeps it.
        let r = call(&rt, "rust_player_command", json!({ "cmd": "video_settings", "aspect_override": 50.0 }));
        assert_eq!(r["video_settings"]["aspect_override"], 4.0, "{r}");
        let r = call(&rt, "rust_player_command", json!({ "cmd": "video_settings", "zoom": 0.1 }));
        assert_eq!(r["video_settings"]["zoom"], 0.5, "{r}");
        assert_eq!(r["video_settings"]["aspect_override"], 4.0, "{r}");
        // Explicit null and 0 reset it.
        let r = call(&rt, "rust_player_command", json!({ "cmd": "video_settings", "aspect_override": null }));
        assert_eq!(r["video_settings"]["aspect_override"], Value::Null, "{r}");
        assert_eq!(imp::video_settings().aspect_override, None);
        call(&rt, "rust_player_command", json!({ "cmd": "video_settings", "aspect_override": 2.39 }));
        let r = call(&rt, "rust_player_command", json!({ "cmd": "video_settings", "aspect_override": 0 }));
        assert_eq!(r["video_settings"]["aspect_override"], Value::Null, "{r}");
        for bad in [
            json!({ "cmd": "video_settings", "aspect_override": -1.0 }),
            json!({ "cmd": "video_settings", "aspect_override": "wide" }),
            json!({ "cmd": "video_settings", "high_quality_scaling": 1 }),
            json!({ "cmd": "video_settings", "zoom": "x" }),
        ] {
            assert!(rt.block_on(request("rust_player_command", bad)).is_err());
        }
        // Back to the defaults for the other tests.
        call(&rt, "rust_player_command", json!({
            "cmd": "video_settings", "high_quality_scaling": true, "zoom": 1.0, "pan_x": 0.0, "pan_y": 0.0,
            "aspect_override": null,
        }));
        assert_eq!(imp::video_settings(), d);
    }

    #[test]
    fn audio_devices_op_lists_outputs() {
        let rt = rt();
        let r = call(&rt, "rust_player_audio_devices", json!({}));
        let devices = r["devices"].as_array().expect("devices is a list");
        for d in devices {
            assert!(d["id"].is_string() && d["name"].is_string(), "{d}");
            assert!(d["is_default"].is_boolean() && d["max_channels"].is_u64(), "{d}");
        }
    }

    #[test]
    fn state_json_carries_subtitle_regions() {
        use veylo_player::engine::EngineState;
        use veylo_player::{StyledSubtitle, SubtitleAlign, SubtitleSpan};
        assert_eq!(imp::state_to_json(&EngineState::default())["subtitle_regions"], json!([]));
        let region = |text: &str, align| StyledSubtitle {
            text: text.into(),
            spans: vec![SubtitleSpan { text: text.into(), bold: false, italic: true, underline: false, color_rgba: None }],
            align,
        };
        let st = EngineState {
            subtitle_regions: vec![region("Sign", SubtitleAlign::Top), region("Dialogue", SubtitleAlign::Bottom)],
            ..EngineState::default()
        };
        let v = imp::state_to_json(&st);
        let regions = v["subtitle_regions"].as_array().expect("regions");
        assert_eq!(regions.len(), 2);
        assert_eq!(regions[0]["align"], "top");
        assert_eq!(regions[0]["spans"][0]["text"], "Sign");
        assert_eq!(regions[0]["spans"][0]["italic"], true);
        assert_eq!(regions[1]["align"], "bottom");
        assert_eq!(regions[1]["spans"][0]["text"], "Dialogue");
    }

    #[test]
    fn subtitle_bitmap_op_and_encoding() {
        let _g = serial();
        let rt = rt();
        call(&rt, "rust_player_close", json!({}));
        assert_eq!(call(&rt, "rust_player_subtitle_bitmap", json!({})), json!({ "bitmap": null }));
        let bitmap = veylo_player::SubtitleBitmap {
            id: 7, width: 1, height: 2, x: 100, y: 900, video_width: 1920, video_height: 1080,
            rgba: vec![255, 255, 255, 255, 0, 0, 0, 128],
        };
        let j = imp::bitmap_to_json(&bitmap);
        assert_eq!(j, json!({
            "id": 7, "width": 1, "height": 2, "x": 100, "y": 900, "video_width": 1920, "video_height": 1080,
            "rgba_base64": "/////wAAAIA=",
        }));
    }

    #[test]
    fn prewarm_fails_cleanly_without_echoing_secrets() {
        let _g = serial();
        let rt = rt();
        let out = call(&rt, "rust_player_prewarm", json!({}));
        assert_eq!(out["ok"], false, "{out}");
        let out = call(&rt, "rust_player_prewarm", json!({
            "url": "http://127.0.0.1:9/next.mkv?token=TOPSECRET", "headers": [["Authorization", "Bearer HEADERSECRET"]],
            "bytes": 1u64 << 40,
        }));
        assert_eq!(out["ok"], false, "{out}");
        assert!(out["error"].is_string(), "{out}");
        let text = out.to_string();
        assert!(!text.contains("TOPSECRET") && !text.contains("HEADERSECRET"), "secret leaked: {text}");
    }

    /// Audio-only sessions need no hardware decoder, so these run everywhere ffmpeg can make the clip.
    #[test]
    fn audio_delay_and_dsp_commands() {
        let _g = serial();
        let rt = rt();
        let out_path = temp_dir().join("native-audio-only.mka");
        let made = Command::new("ffmpeg")
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(["-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000:duration=3"])
            .args(["-c:a", "aac", "-ac", "2"])
            .arg(&out_path)
            .status()
            .is_ok_and(|s| s.success());
        if !made {
            eprintln!("skipping audio commands: ffmpeg could not make the clip");
            return;
        }
        let out = call(&rt, "rust_player_open", json!({ "url": out_path.to_string_lossy(), "audio_output": false,
            "disk_cache_bytes": 0, "parallel_connections": 2 }));
        assert_eq!(out["opened"], true, "{out}");
        let st = &out["state"];
        assert_eq!(st["audio_delay_secs"], 0.0, "{out}");
        assert_eq!(st["audio_dsp"], json!({ "dialogue_boost_db": 0.0, "night_mode": false, "spatial_audio": false }));
        assert_eq!(st["subtitle_bitmap_id"], 0);
        assert!(st["subtitle_styled"].is_null() && st["http_stats"].is_null(), "{out}");
        assert!(st["fps"].is_number() && st["audio_sync_offset_ms"].is_number(), "{out}");

        call(&rt, "rust_player_command", json!({ "cmd": "audio_delay", "secs": 0.3 }));
        wait_for(&rt, "audio delay", |s| (s["state"]["audio_delay_secs"].as_f64().unwrap() - 0.3).abs() < 1e-9);
        assert!(rt.block_on(request("rust_player_command", json!({ "cmd": "audio_delay", "secs": "x" }))).is_err());

        call(&rt, "rust_player_command", json!({ "cmd": "audio_dsp", "night_mode": true }));
        wait_for(&rt, "night mode", |s| s["state"]["audio_dsp"]["night_mode"] == true);
        call(&rt, "rust_player_command", json!({ "cmd": "audio_dsp", "dialogue_boost_db": 30.0 }));
        let st = wait_for(&rt, "boost", |s| s["state"]["audio_dsp"]["dialogue_boost_db"] == 12.0);
        assert_eq!(st["state"]["audio_dsp"]["night_mode"], true, "partial update kept night mode: {st}");
        assert_eq!(st["state"]["audio_dsp"]["spatial_audio"], false);
        assert!(rt.block_on(request("rust_player_command", json!({ "cmd": "audio_dsp", "spatial_audio": 1 }))).is_err());
        assert_eq!(call(&rt, "rust_player_subtitle_bitmap", json!({})), json!({ "bitmap": null }));

        call(&rt, "rust_player_close", json!({}));
        let _ = std::fs::remove_file(out_path);
    }

    fn veylo_rust_player_render_hooks_ref() -> &'static VeyloRustRenderHooks {
        unsafe { &*veylo_rust_player_render_hooks() }
    }

    #[test]
    fn h264_session() {
        full_session("native-h264.mkv", &["-c:v", "libx264", "-g", "10", "-bf", "2", "-pix_fmt", "yuv420p"], "VAProfileH264", "h264");
    }

    #[test]
    fn hevc_session() {
        full_session("native-hevc.mp4", &["-c:v", "libx265", "-x265-params", "log-level=error", "-pix_fmt", "yuv420p", "-tag:v", "hvc1"], "VAProfileHEVC", "hevc");
    }
}
