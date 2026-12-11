//! Android: the native Rust player's video output, behind `VeyloVideo.kt`'s `nativeRust*` calls.
//!
//! `nativeRustAttach` takes the SurfaceView's `Surface` as an `ANativeWindow` and hands it to a
//! dedicated `veylo-gl` thread, which makes an EGL window surface and an OpenGL ES 3 context on
//! it and draws the player's pictures through `rust_player.rs`'s render hooks. Every library past
//! API 21's NDK baseline (`libandroid.so`, `libEGL.so`) is opened at run time, so the bridge's
//! `NEEDED` list stays `liblog`, `libdl`, `libm` and `libc`. A device without OpenGL ES 3 answers
//! `false`, and Dart plays the stream with libmpv instead.
//!
//! The surface starts SDR (10-bit when the app allows HDR output and the GPU offers it);
//! `nativeRustSetColor` switches it to BT.2020 PQ or HLG where EGL supports that colour space.
//! `nativeRustStatus` only reads atomics. `nativeRustDetach` is idempotent and waits (bounded)
//! for the `veylo-gl` thread to let go of the window, so `surfaceDestroyed` can return safely.
//! `nativeRustSetRefreshRate` passes the display's refresh rate (at attach and on display
//! changes) to the presentation stamps and the cadence diagnostics.
//! Only numbers and fixed text reach the log.
//!
//! Direct-to-display output (`veylo_player::hwdec::direct_output`): a MediaCodec decoder may
//! take the window over ([`GlWindow`], the player's `DisplaySurface`). A window has one producer,
//! so the `veylo-gl` thread first destroys its EGL window surface (disconnecting from the window's
//! BufferQueue) and draws nothing while the codec renders into it; once the decoder hands the
//! window back (its codec is gone) the thread makes a new EGL surface in the colour space last
//! asked for. `nativeRustSetDirectListener` gives Rust a `Runnable` it runs on every such change
//! (VeyloVideo.kt then sizes the SurfaceView to the picture's aspect, since MediaCodec's buffers
//! are scaled to the whole Surface); `nativeRustStatus` also says whether a decoder has the window
//! and the picture's size. `nativeRustSetDisplayHdr` tells the policy which HDR formats the display
//! shows. Subtitles and the OSD are Flutter's, above the SurfaceView, in either mode.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use veylo_player::hwdec::direct_output::{self, DisplaySurface, TakenWindow};
use veylo_player::hwdec::mediacodec::{register_device_codecs, AndroidCodecDescriptor};

use crate::rust_player::{
    android_drawn_due_ns, android_init_gl, android_render_gl, android_report_present, android_report_surface, android_set_display_refresh,
    android_set_wakeup, android_shutdown_gl, PresentPacer, VeyloPresentSample, VeyloSurfaceInfo,
    SURFACE_PATH_ANDROID_SURFACE,
};

// ------------------------------------------------------------------ JNI

/// `JNIEnv*`: a pointer to the pointer to the JNI function table.
type JniEnv = *mut *const *const c_void;
type Object = *mut c_void;

// JNINativeInterface indices (jni.h; checked against jni-sys's table, and android_video.rs puts
// ExceptionClear at 17 and NewStringUTF at 167 the same way).
const EXCEPTION_CLEAR: usize = 17;
const NEW_GLOBAL_REF: usize = 21;
const DELETE_GLOBAL_REF: usize = 22;
const DELETE_LOCAL_REF: usize = 23;
const GET_OBJECT_CLASS: usize = 31;
const GET_METHOD_ID: usize = 33;
const CALL_VOID_METHOD_A: usize = 63;
const NEW_STRING_UTF: usize = 167;
const GET_STRING_UTF_CHARS: usize = 169;
const RELEASE_STRING_UTF_CHARS: usize = 170;
const NEW_LONG_ARRAY: usize = 180;
const SET_LONG_ARRAY_REGION: usize = 212;
const EXCEPTION_CHECK: usize = 228;

type ExceptionClearFn = unsafe extern "system" fn(JniEnv);
type ExceptionCheckFn = unsafe extern "system" fn(JniEnv) -> u8;
type NewStringUtfFn = unsafe extern "system" fn(JniEnv, *const c_char) -> Object;
type GetStringUtfCharsFn = unsafe extern "system" fn(JniEnv, Object, *mut u8) -> *const c_char;
type ReleaseStringUtfCharsFn = unsafe extern "system" fn(JniEnv, Object, *const c_char);
type NewLongArrayFn = unsafe extern "system" fn(JniEnv, i32) -> Object;
type SetLongArrayRegionFn = unsafe extern "system" fn(JniEnv, Object, i32, i32, *const i64);
type NewGlobalRefFn = unsafe extern "system" fn(JniEnv, Object) -> Object;
type DeleteRefFn = unsafe extern "system" fn(JniEnv, Object);
type GetObjectClassFn = unsafe extern "system" fn(JniEnv, Object) -> Object;
type GetMethodIdFn = unsafe extern "system" fn(JniEnv, Object, *const c_char, *const c_char) -> *mut c_void;
type CallVoidMethodAFn = unsafe extern "system" fn(JniEnv, Object, *mut c_void, *const c_void);

/// The JNI function at `index`.
///
/// SAFETY: `env` is the JNIEnv of the calling thread, and `F` is that entry's signature.
unsafe fn jni<F: Copy>(env: JniEnv, index: usize) -> F {
    const { assert!(std::mem::size_of::<F>() == std::mem::size_of::<*const c_void>()) };
    unsafe {
        let entry = *(*env).add(index);
        std::mem::transmute_copy::<*const c_void, F>(&entry)
    }
}

/// Clears a pending Java exception (an OutOfMemoryError from an allocation): the caller answers
/// with a fallback value instead.
fn clear_exception(env: JniEnv) {
    unsafe {
        if jni::<ExceptionCheckFn>(env, EXCEPTION_CHECK)(env) != 0 {
            jni::<ExceptionClearFn>(env, EXCEPTION_CLEAR)(env);
        }
    }
}

/// A Java string's contents (modified UTF-8, read lossily), or `None` for null.
fn read_jstring(env: JniEnv, s: Object) -> Option<String> {
    if env.is_null() || s.is_null() {
        return None;
    }
    unsafe {
        let chars = jni::<GetStringUtfCharsFn>(env, GET_STRING_UTF_CHARS)(env, s, null_mut());
        if chars.is_null() {
            clear_exception(env);
            return None;
        }
        let text = CStr::from_ptr(chars).to_string_lossy().into_owned();
        jni::<ReleaseStringUtfCharsFn>(env, RELEASE_STRING_UTF_CHARS)(env, s, chars);
        Some(text)
    }
}

