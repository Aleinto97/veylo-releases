//! The Android SurfaceView attached to the mpv instance owned by Dart.

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::{null_mut, NonNull};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{LazyLock, Mutex, OnceLock};

const JNI_VERSION_1_6: c_int = 0x0001_0006;
const MPV_FORMAT_INT64: c_int = 4;

// Stable JNI function table indices from jni.h. Only the entries used here are typed.
type Env = *const JniFunctions;
type Object = *mut c_void;

#[repr(C)]
struct JniFunctions {
    before_exception_clear: [*const c_void; 17],
    exception_clear: unsafe extern "system" fn(*mut Env),
    before_new_global_ref: [*const c_void; 3],
    new_global_ref: unsafe extern "system" fn(*mut Env, Object) -> Object,
    delete_global_ref: unsafe extern "system" fn(*mut Env, Object),
    before_new_string_utf: [*const c_void; 144],
    new_string_utf: unsafe extern "system" fn(*mut Env, *const c_char) -> Object,
}

type SetProperty = unsafe extern "C" fn(Object, *const c_char, c_int, *mut c_void) -> c_int;
type SetString = unsafe extern "C" fn(Object, *const c_char, *const c_char) -> c_int;
type GetString = unsafe extern "C" fn(Object, *const c_char) -> *mut c_char;
type Free = unsafe extern "C" fn(*mut c_void);
type CommandString = unsafe extern "C" fn(Object, *const c_char) -> c_int;
type SetJavaVm = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;

struct Mpv {
    set_property: SetProperty,
    set_property_string: SetString,
    get_property_string: GetString,
    free: Free,
    command_string: CommandString,
}

fn open_library(name: &CStr) -> Option<NonNull<c_void>> {
    let existing = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_NOLOAD) };
    NonNull::new(existing)
        .or_else(|| NonNull::new(unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW) }))
}