/// A new Java string of `text` (ASCII here: valid modified UTF-8), or null.
fn new_jstring(env: JniEnv, text: &str) -> Object {
    let Ok(text) = CString::new(text) else { return null_mut() };
    let s = unsafe { jni::<NewStringUtfFn>(env, NEW_STRING_UTF)(env, text.as_ptr()) };
    if s.is_null() {
        clear_exception(env);
    }
    s
}

fn log(message: &str) {
    crate::android::log(&format!("rust video: {message}"));
}

/// Every value guarded here stays consistent across a panic: a poisoned lock is taken over.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

// ------------------------------------------------------------------ libandroid / ANativeWindow

type FromSurfaceFn = unsafe extern "C" fn(JniEnv, Object) -> *mut c_void;
type ReleaseFn = unsafe extern "C" fn(*mut c_void);

/// `ANativeWindow_fromSurface` / `_acquire` / `_release` from `libandroid.so` (kept open).
struct AndroidLib {
    from_surface: FromSurfaceFn,
    acquire: ReleaseFn,
    release: ReleaseFn,
}

/// `dlopen`s `name` (already loaded in an app process) and keeps it open for good.
fn open_library(name: &CStr) -> *mut c_void {
    unsafe {
        let existing = libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD);
        if existing.is_null() {
            libc::dlopen(name.as_ptr(), libc::RTLD_NOW)
        } else {
            existing
        }
    }
}

/// `dlsym` as a function pointer of type `F`, or `None`.
///
/// SAFETY: `F` is the symbol's C signature.
unsafe fn symbol<F: Copy>(library: *mut c_void, name: &CStr) -> Option<F> {
    const { assert!(std::mem::size_of::<F>() == std::mem::size_of::<*mut c_void>()) };
    let p = unsafe { libc::dlsym(library, name.as_ptr()) };
    (!p.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, F>(&p) })
}

static LIBANDROID: LazyLock<Option<AndroidLib>> = LazyLock::new(|| {
    let library = open_library(c"libandroid.so");
    if library.is_null() {
        return None;
    }
    unsafe {
        Some(AndroidLib {
            from_surface: symbol(library, c"ANativeWindow_fromSurface")?,
            acquire: symbol(library, c"ANativeWindow_acquire")?,
            release: symbol(library, c"ANativeWindow_release")?,
        })
    }
});

/// An `ANativeWindow` reference, released on drop.
struct NativeWindow {
    ptr: *mut c_void,
    release: ReleaseFn,
}

// SAFETY: ANativeWindow is reference counted and thread-safe; this owns one reference.
unsafe impl Send for NativeWindow {}

impl Drop for NativeWindow {
    fn drop(&mut self) {
        // SAFETY: `ptr` came from ANativeWindow_fromSurface, which acquired this reference.
        unsafe { (self.release)(self.ptr) };
    }
}

// ------------------------------------------------------------------ EGL

type EglDisplay = *mut c_void;
type EglConfig = *mut c_void;
type EglContext = *mut c_void;
type EglSurface = *mut c_void;
type EglBoolean = u32;
/// `EGLnsecsANDROID`: nanoseconds of `CLOCK_MONOTONIC` (`khronos_stime_nanoseconds_t`).
type EglNsecsAndroid = i64;
/// `eglPresentationTimeANDROID` (`EGL_ANDROID_presentation_time`).
type PresentationTimeFn = unsafe extern "C" fn(EglDisplay, EglSurface, EglNsecsAndroid) -> EglBoolean;

const EGL_NONE: i32 = 0x3038;
const EGL_ALPHA_SIZE: i32 = 0x3021;
const EGL_BLUE_SIZE: i32 = 0x3022;
const EGL_GREEN_SIZE: i32 = 0x3023;
const EGL_RED_SIZE: i32 = 0x3024;
const EGL_SURFACE_TYPE: i32 = 0x3033;
const EGL_WINDOW_BIT: i32 = 0x0004;
const EGL_RENDERABLE_TYPE: i32 = 0x3040;
const EGL_OPENGL_ES3_BIT_KHR: i32 = 0x0040;
const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_CONTEXT_CLIENT_VERSION: i32 = 0x3098;
const EGL_GL_COLORSPACE_KHR: i32 = 0x309D;
const EGL_GL_COLORSPACE_BT2020_PQ_EXT: i32 = 0x3340;
const EGL_GL_COLORSPACE_BT2020_HLG_EXT: i32 = 0x3540;

struct Egl {
    get_display: unsafe extern "C" fn(*mut c_void) -> EglDisplay,
    initialize: unsafe extern "C" fn(EglDisplay, *mut i32, *mut i32) -> EglBoolean,
    choose_config: unsafe extern "C" fn(EglDisplay, *const i32, *mut EglConfig, i32, *mut i32) -> EglBoolean,
    get_config_attrib: unsafe extern "C" fn(EglDisplay, EglConfig, i32, *mut i32) -> EglBoolean,
    create_context: unsafe extern "C" fn(EglDisplay, EglConfig, EglContext, *const i32) -> EglContext,
    destroy_context: unsafe extern "C" fn(EglDisplay, EglContext) -> EglBoolean,
    create_window_surface: unsafe extern "C" fn(EglDisplay, EglConfig, *mut c_void, *const i32) -> EglSurface,
    destroy_surface: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
    make_current: unsafe extern "C" fn(EglDisplay, EglSurface, EglSurface, EglContext) -> EglBoolean,
    swap_buffers: unsafe extern "C" fn(EglDisplay, EglSurface) -> EglBoolean,
    swap_interval: unsafe extern "C" fn(EglDisplay, i32) -> EglBoolean,
    query_string: unsafe extern "C" fn(EglDisplay, i32) -> *const c_char,
    get_error: unsafe extern "C" fn() -> i32,
    release_thread: unsafe extern "C" fn() -> EglBoolean,
    /// For extension entry points (`eglPresentationTimeANDROID`); optional, like them.
    get_proc_address: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
}

static EGL: LazyLock<Option<Egl>> = LazyLock::new(|| {
    let library = open_library(c"libEGL.so");
    if library.is_null() {
        return None;
    }
    unsafe {
        Some(Egl {
            get_display: symbol(library, c"eglGetDisplay")?,
            initialize: symbol(library, c"eglInitialize")?,
            choose_config: symbol(library, c"eglChooseConfig")?,
            get_config_attrib: symbol(library, c"eglGetConfigAttrib")?,
            create_context: symbol(library, c"eglCreateContext")?,
            destroy_context: symbol(library, c"eglDestroyContext")?,
            create_window_surface: symbol(library, c"eglCreateWindowSurface")?,
            destroy_surface: symbol(library, c"eglDestroySurface")?,
            make_current: symbol(library, c"eglMakeCurrent")?,
            swap_buffers: symbol(library, c"eglSwapBuffers")?,
            swap_interval: symbol(library, c"eglSwapInterval")?,
            query_string: symbol(library, c"eglQueryString")?,
            get_error: symbol(library, c"eglGetError")?,
            release_thread: symbol(library, c"eglReleaseThread")?,
            get_proc_address: symbol(library, c"eglGetProcAddress"),
        })
    }
});

/// The surface's colour space: 0 SDR (the default), 1 BT.2020 PQ, 2 BT.2020 HLG (the
/// `transfer` codes of `VeyloSurfaceInfo`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Colorspace {
    Sdr,
    Pq,
    Hlg,
}

impl Colorspace {
    fn code(self) -> i32 {
        match self { Self::Sdr => 0, Self::Pq => 1, Self::Hlg => 2 }
    }
}

/// The `veylo-gl` thread's EGL objects. Never `eglTerminate`s: Flutter shares the display.
struct GlOutput {
    egl: &'static Egl,
    display: EglDisplay,
    config: EglConfig,
    context: EglContext,
    surface: EglSurface,
    window: *mut c_void,
    ten_bit: bool,
    can_pq: bool,
    can_hlg: bool,
    colorspace: Colorspace,
    /// `eglPresentationTimeANDROID` where the display offers `EGL_ANDROID_presentation_time`.
    presentation_time: Option<PresentationTimeFn>,
    /// The stamps handed to EGL: on the display's refresh grid, only ever moving forward.
    pacer: PresentPacer,
    /// A MediaCodec decoder has the window (no EGL surface meanwhile).
    direct: bool,
}

impl GlOutput {
    /// A GLES 3 context current on a window surface of `window` (10-bit when `hdr_output` and
    /// offered, else RGBA8888).
    fn create(window: &NativeWindow, hdr_output: bool) -> Result<Self, String> {
        let egl = EGL.as_ref().ok_or("libEGL.so is not available")?;
        unsafe {
            let display = (egl.get_display)(null_mut());
            if display.is_null() || (egl.initialize)(display, null_mut(), null_mut()) == 0 {
                return Err(format!("no EGL display (0x{:x})", (egl.get_error)()));
            }
            let extensions = {
                let p = (egl.query_string)(display, EGL_EXTENSIONS);
                if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
            };
            let has = |name: &str| extensions.split_ascii_whitespace().any(|e| e == name);
            let colorspaces = has("EGL_KHR_gl_colorspace");
            let ten = hdr_output.then(|| choose_config(egl, display, [10, 10, 10, 2])).flatten();
            let (config, ten_bit) = match ten {
                Some(c) => (c, true),
                None => {
                    let c = choose_config(egl, display, [8, 8, 8, 8])
                        .or_else(|| choose_config(egl, display, [8, 8, 8, 0]))
                        .ok_or("no OpenGL ES 3 window config")?;
                    (c, false)
                }
            };
            let attribs = [EGL_CONTEXT_CLIENT_VERSION, 3, EGL_NONE];
            let context = (egl.create_context)(display, config, null_mut(), attribs.as_ptr());
            if context.is_null() {
                return Err(format!("no OpenGL ES 3 context (0x{:x})", (egl.get_error)()));
            }
            let mut out = Self {
                egl,
                display,
                config,
                context,
                surface: null_mut(),
                window: window.ptr,
                ten_bit,
                can_pq: ten_bit && colorspaces && has("EGL_EXT_gl_colorspace_bt2020_pq"),
                can_hlg: ten_bit && colorspaces && has("EGL_EXT_gl_colorspace_bt2020_hlg"),
                colorspace: Colorspace::Sdr,
                presentation_time: if has("EGL_ANDROID_presentation_time") {
                    presentation_time_fn(egl)
                } else {
                    None
                },
                pacer: PresentPacer::default(),
                direct: false,
            };
            out.surface = out.create_surface(Colorspace::Sdr);
            if out.surface.is_null() {
                let error = (egl.get_error)();
                out.destroy();
                return Err(format!("no EGL window surface (0x{error:x})"));
            }
            if (egl.make_current)(display, out.surface, out.surface, context) == 0 {
                let error = (egl.get_error)();
                out.destroy();
                return Err(format!("eglMakeCurrent failed (0x{error:x})"));
            }
            // Swaps never wait for the consumer: the engine paces pictures and render_loop sleeps
            // on CV (no busy loop). With interval 1 a SurfaceView whose BLAST queue holds buffers
            // (an API 34 resize sync) parks this thread in dequeueBuffer after one picture.
            (egl.swap_interval)(display, 0);
            PRESENT_STAMPING.store(out.presentation_time.is_some(), Ordering::Relaxed);
            Ok(out)
        }
    }

    /// A window surface in `colorspace` (null on failure).
    fn create_surface(&self, colorspace: Colorspace) -> EglSurface {
        let attribs: [i32; 3] = match colorspace {
            Colorspace::Sdr => [EGL_NONE, 0, 0],
            Colorspace::Pq => [EGL_GL_COLORSPACE_KHR, EGL_GL_COLORSPACE_BT2020_PQ_EXT, EGL_NONE],
            Colorspace::Hlg => [EGL_GL_COLORSPACE_KHR, EGL_GL_COLORSPACE_BT2020_HLG_EXT, EGL_NONE],
        };
        // SAFETY: a live display, its config and the window this output belongs to.
        unsafe { (self.egl.create_window_surface)(self.display, self.config, self.window, attribs.as_ptr()) }
    }

    /// Switches the surface to the colour space `hdr` / `transfer` (1 PQ, 2 HLG) asks for,
    /// where this surface can show it; otherwise (or if that fails) SDR.
    fn apply_color(&mut self, hdr: bool, transfer: i32) {
        let want = match (hdr, transfer) {
            (true, 1) if self.can_pq => Colorspace::Pq,
            (true, 2) if self.can_hlg => Colorspace::Hlg,
            _ => Colorspace::Sdr,
        };
        if want == self.colorspace && !self.surface.is_null() {
            return;
        }
        let egl = self.egl;
        unsafe {
            // The window takes one EGL surface at a time: let go of the old one first. The
            // context (and the renderer's GL objects in it) stays.
            (egl.make_current)(self.display, null_mut(), null_mut(), null_mut());
            if !self.surface.is_null() {
                (egl.destroy_surface)(self.display, self.surface);
            }
            let mut colorspace = want;
            let mut surface = self.create_surface(want);
            if surface.is_null() && want != Colorspace::Sdr {
                log(&format!("HDR surface refused (0x{:x}), staying SDR", (egl.get_error)()));
                colorspace = Colorspace::Sdr;
                surface = self.create_surface(Colorspace::Sdr);
            }
            self.surface = surface;
            self.colorspace = colorspace;
            if surface.is_null() {
                log(&format!("no EGL window surface (0x{:x})", (egl.get_error)()));
            } else if (egl.make_current)(self.display, surface, surface, self.context) == 0 {
                log(&format!("eglMakeCurrent failed (0x{:x})", (egl.get_error)()));
            } else {
                (egl.swap_interval)(self.display, 0);
            }
        }
        self.publish();
    }