impl Mpv {
    fn load() -> Option<Self> {
        let library = open_library(c"libmpv.so")?;
        unsafe {
            // Keep the handle open for the process lifetime so these entry points stay valid.
            macro_rules! resolve {
                ($name:literal, $kind:ty) => {{
                    let symbol = libc::dlsym(library.as_ptr(), $name.as_ptr());
                    if symbol.is_null() {
                        libc::dlclose(library.as_ptr());
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $kind>(symbol)
                }};
            }
            Some(Self {
                set_property: resolve!(c"mpv_set_property", SetProperty),
                set_property_string: resolve!(c"mpv_set_property_string", SetString),
                get_property_string: resolve!(c"mpv_get_property_string", GetString),
                free: resolve!(c"mpv_free", Free),
                command_string: resolve!(c"mpv_command_string", CommandString),
            })
        }
    }

    fn set(&self, handle: i64, name: &CStr, value: &CStr) -> bool {
        let started = std::time::Instant::now();
        let ok = unsafe { (self.set_property_string)(handle as Object, name.as_ptr(), value.as_ptr()) >= 0 };
        slow_call(started, name, value);
        ok
    }

    fn read_string<T>(&self, handle: i64, name: &CStr, read: impl FnOnce(&CStr) -> T) -> Option<T> {
        let value = unsafe { (self.get_property_string)(handle as Object, name.as_ptr()) };
        let value = NonNull::new(value)?;
        let result = read(unsafe { CStr::from_ptr(value.as_ptr()) });
        unsafe { (self.free)(value.as_ptr().cast()) };
        Some(result)
    }

    fn set_wid(&self, handle: i64, mut wid: i64) -> bool {
        let started = std::time::Instant::now();
        let ok = unsafe {
            (self.set_property)(
                handle as Object,
                c"wid".as_ptr(),
                MPV_FORMAT_INT64,
                (&raw mut wid).cast(),
            ) >= 0
        };
        slow_call(started, c"wid", if wid == 0 { c"0" } else { c"surface" });
        ok
    }

    fn resize(&self, handle: i64, width: c_int, height: c_int) -> bool {
        let size = CString::new(format!("{width}x{height}")).expect("numeric surface size");
        self.set(handle, c"android-surface-size", &size)
    }

    fn set_mode(&self, handle: i64, direct: bool, software: bool) -> bool {
        let (vo, hwdec) = if direct {
            (c"mediacodec_embed", c"mediacodec")
        } else if software {
            (c"gpu-next", c"no")
        } else {
            // mpv's renderer takes MediaCodec frames zero-copy through AImageReader where the
            // device can (mpv-android's default), else copies them back.
            (c"gpu-next", c"mediacodec,mediacodec-copy")
        };
        // Direct output fills the Surface, which VeyloVideo.kt sizes to the picture; mpv's
        // renderer gets the window-sized Surface and letterboxes the picture itself.
        self.set(handle, c"keepaspect", if direct { c"no" } else { c"yes" })
            && self.set(handle, c"hwdec", hwdec)
            && self.set(handle, c"vo", vo)
    }

    fn clear_surface(&self, handle: i64) {
        // Setting vo on the mpv core thread runs UPDATE_VO and joins the old VO thread: after it
        // mpv holds no reference to the Surface. Nothing more is set here: on the emulator's
        // MediaCodec a following force-window/wid change never returned (CI), and neither is
        // needed: `wid` is only read when a video output starts, and every path that starts one
        // (nativeAttach, media_kit's texture controller) sets it first.
        self.set(handle, c"vo", c"null");
    }
}

/// An mpv option that took long to apply (it waits for mpv's core and video output threads):
/// logged with its name and value (never a URL: only surface options are set here).
fn slow_call(started: std::time::Instant, name: &CStr, value: &CStr) {
    let took = started.elapsed();
    if took >= std::time::Duration::from_millis(500) {
        crate::android::log(&format!(
            "video surface: mpv {}={} took {} ms",
            name.to_string_lossy(),
            value.to_string_lossy(),
            took.as_millis()
        ));
    }
}

static MPV: LazyLock<Option<Mpv>> = LazyLock::new(Mpv::load);
static JAVA_VM: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
static FFMPEG_JAVA_VM: OnceLock<()> = OnceLock::new();

fn register_ffmpeg_vm() -> bool {
    if FFMPEG_JAVA_VM.get().is_some() {
        return true;
    }
    let vm = JAVA_VM.load(Ordering::Acquire);
    if vm.is_null() {
        return false;
    }
    for name in [c"libavcodec.so", c"libmpv.so"] {
        let Some(library) = open_library(name) else {
            continue;
        };
        unsafe {
            let symbol = libc::dlsym(library.as_ptr(), c"av_jni_set_java_vm".as_ptr());
            if !symbol.is_null() {
                let set_vm = std::mem::transmute::<*mut c_void, SetJavaVm>(symbol);
                if set_vm(vm, null_mut()) >= 0 {
                    // Pin this FFmpeg instance so the registration survives until mpv starts.
                    let _ = FFMPEG_JAVA_VM.set(());
                    return true;
                }
            }
            libc::dlclose(library.as_ptr());
        }
    }
    false
}

struct AttachedSurface {
    handle: i64,
    // Store the global JNI reference as a pointer-sized integer. It belongs to the VM and must
    // be released by a thread with a current JNIEnv after mpv finishes using it.
    surface: usize,
    keepaspect: Option<CString>,
    colorspace_hint: Option<CString>,
}

impl AttachedSurface {
    fn release(self, env: *mut Env, mpv: &Mpv) {
        // The texture path can take over the same player. Restore options it doesn't set, while
        // the output still runs (mpv's last call here is vo=null).
        if let Some(value) = &self.keepaspect {
            mpv.set(self.handle, c"keepaspect", value);
        }
        if let Some(value) = &self.colorspace_hint {
            mpv.set(self.handle, c"target-colorspace-hint", value);
        }
        mpv.clear_surface(self.handle);
        unsafe { ((**env).delete_global_ref)(env, self.surface as Object) };
    }
}

static SURFACE: Mutex<Option<AttachedSurface>> = Mutex::new(None);

/// mpv's lightweight built-in profile, for a software-rendered device (the Android emulator,
/// whose GL is SwiftShader): the player's scalers and passes drop frames there.
#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeLightweight(_env: *mut Env, _this: Object, handle: i64) {
    if let Some(mpv) = MPV.as_ref() {
        if handle != 0 {
            unsafe { (mpv.command_string)(handle as Object, c"apply-profile fast".as_ptr()) };
        }
    }
}