    /// Lets go of the window for a MediaCodec decoder: no current surface, and the EGL window
    /// surface destroyed, which disconnects it from the window's BufferQueue. The context (and
    /// the renderer's GL objects in it) stays.
    fn release_surface(&mut self) {
        let egl = self.egl;
        // SAFETY: this thread's display; the surface (if any) belongs to it and is not current
        // once released.
        unsafe {
            (egl.make_current)(self.display, null_mut(), null_mut(), null_mut());
            if !self.surface.is_null() {
                (egl.destroy_surface)(self.display, self.surface);
                self.surface = null_mut();
            }
        }
    }

    /// The context current without a surface (`EGL_KHR_surfaceless_context`), so the renderer
    /// can free its GL objects while a decoder has the window; a no-op where that is refused.
    fn make_current_surfaceless(&self) {
        // SAFETY: this thread's display and context.
        unsafe { (self.egl.make_current)(self.display, null_mut(), null_mut(), self.context) };
    }

    /// The surface's state for `nativeRustStatus` / `nativeRustSetColor` and the diagnostics.
    fn publish(&self) {
        let hdr = self.colorspace != Colorspace::Sdr;
        HDR_ACTIVE.store(hdr, Ordering::Release);
        TRANSFER_CODE.store(self.colorspace.code(), Ordering::Release);
        let info = VeyloSurfaceInfo {
            size: std::mem::size_of::<VeyloSurfaceInfo>() as u32,
            depth: if self.ten_bit { 10 } else { 8 },
            transfer: self.colorspace.code(),
            peak_nits: 0, // VeyloVideo.kt reports the display's own peak.
            path: SURFACE_PATH_ANDROID_SURFACE,
            color_management: u8::from(self.can_pq || self.can_hlg),
            presentation_feedback: 0,
            hdr_active: u8::from(hdr),
            p3_active: 0,
            wide_gamut: u8::from(hdr),
            can_pq: u8::from(self.can_pq),
            can_hlg: u8::from(self.can_hlg),
            can_p3: 0,
            rejected_descriptions: 0,
        };
        android_report_surface(&info);
    }

    /// Tells SurfaceFlinger which refresh the coming swap's picture, due at `due_ns` on
    /// `CLOCK_MONOTONIC` (the clock `host_clock_ns` reads), belongs to: the [`PresentPacer`]
    /// stamp on the display's refresh grid ([`REFRESH_HZ_BITS`]), so its frame-rate detection
    /// and frame timeline see the content's cadence in whole refreshes rather than the render
    /// thread's wake-up jitter, and a superseded buffer is dropped. A picture handed over ahead
    /// of its time (the engine's present lead) is stamped ahead, at most
    /// `PresentPacer::MAX_AHEAD_NS`, so SurfaceFlinger holds it for its refresh. A no-op without
    /// the extension, for an unknown
    /// time (`due_ns <= 0`) and when no stamp past the last one is left.
    fn stamp_presentation(&mut self, due_ns: i64) {
        let Some(set_time) = self.presentation_time else { return };
        if self.surface.is_null() {
            return;
        }
        self.pacer.set_refresh_hz(f32::from_bits(REFRESH_HZ_BITS.load(Ordering::Relaxed)));
        let now = veylo_player::time::host_clock_ns();
        let Some(stamp) = self.pacer.stamp(due_ns, now) else { return };
        // SAFETY: the current display and surface of this thread, before their swap.
        if unsafe { set_time(self.display, self.surface, stamp) } != 0 {
            self.pacer.stamped(stamp);
        }
    }

    fn swap(&self) -> bool {
        // SAFETY: the current display and surface of this thread.
        !self.surface.is_null() && unsafe { (self.egl.swap_buffers)(self.display, self.surface) } != 0
    }

    /// The thread's last EGL error (after a failed swap).
    fn egl_error(&self) -> i32 {
        // SAFETY: eglGetError only reads this thread's EGL state.
        unsafe { (self.egl.get_error)() }
    }

    /// Releases the surface and the context (the renderer must be gone already).
    fn destroy(&mut self) {
        PRESENT_STAMPING.store(false, Ordering::Relaxed);
        let egl = self.egl;
        unsafe {
            (egl.make_current)(self.display, null_mut(), null_mut(), null_mut());
            if !self.surface.is_null() {
                (egl.destroy_surface)(self.display, self.surface);
                self.surface = null_mut();
            }
            if !self.context.is_null() {
                (egl.destroy_context)(self.display, self.context);
                self.context = null_mut();
            }
            (egl.release_thread)();
        }
    }
}

/// `eglPresentationTimeANDROID` through `eglGetProcAddress` (an extension entry point).
fn presentation_time_fn(egl: &Egl) -> Option<PresentationTimeFn> {
    let get_proc_address = egl.get_proc_address?;
    // SAFETY: a NUL-terminated name; eglGetProcAddress has no other preconditions.
    let p = unsafe { get_proc_address(c"eglPresentationTimeANDROID".as_ptr()) };
    // SAFETY: non-null, the entry point of that name, whose C signature PresentationTimeFn is.
    (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, PresentationTimeFn>(p) })
}

/// A window config with exactly `[red, green, blue, alpha]` bits that renders OpenGL ES 3.
fn choose_config(egl: &Egl, display: EglDisplay, bits: [i32; 4]) -> Option<EglConfig> {
    let attribs = [
        EGL_RENDERABLE_TYPE, EGL_OPENGL_ES3_BIT_KHR,
        EGL_SURFACE_TYPE, EGL_WINDOW_BIT,
        EGL_RED_SIZE, bits[0],
        EGL_GREEN_SIZE, bits[1],
        EGL_BLUE_SIZE, bits[2],
        EGL_ALPHA_SIZE, bits[3],
        EGL_NONE,
    ];
    let mut configs = [null_mut(); 64];
    let mut count = 0;
    // SAFETY: an initialised display; `configs` holds 64 entries.
    let ok = unsafe { (egl.choose_config)(display, attribs.as_ptr(), configs.as_mut_ptr(), 64, &mut count) };
    if ok == 0 {
        return None;
    }
    // EGL sorts deeper configs first: take the first with exactly the asked depth.
    configs.iter().take(count.clamp(0, 64) as usize).copied().find(|&config| {
        [EGL_RED_SIZE, EGL_GREEN_SIZE, EGL_BLUE_SIZE, EGL_ALPHA_SIZE].iter().zip(bits).all(|(&attr, want)| {
            let mut value = -1;
            // SAFETY: a config of this display.
            unsafe { (egl.get_config_attrib)(display, config, attr, &mut value) != 0 && value == want }
        })
    })
}

// ------------------------------------------------------------------ the veylo-gl thread

/// What the `veylo-gl` thread is asked to do, guarded by [`CTL`] and signalled on [`CV`].
struct Ctl {
    stop: bool,
    /// The thread has let go of the window (or none runs).
    exited: bool,
    /// Something to draw: a picture, a resize, a fit or settings change.
    dirty: bool,
    width: i32,
    height: i32,
    fit: i32,
    hdr: bool,
    transfer: i32,
    color_seq: u64,
    color_done: u64,
    /// A decoder asked for the window (see [`GlWindow`]).
    direct_want: bool,
    /// The thread let go of it (its acknowledgement of `direct_want`).
    direct_on: bool,
    /// The hand-over `direct_want` belongs to (0: none).
    direct_token: u64,
    /// The window the thread draws into (`ANativeWindow*`; 0 when none), for [`GlWindow::take`].
    window: usize,
}

static CTL: Mutex<Ctl> = Mutex::new(Ctl {
    stop: false,
    exited: true,
    dirty: false,
    width: 0,
    height: 0,
    fit: 0,
    hdr: false,
    transfer: 0,
    color_seq: 0,
    color_done: 0,
    direct_want: false,
    direct_on: false,
    direct_token: 0,
    window: 0,
});
static CV: Condvar = Condvar::new();
static THREAD: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
/// Serialises attach and detach.
static ATTACH: Mutex<()> = Mutex::new(());

/// `nativeRustStatus`: read without ever waiting on the `veylo-gl` thread.
static HDR_ACTIVE: AtomicBool = AtomicBool::new(false);
/// `CLOCK_MONOTONIC` time of the player's last "a new picture is due" wakeup (0: none since
/// the last present): the presentation time of the picture drawn next.
static DUE_NS: AtomicI64 = AtomicI64::new(0);
/// The display's refresh rate in Hz (`f32::to_bits`, 0 = unknown), from `nativeRustSetRefreshRate`.
static REFRESH_HZ_BITS: AtomicU32 = AtomicU32::new(0);
/// Whether the GL thread's window surface takes `eglPresentationTimeANDROID` stamps: the
/// engine's present lead (rust_player.rs `PumpPacing`) is 0 without them.
pub(crate) static PRESENT_STAMPING: AtomicBool = AtomicBool::new(false);
static TRANSFER_CODE: AtomicI32 = AtomicI32::new(0);
static FRAMES_PRESENTED: AtomicU64 = AtomicU64::new(0);

/// How long an attach waits for the `veylo-gl` thread's EGL / GLES 3 setup.
const INIT_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a detach waits for the `veylo-gl` thread to let go of the window.
const DETACH_TIMEOUT: Duration = Duration::from_millis(1000);
/// How long `nativeRustSetColor` waits for the surface switch.
const COLOR_TIMEOUT: Duration = Duration::from_millis(1000);

/// The player's wakeup: a new picture is due.
extern "C" fn gl_wake(_: *mut c_void) {
    let _ = catch_unwind(|| {
        DUE_NS.store(veylo_player::time::host_clock_ns(), Ordering::Release);
        lock(&CTL).dirty = true;
        CV.notify_all();
    });
}

/// Marks the thread as gone on every way out (a panic included).
struct ExitGuard;

impl Drop for ExitGuard {
    fn drop(&mut self) {
        HDR_ACTIVE.store(false, Ordering::Release);
        TRANSFER_CODE.store(0, Ordering::Release);
        lock(&CTL).exited = true;
        CV.notify_all();
    }
}

fn gl_thread(window: NativeWindow, hdr_output: bool, ready: SyncSender<bool>) {
    let _exit = ExitGuard;
    raise_display_priority();
    let mut gl = match GlOutput::create(&window, hdr_output) {
        Ok(gl) => gl,
        Err(why) => {
            log(&why);
            drop(window);
            let _ = ready.send(false);
            return;
        }
    };
    if android_init_gl(gl.display) != 0 {
        log("the renderer could not start on OpenGL ES 3");
        gl.destroy();
        drop(window);
        let _ = ready.send(false);
        return;
    }
    gl.publish();
    lock(&CTL).window = window.ptr as usize;
    log(&format!("EGL window surface {}-bit", if gl.ten_bit { 10 } else { 8 }));
    static GL_WAKE_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(1);
    let wake_token = GL_WAKE_SEQ.fetch_add(1, Ordering::Relaxed).max(1);
    android_set_wakeup(Some(gl_wake), wake_token);
    let _ = ready.send(true);

    let _ = catch_unwind(AssertUnwindSafe(|| render_loop(&mut gl)));

    android_set_wakeup(None, wake_token);
    // No decoder takes the window from here on (one that has it keeps its own reference).
    {
        let mut c = lock(&CTL);
        c.window = 0;
        c.direct_token = 0;
        c.direct_want = false;
        c.direct_on = false;
    }
    if gl.direct {
        gl.make_current_surfaceless();
    }
    // The renderer goes while its context is still current, then the surface and the window.
    android_shutdown_gl();
    gl.destroy();
    drop(window);
}

/// Failed swaps are logged for the first one and then every this many.
const SWAP_ERROR_LOG_EVERY: u64 = 300;

/// Android's `THREAD_PRIORITY_URGENT_DISPLAY`: the nice value of the system's own frame
/// presentation threads (the engine's `veylo-engine` worker runs at it too).
const THREAD_PRIORITY_URGENT_DISPLAY: libc::c_int = -8;

/// Runs this (the `veylo-gl`) thread at urgent display priority, so presentation keeps its
/// cadence while decoding and the Flutter UI load the CPU. On Linux / Android `setpriority` with
/// `PRIO_PROCESS` and 0 acts on the calling thread only. A refusal leaves the default.
fn raise_display_priority() {
    // SAFETY: plain syscall wrapper, no pointers.
    let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, 0, THREAD_PRIORITY_URGENT_DISPLAY) };
    if rc != 0 {
        log(&format!("render thread priority unchanged ({})", std::io::Error::last_os_error()));
    }
}