#[no_mangle]
extern "system" fn JNI_OnLoad(vm: *mut c_void, _reserved: *mut c_void) -> c_int {
    JAVA_VM.store(vm, Ordering::Release);
    register_ffmpeg_vm();
    JNI_VERSION_1_6
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativePrepare(
    _env: *mut Env,
    _this: Object,
    handle: i64,
) -> u8 {
    let Some(mpv) = MPV.as_ref() else {
        return 0;
    };
    if handle == 0 || !register_ffmpeg_vm() || !mpv.set(handle, c"force-window", c"no") {
        return 0;
    }
    // Validate the rendered driver before Dart opens a file. Older media_kit builds omit gpu-next.
    let supported = mpv.set(handle, c"vo", c"gpu-next");
    (mpv.set(handle, c"vo", c"null") && supported) as u8
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeAttach(
    env: *mut Env,
    _this: Object,
    handle: i64,
    surface: Object,
    width: c_int,
    height: c_int,
    direct: u8,
    software: u8,
) -> u8 {
    let (Some(mpv), Ok(mut slot)) = (MPV.as_ref(), SURFACE.lock()) else {
        return 0;
    };
    if slot.is_some() || handle == 0 || surface.is_null() || width <= 0 || height <= 0 {
        return 0;
    }

    let global = unsafe { ((**env).new_global_ref)(env, surface) };
    if global.is_null() {
        // NewGlobalRef can raise OutOfMemoryError. Report the failure through the channel.
        unsafe { ((**env).exception_clear)(env) };
        return 0;
    }

    let surface = AttachedSurface {
        handle,
        surface: global as usize,
        keepaspect: mpv.read_string(handle, c"keepaspect", CStr::to_owned),
        colorspace_hint: mpv.read_string(handle, c"target-colorspace-hint", CStr::to_owned),
    };
    let attached = mpv.set_wid(handle, surface.surface as i64)
        && mpv.resize(handle, width, height)
        && mpv.set(handle, c"gpu-context", c"android")
        && mpv.set(handle, c"opengl-es", c"yes")
        && mpv.set(handle, c"target-colorspace-hint", c"no")
        && mpv.set(handle, c"hwdec-codecs", c"all")
        && mpv.set_mode(handle, direct != 0, software != 0)
        && mpv.set(handle, c"force-window", c"yes");
    if attached {
        *slot = Some(surface);
    } else {
        surface.release(env, mpv);
    }
    attached as u8
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeDetach(
    env: *mut Env,
    _this: Object,
    handle: i64,
) {
    let (Some(mpv), Ok(mut slot)) = (MPV.as_ref(), SURFACE.lock()) else {
        return;
    };
    if slot
        .as_ref()
        .is_some_and(|surface| surface.handle == handle)
    {
        slot.take()
            .expect("matching Android surface")
            .release(env, mpv);
    }
}

fn with_surface<T>(handle: i64, f: impl FnOnce(&Mpv) -> T) -> Option<T> {
    let slot = SURFACE.lock().ok()?;
    let mpv = MPV.as_ref()?;
    let _surface = slot.as_ref().filter(|surface| surface.handle == handle)?;
    Some(f(mpv))
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeResize(
    _env: *mut Env,
    _this: Object,
    handle: i64,
    width: c_int,
    height: c_int,
) {
    if width > 0 && height > 0 {
        with_surface(handle, |mpv| mpv.resize(handle, width, height));
    }
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeSetMode(
    _env: *mut Env,
    _this: Object,
    handle: i64,
    direct: u8,
    software: u8,
) -> u8 {
    with_surface(handle, |mpv| {
        mpv.set_mode(handle, direct != 0, software != 0)
    })
    .unwrap_or(false) as u8
}

#[no_mangle]
extern "system" fn Java_app_veylo_veylo_1flutter_VeyloVideo_nativeTransfer(
    env: *mut Env,
    _this: Object,
    handle: i64,
) -> Object {
    with_surface(handle, |mpv| {
        mpv.read_string(handle, c"video-params/gamma", |gamma| {
            // libmpv's transfer names are ASCII, which is also valid JNI modified UTF-8.
            unsafe { ((**env).new_string_utf)(env, gamma.as_ptr()) }
        })
        .unwrap_or(null_mut())
    })
    .unwrap_or(null_mut())
}