fn render_loop(gl: &mut GlOutput) {
    let mut commit_seq = 0u64;
    let mut swap_errors = 0u64;
    let mut slow_presents = 0u64;
    loop {
        let mut c = lock(&CTL);
        while !c.stop && !c.dirty && c.color_seq == c.color_done && c.direct_want == gl.direct {
            c = CV.wait(c).unwrap_or_else(|p| p.into_inner());
        }
        if c.stop {
            return;
        }
        if c.direct_want != gl.direct {
            // A decoder takes the window, or gave it back.
            let (want, hdr, transfer) = (c.direct_want, c.hdr, c.transfer);
            drop(c);
            if want {
                gl.release_surface();
                log("window handed to MediaCodec (direct output)");
            } else {
                // A new EGL surface in the colour space last asked for (publishes it).
                gl.apply_color(hdr, transfer);
                log("window back from MediaCodec");
            }
            gl.direct = want;
            let mut c = lock(&CTL);
            c.direct_on = want;
            // Draw again (or black) at once after a hand-back.
            c.dirty |= !want;
            drop(c);
            CV.notify_all();
            continue;
        }
        let (width, height, fit) = (c.width, c.height, c.fit);
        let color = (c.color_seq != c.color_done).then_some((c.color_seq, c.hdr, c.transfer));
        c.dirty = false;
        // Taken with the dirty flag: a wakeup after this marks the next picture.
        // The wake-up time: the due time of a picture handed over without a present lead.
        let woke = DUE_NS.swap(0, Ordering::AcqRel);
        drop(c);

        if let Some((seq, hdr, transfer)) = color {
            if gl.direct {
                // The codec's buffers carry the stream's own colour to the display: HDR is on
                // when asked for. The EGL surface follows the request on the hand-back.
                let on = hdr && transfer != 0;
                HDR_ACTIVE.store(on, Ordering::Release);
                TRANSFER_CODE.store(if on { transfer } else { 0 }, Ordering::Release);
            } else {
                gl.apply_color(hdr, transfer);
            }
            let mut c = lock(&CTL);
            c.color_done = c.color_done.max(seq);
            drop(c);
            CV.notify_all();
        }
        if width <= 0 || height <= 0 || gl.direct {
            continue;
        }
        let start = veylo_player::time::host_clock_ns();
        let mut rc = android_render_gl(width, height, fit);
        let end = veylo_player::time::host_clock_ns();
        if rc == 1 {
            // A new picture (redraws after a resize or a colour change have no due time): its
            // own due time when the engine handed it over a present lead ahead of it, else the
            // wake-up time.
            let due = match android_drawn_due_ns() {
                d if d > 0 => d,
                _ => woke,
            };
            gl.stamp_presentation(due);
        }
        if rc >= 0 && !gl.swap() {
            // The picture never reaches the screen: say why rather than count it silently.
            swap_errors += 1;
            if swap_errors == 1 || swap_errors.is_multiple_of(SWAP_ERROR_LOG_EVERY) {
                log(&format!("eglSwapBuffers failed (0x{:x}; {swap_errors} so far)", gl.egl_error()));
            }
            rc = -1;
        }
        let swap_end = veylo_player::time::host_clock_ns();
        if swap_end.saturating_sub(start) >= 250_000_000 {
            slow_presents += 1;
            if slow_presents == 1 || slow_presents.is_multiple_of(100) {
                log(&format!(
                    "slow present: render {} ms, swap {} ms (rc {rc}, {width}x{height}; {slow_presents} so far)",
                    end.saturating_sub(start) / 1_000_000,
                    swap_end.saturating_sub(end) / 1_000_000,
                ));
            }
        }
        if rc == -2 {
            continue;
        }
        let seq = if rc >= 0 {
            commit_seq += 1;
            commit_seq
        } else {
            0
        };
        android_report_present(&VeyloPresentSample {
            size: std::mem::size_of::<VeyloPresentSample>() as u32,
            rc,
            commit_seq: seq,
            render_start_ns: start,
            render_end_ns: end,
            swap_end_ns: swap_end,
        });
        if rc == 1 {
            FRAMES_PRESENTED.fetch_add(1, Ordering::AcqRel);
        }
    }
}

/// Stops the `veylo-gl` thread and waits up to `timeout` for it to release the window; false
/// while it is still busy. Call with [`ATTACH`] held.
fn detach_locked(timeout: Duration) -> bool {
    lock(&CTL).stop = true;
    CV.notify_all();
    let mut thread = lock(&THREAD);
    if thread.is_some() {
        let deadline = Instant::now() + timeout;
        let mut c = lock(&CTL);
        while !c.exited {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            c = CV.wait_timeout(c, deadline - now).map(|(g, _)| g).unwrap_or_else(|p| p.into_inner().0);
        }
        let exited = c.exited;
        drop(c);
        if !exited {
            log("the video thread is still busy");
            return false;
        }
        if let Some(handle) = thread.take() {
            let _ = handle.join();
        }
    }
    HDR_ACTIVE.store(false, Ordering::Release);
    TRANSFER_CODE.store(0, Ordering::Release);
    true
}

fn attach(env: JniEnv, surface: Object, width: c_int, height: c_int, hdr_output: bool) -> bool {
    let _attach = lock(&ATTACH);
    if !detach_locked(DETACH_TIMEOUT) || env.is_null() || surface.is_null() || width <= 0 || height <= 0 {
        return false;
    }
    let Some(lib) = LIBANDROID.as_ref() else {
        log("libandroid.so is not available");
        return false;
    };
    // SAFETY: a live JNIEnv of this thread and the Surface Kotlin passed.
    let ptr = unsafe { (lib.from_surface)(env, surface) };
    if ptr.is_null() {
        log("the Surface has no native window");
        return false;
    }
    let window = NativeWindow { ptr, release: lib.release };
    {
        let mut c = lock(&CTL);
        c.stop = false;
        c.exited = false;
        c.dirty = true;
        c.width = width;
        c.height = height;
        c.hdr = false;
        c.transfer = 0;
        c.color_done = c.color_seq;
        c.direct_want = false;
        c.direct_on = false;
        c.direct_token = 0;
        c.window = 0;
    }
    install_display_surface();
    FRAMES_PRESENTED.store(0, Ordering::Release);
    DIRECT_RENDERED_BASE.store(direct_output::direct_stats().rendered, Ordering::Release);
    HDR_ACTIVE.store(false, Ordering::Release);
    TRANSFER_CODE.store(0, Ordering::Release);
    let (ready_tx, ready_rx) = sync_channel(1);
    let spawned = std::thread::Builder::new()
        .name("veylo-gl".into())
        .spawn(move || gl_thread(window, hdr_output, ready_tx));
    match spawned {
        Ok(handle) => *lock(&THREAD) = Some(handle),
        Err(_) => {
            lock(&CTL).exited = true;
            log("could not start the video thread");
            return false;
        }
    }
    match ready_rx.recv_timeout(INIT_TIMEOUT) {
        Ok(true) => true,
        _ => {
            detach_locked(DETACH_TIMEOUT);
            false
        }
    }
}

/// Asks the `veylo-gl` thread for `hdr` / `transfer` and waits (bounded) for its answer.
fn request_color(hdr: bool, transfer: i32) {
    let seq = {
        let mut c = lock(&CTL);
        if c.stop || c.exited {
            return;
        }
        c.hdr = hdr;
        c.transfer = transfer;
        c.color_seq += 1;
        c.color_seq
    };
    CV.notify_all();
    let deadline = Instant::now() + COLOR_TIMEOUT;
    let mut c = lock(&CTL);
    while c.color_done < seq && !c.stop && !c.exited {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        c = CV.wait_timeout(c, deadline - now).map(|(g, _)| g).unwrap_or_else(|p| p.into_inner().0);
    }
}

fn redraw(change: impl FnOnce(&mut Ctl)) {
    let mut c = lock(&CTL);
    change(&mut c);
    c.dirty = true;
    drop(c);
    CV.notify_all();
}

// ------------------------------------------------------------------ JNI exports

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustRegisterCodecs(
    env: JniEnv,
    _this: Object,
    json: Object,
    emulator: u8,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let Some(text) = read_jstring(env, json) else { return };
        let Ok(Value::Array(items)) = serde_json::from_str::<Value>(&text) else {
            log("the video decoder list is not a JSON array");
            return;
        };
        let size = |v: &Value| v.as_u64().map(|n| u32::try_from(n).unwrap_or(u32::MAX)).unwrap_or(0);
        let codecs: Vec<AndroidCodecDescriptor> = items
            .iter()
            .filter_map(|c| {
                Some(AndroidCodecDescriptor {
                    name: c["name"].as_str()?.to_owned(),
                    mime: c["mime"].as_str()?.to_ascii_lowercase(),
                    hardware: c["hardware"].as_bool().unwrap_or(false),
                    supports_10bit: c["supports10bit"].as_bool().unwrap_or(false),
                    max_width: size(&c["maxWidth"]),
                    max_height: size(&c["maxHeight"]),
                })
            })
            .collect();
        register_device_codecs(codecs, emulator != 0);
        // Play's choice ranks sources by what these decoders take.
        crate::decoders::refresh();
    }));
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustAttach(
    env: JniEnv,
    _this: Object,
    surface: Object,
    width: c_int,
    height: c_int,
    hdr_output: u8,
) -> u8 {
    catch_unwind(AssertUnwindSafe(|| attach(env, surface, width, height, hdr_output != 0)))
        .unwrap_or(false)
        .into()
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustResize(
    _env: JniEnv,
    _this: Object,
    width: c_int,
    height: c_int,
) {
    let _ = catch_unwind(|| {
        if width > 0 && height > 0 {
            redraw(|c| {
                c.width = width;
                c.height = height;
            });
        }
    });
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustSetFit(_env: JniEnv, _this: Object, fit: c_int) {
    let _ = catch_unwind(|| redraw(|c| c.fit = fit.clamp(0, 2)));
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustSetColor(
    env: JniEnv,
    _this: Object,
    hdr: u8,
    transfer: Object,
    _gamut: Object,
) -> Object {
    catch_unwind(AssertUnwindSafe(|| {
        let transfer = match read_jstring(env, transfer).as_deref().map(str::trim) {
            Some("pq") => 1,
            Some("hlg") => 2,
            _ => 0,
        };
        request_color(hdr != 0, transfer);
        let active = HDR_ACTIVE.load(Ordering::Acquire);
        let name = match TRANSFER_CODE.load(Ordering::Acquire) {
            1 if active => "pq",
            2 if active => "hlg",
            _ => "bt.1886",
        };
        let answer = json!({ "hdrActive": active, "p3Active": false, "wideGamut": active, "transfer": name });
        new_jstring(env, &answer.to_string())
    }))
    .unwrap_or(null_mut())
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustStatus(env: JniEnv, _this: Object) -> Object {
    catch_unwind(AssertUnwindSafe(|| {
        if env.is_null() {
            return null_mut();
        }
        let (direct, w, h) = direct_layout();
        // Pictures the codec released to the display count as presented too.
        let direct_frames = direct_output::direct_stats()
            .rendered
            .saturating_sub(DIRECT_RENDERED_BASE.load(Ordering::Acquire));
        let presented = FRAMES_PRESENTED.load(Ordering::Acquire).saturating_add(direct_frames);
        let values: [i64; 7] = [
            i64::from(HDR_ACTIVE.load(Ordering::Acquire)),
            i64::from(TRANSFER_CODE.load(Ordering::Acquire)),
            0, // peak_nits: 0 -> VeyloVideo.kt reports the display's own peak.
            i64::try_from(presented).unwrap_or(i64::MAX),
            // Direct output: a decoder has the window, and its picture's size (square pixels).
            i64::from(direct),
            i64::from(w),
            i64::from(h),
        ];
        unsafe {
            let array = jni::<NewLongArrayFn>(env, NEW_LONG_ARRAY)(env, values.len() as i32);
            if array.is_null() {
                clear_exception(env);
                return null_mut();
            }
            jni::<SetLongArrayRegionFn>(env, SET_LONG_ARRAY_REGION)(env, array, 0, values.len() as i32, values.as_ptr());
            array
        }
    }))
    .unwrap_or(null_mut())
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustSetRefreshRate(
    _env: JniEnv,
    _this: Object,
    hz: f32,
) {
    let _ = catch_unwind(|| {
        let hz = if hz.is_finite() && hz > 0.0 { hz } else { 0.0 };
        REFRESH_HZ_BITS.store(hz.to_bits(), Ordering::Relaxed);
        android_set_display_refresh(hz);
    });
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustDetach(env: JniEnv, _this: Object) {
    let _ = catch_unwind(|| {
        let _attach = lock(&ATTACH);
        detach_locked(DETACH_TIMEOUT);
        set_listener(env, null_mut());
    });
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustSetDisplayHdr(
    _env: JniEnv,
    _this: Object,
    hdr10: u8,
    hlg: u8,
) {
    let _ = catch_unwind(|| direct_output::set_display_hdr(hdr10 != 0, hlg != 0));
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeRustSetDirectListener(
    env: JniEnv,
    _this: Object,
    listener: Object,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| set_listener(env, listener)));
}

// ------------------------------------------------------------------ direct-to-display output

/// How long [`GlWindow::take`] waits for the `veylo-gl` thread to let go of the window (it may
/// be compiling shaders for the first picture on a slow GPU).
const TAKE_TIMEOUT: Duration = Duration::from_secs(3);
/// Hand-over tokens (never 0).
static DIRECT_SEQ: AtomicU64 = AtomicU64::new(1);
/// The decoder's picture size while it has the window (`w << 32 | h`; 0: no decoder has it).
static DIRECT_SIZE: AtomicU64 = AtomicU64::new(0);
/// `direct_stats().rendered` at the last attach (`nativeRustStatus` counts from there).
static DIRECT_RENDERED_BASE: AtomicU64 = AtomicU64::new(0);

/// Whether a decoder has the window, and its picture's size.
fn direct_layout() -> (bool, u32, u32) {
    let size = DIRECT_SIZE.load(Ordering::Acquire);
    (size != 0, (size >> 32) as u32, size as u32)
}

/// A decoder asked for the window (the render thread skips warming up HDR shaders it will not
/// need).
pub(crate) fn direct_requested() -> bool {
    lock(&CTL).direct_want
}

/// The player's `DisplaySurface`: hands the `veylo-gl` thread's window to a MediaCodec decoder.
struct GlWindow;

impl DisplaySurface for GlWindow {
    fn available(&self) -> bool {
        let c = lock(&CTL);
        !c.stop && !c.exited && c.window != 0
    }

    fn take(&self, display_w: u32, display_h: u32) -> Option<TakenWindow> {
        let lib = LIBANDROID.as_ref()?;
        let deadline = Instant::now() + TAKE_TIMEOUT;
        let mut c = lock(&CTL);
        if c.stop || c.exited || c.window == 0 || c.direct_want {
            return None;
        }
        let token = DIRECT_SEQ.fetch_add(1, Ordering::Relaxed).max(1);
        c.direct_want = true;
        c.direct_token = token;
        CV.notify_all();
        while !c.direct_on && !c.stop && !c.exited && c.direct_token == token {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            c = CV.wait_timeout(c, deadline - now).map(|(g, _)| g).unwrap_or_else(|p| p.into_inner().0);
        }
        if !c.direct_on || c.stop || c.exited || c.direct_token != token || c.window == 0 {
            if c.direct_token == token {
                // Not in time: the thread keeps (or takes back) the window.
                c.direct_want = false;
                c.direct_token = 0;
                CV.notify_all();
            }
            log("the video thread did not hand the window over in time");
            return None;
        }
        let window = c.window as *mut c_void;
        // SAFETY: the live window of the running thread (cleared under this lock before the
        // thread lets go of its reference); the decoder's reference is released in give_back.
        unsafe { (lib.acquire)(window) };
        let size = if display_w > 0 && display_h > 0 { u64::from(display_w) << 32 | u64::from(display_h) } else { 1 };
        DIRECT_SIZE.store(size, Ordering::Release);
        drop(c);
        notify_listener();
        Some(TakenWindow { window, token })
    }

    fn valid(&self, token: u64) -> bool {
        let c = lock(&CTL);
        c.direct_token == token && !c.stop && !c.exited
    }

    fn give_back(&self, token: u64, window: *mut c_void) {
        let current = {
            let mut c = lock(&CTL);
            let current = c.direct_token == token;
            if current {
                c.direct_want = false;
                c.direct_token = 0;
            }
            current
        };
        CV.notify_all();
        if let Some(lib) = LIBANDROID.as_ref() {
            // SAFETY: the reference take() acquired for this hand-over, released once.
            unsafe { (lib.release)(window) };
        }
        // Also when the thread already forgot the hand-over (it stopped meanwhile).
        if current || lock(&CTL).direct_token == 0 {
            DIRECT_SIZE.store(0, Ordering::Release);
            notify_listener();
        }
    }
}

/// Makes the window available to MediaCodec decoders (once per process).
fn install_display_surface() {
    static INSTALLED: std::sync::Once = std::sync::Once::new();
    INSTALLED.call_once(|| direct_output::set_display_surface(Some(std::sync::Arc::new(GlWindow))));
}

/// VeyloVideo.kt's `Runnable` (a global reference) and its `run` method id, as addresses.
static LISTENER: Mutex<Option<(usize, usize)>> = Mutex::new(None);

/// Replaces the listener with `listener` (null: none).
fn set_listener(env: JniEnv, listener: Object) {
    if env.is_null() {
        return;
    }
    let mut slot = lock(&LISTENER);
    unsafe {
        if let Some((old, _)) = slot.take() {
            jni::<DeleteRefFn>(env, DELETE_GLOBAL_REF)(env, old as Object);
        }
        if listener.is_null() {
            return;
        }
        let class = jni::<GetObjectClassFn>(env, GET_OBJECT_CLASS)(env, listener);
        if class.is_null() {
            clear_exception(env);
            return;
        }
        let method = jni::<GetMethodIdFn>(env, GET_METHOD_ID)(env, class, c"run".as_ptr(), c"()V".as_ptr());
        jni::<DeleteRefFn>(env, DELETE_LOCAL_REF)(env, class);
        if method.is_null() {
            clear_exception(env);
            return;
        }
        let global = jni::<NewGlobalRefFn>(env, NEW_GLOBAL_REF)(env, listener);
        if global.is_null() {
            clear_exception(env);
            return;
        }
        *slot = Some((global as usize, method as usize));
    }
}

/// `JNIInvokeInterface` indices (jni.h).
const VM_ATTACH_CURRENT_THREAD: usize = 4;
const VM_DETACH_CURRENT_THREAD: usize = 5;
const VM_GET_ENV: usize = 6;
const JNI_OK: c_int = 0;
const JNI_VERSION_1_6: c_int = 0x0001_0006;
type GetEnvFn = unsafe extern "system" fn(*mut c_void, *mut JniEnv, c_int) -> c_int;
type AttachFn = unsafe extern "system" fn(*mut c_void, *mut JniEnv, *mut c_void) -> c_int;
type DetachFn = unsafe extern "system" fn(*mut c_void) -> c_int;

/// The JavaVM's function at `index`.
///
/// SAFETY: `vm` is the process's live `JavaVM*`, and `F` is that entry's signature.
unsafe fn vm_fn<F: Copy>(vm: *mut c_void, index: usize) -> F {
    const { assert!(std::mem::size_of::<F>() == std::mem::size_of::<*const c_void>()) };
    unsafe {
        let table = *(vm as *const *const *const c_void);
        let entry = *table.add(index);
        std::mem::transmute_copy::<*const c_void, F>(&entry)
    }
}

/// Runs the listener (VeyloVideo.kt posts its layout update to the main thread), attaching
/// this thread to the VM for the call if it is not attached.
fn notify_listener() {
    let slot = lock(&LISTENER);
    let Some((listener, method)) = *slot else { return };
    let vm = crate::android_video::java_vm();
    if vm.is_null() {
        return;
    }
    unsafe {
        let mut env: JniEnv = null_mut();
        let mut attached = false;
        if vm_fn::<GetEnvFn>(vm, VM_GET_ENV)(vm, &mut env, JNI_VERSION_1_6) != JNI_OK || env.is_null() {
            env = null_mut();
            if vm_fn::<AttachFn>(vm, VM_ATTACH_CURRENT_THREAD)(vm, &mut env, null_mut()) != JNI_OK || env.is_null() {
                return;
            }
            attached = true;
        }
        jni::<CallVoidMethodAFn>(env, CALL_VOID_METHOD_A)(env, listener as Object, method as *mut c_void, std::ptr::null());
        clear_exception(env);
        if attached {
            vm_fn::<DetachFn>(vm, VM_DETACH_CURRENT_THREAD)(vm);
        }
    }
}
