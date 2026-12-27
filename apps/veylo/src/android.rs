//! NativeActivity entry point and private storage. No Java UI is involved: the activity is
//! `dev.veylo.nativeapp.VeyloActivity` (android/java), a NativeActivity that also keeps the add-on
//! link it was opened with. Also logcat, TV detection, in-app updates (VeyloUpdate.java) and links.
use anyhow::{Context, Result};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Mutex, OnceLock,
    },
};
use winit::platform::android::activity::AndroidApp;
static FILES: OnceLock<PathBuf> = OnceLock::new();
/// The activity, kept for questions about its window (see `probe`) and JNI calls. There is one for
/// the life of the process: VeyloActivity ends the process when it is destroyed.
static APP: Mutex<Option<AndroidApp>> = Mutex::new(None);
/// Bumped whenever immersive mode changes, or the window says that what the system draws over it
/// did (the keyboard, the bars, the camera's side): cached window insets are asked again.
static INSETS_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Where Android begins, before `android_main` (the manifest's `android.app.func_name`).
///
/// Android calls an activity "paused" as soon as another one has the focus, though it may well be
/// seen: as the small window a film goes on in, beside another app, under a question of the
/// system's. winit draws nothing from that word on: the small window stood still, or showed a corner
/// of the picture, and nothing of the film was noted. So the word is kept back until the activity
/// leaves the screen, which Android always tells next.
///
/// # Safety
/// Called by `NativeActivity` alone, on its main thread, with its own pointers.
#[no_mangle]
#[allow(non_snake_case)]
pub unsafe extern "C" fn Veylo_onCreate(
    activity: *mut ndk_sys::ANativeActivity,
    saved: *mut std::ffi::c_void,
    size: usize,
) {
    extern "C" {
        fn ANativeActivity_onCreate(
            activity: *mut ndk_sys::ANativeActivity,
            saved: *mut std::ffi::c_void,
            size: usize,
        );
    }
    // SAFETY: the entry point Android would have called itself, with what it was called with. It
    // fills `callbacks`, which live as long as the activity and are read on this thread.
    unsafe {
        ANativeActivity_onCreate(activity, saved, size);
        let told = &mut *(*activity).callbacks;
        if let (Some(pause), Some(stop)) = (told.onPause, told.onStop) {
            let _ = ON_PAUSE.set((pause, stop));
            told.onPause = Some(pause_later);
            told.onStop = Some(pause_and_stop);
        }
    }
}
type Told = unsafe extern "C" fn(*mut ndk_sys::ANativeActivity);
static ON_PAUSE: OnceLock<(Told, Told)> = OnceLock::new();
static PAUSED: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn pause_later(_: *mut ndk_sys::ANativeActivity) {
    PAUSED.store(true, Ordering::Relaxed);
}
unsafe extern "C" fn pause_and_stop(activity: *mut ndk_sys::ANativeActivity) {
    let Some((pause, stop)) = ON_PAUSE.get() else {
        return;
    };
    last_frame();
    // SAFETY: android-activity's own callbacks, on the thread and with the activity they expect.
    unsafe {
        // (Seen again in between it goes on as if nothing had been said: `onResume` is told anyway.)
        if PAUSED.swap(false, Ordering::Relaxed) {
            pause(activity);
        }
        stop(activity);
    }
}

/// Veylo leaves a television's screen: the pictures of its pages, up to 40 MB of a set that has little
/// for anybody, go with one more frame, drawn while there is a surface to draw on.
static LEAVING: AtomicBool = AtomicBool::new(false);
fn last_frame() {
    let Some(ctx) = LINK_WAKE.get().filter(|_| is_tv()) else {
        return;
    };
    LEAVING.store(true, Ordering::Release);
    ctx.request_repaint();
    // Until it has begun: what comes next waits for the end of it by itself. (The activity is behind
    // another one by now, and a frame is a matter of 16 ms.)
    let end = std::time::Instant::now() + std::time::Duration::from_millis(250);
    while LEAVING.load(Ordering::Acquire) && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    LEAVING.store(false, Ordering::Release);
}
/// Whether the frame that begins is that one, and lets all pictures go.
pub fn leaves() -> bool {
    LEAVING.swap(false, Ordering::AcqRel)
}

#[no_mangle]
fn android_main(app: AndroidApp) {
    // Before anything else can fail: stdout/stderr (every `eprintln!`) and panics reach logcat.
    route_stdio_to_logcat();
    let Some(dir) = app.internal_data_path() else {
        log("Veylo can't start: Android gave it no private storage");
        return;
    };
    install_early_panic_hook(dir.join("last-panic.txt"));
    // The player's stream cache and downloaded subtitles: <files>/cache/veylo/..., the folder the
    // Flutter app used, so an update keeps using (and bounding) the same cache. Android's temp
    // dir (/data/local/tmp) is not writable by apps and HOME is unset.
    veylo_player::io::set_cache_root(dir.join("cache"));
    let _ = FILES.set(dir);
    *APP.lock().unwrap_or_else(|e| e.into_inner()) = Some(app.clone());
    log(concat!("Veylo ", env!("CARGO_PKG_VERSION"), " starting"));
    crate::launch(eframe::NativeOptions {
        android_app: Some(app),
        ..Default::default()
    });
}
fn current_app() -> Option<AndroidApp> {
    APP.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
/// The activity has been handed over (JNI calls through `with_activity` can work).
pub(crate) fn activity_ready() -> bool {
    APP.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}
pub fn files_dir() -> Result<PathBuf> {
    FILES.get().cloned().context("Activity storage unavailable")
}

/// logcat priorities (android/log.h).
const LOG_INFO: i32 = 4;
const LOG_WARN: i32 = 5;
const LOG_ERROR: i32 = 6;

/// One message in logcat under the tag "veylo" (`adb logcat -s veylo`). The text is redacted
/// first (URLs, keys, tokens, e-mail addresses: `backend::redact_diagnostic`), so callers may pass
/// anything. A panic report is logged at error level, so it shows in an errors-only logcat.
pub fn log(message: &str) {
    let clean = crate::backend::redact_diagnostic(message);
    let priority = if clean.contains("panicked at") {
        LOG_ERROR
    } else {
        LOG_INFO
    };
    write_logcat(priority, &clean);
}

fn write_logcat(priority: i32, text: &str) {
    #[link(name = "log")]
    extern "C" {
        fn __android_log_write(
            prio: libc::c_int,
            tag: *const libc::c_char,
            text: *const libc::c_char,
        ) -> libc::c_int;
    }
    // logcat cuts an entry at about 4 KB: one entry per line, long lines in pieces.
    const PIECE: usize = 1000;
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let mut rest = line;
        while !rest.is_empty() {
            let mut end = rest.len().min(PIECE);
            while !rest.is_char_boundary(end) {
                end -= 1;
            }
            let (piece, tail) = rest.split_at(end);
            rest = tail;
            if let Ok(text) = std::ffi::CString::new(piece.replace('\0', " ")) {
                // SAFETY: two NUL-terminated strings that outlive the call.
                unsafe { __android_log_write(priority, c"veylo".as_ptr(), text.as_ptr()) };
            }
        }
    }
}

/// Android drops a native app's stdout and stderr. Both are pointed at a pipe whose lines go to
/// logcat (redacted, warning level), so `eprintln!` reports such as "Could not create the native
/// GPU window" are visible in `adb logcat`. Once per process.
fn route_stdio_to_logcat() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        use std::os::fd::FromRawFd;
        let mut fds = [0 as libc::c_int; 2];
        // SAFETY: pipe(2) fills the two-element array.
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return;
        }
        // SAFETY: fds[0] is the pipe's fresh read end; the File owns it from here on.
        let reader = unsafe { std::fs::File::from_raw_fd(fds[0]) };
        let spawned = std::thread::Builder::new()
            .name("veylo-stdio".into())
            .spawn(move || {
                use std::io::BufRead;
                for line in std::io::BufReader::new(reader).split(b'\n') {
                    let Ok(line) = line else { break };
                    let text = String::from_utf8_lossy(&line);
                    write_logcat(LOG_WARN, &crate::backend::redact_diagnostic(&text));
                }
            });
        // SAFETY: plain descriptor calls on descriptors this function owns (fds[1]) or that every
        // process has (1, 2). Without a reader the write end is dropped, never left to fill up.
        unsafe {
            if spawned.is_ok() {
                libc::dup2(fds[1], libc::STDOUT_FILENO);
                libc::dup2(fds[1], libc::STDERR_FILENO);
            }
            libc::close(fds[1]);
        }
    });
}

/// Until `backend::init` installs its own (equivalent) hook: a panic during start-up is written,
/// redacted, to files/last-panic.txt (`adb shell run-as dev.veylo.dx cat files/last-panic.txt` on
/// a debuggable build) and to logcat. Without it a start-up panic would leave no trace at all.
fn install_early_panic_hook(file: PathBuf) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(move || {
        std::panic::set_hook(Box::new(move |info| {
            let raw = format!("{info}\n{}", std::backtrace::Backtrace::force_capture());
            let clean = crate::backend::redact_diagnostic(&raw);
            let _ = crate::backend::write_private_file(&file, clean.as_bytes());
            write_logcat(LOG_ERROR, &clean);
        }));
    });
}

/// A system property ("ro.build.characteristics"), None when unset.
pub(crate) fn property(name: &std::ffi::CStr) -> Option<String> {
    let mut value = [0 as libc::c_char; 92]; // PROP_VALUE_MAX
                                             // SAFETY: a NUL-terminated name and a PROP_VALUE_MAX buffer, as bionic requires.
    let n = unsafe { libc::__system_property_get(name.as_ptr(), value.as_mut_ptr()) };
    if n <= 0 {
        return None;
    }
    // SAFETY: bionic NUL-terminates the value inside the buffer.
    let text = unsafe { std::ffi::CStr::from_ptr(value.as_ptr()) }
        .to_string_lossy()
        .trim()
        .to_owned();
    (!text.is_empty()).then_some(text)
}

/// Whether this device is a television (D-pad layout). Any of Android's own signals counts: the
/// UI mode is television, the device has the Leanback feature (Android TV, Google TV), or the
/// build says "tv" in ro.build.characteristics (what the Dioxus app checked; true on the TCL TV).
/// Asked of the activity once and cached; before the activity exists only the property is read.
#[allow(dead_code)] // called by the app's `is_tv()` (lib.rs), with the VEYLO_TV override there
pub fn is_tv() -> bool {
    static TV: OnceLock<bool> = OnceLock::new();
    if let Some(tv) = TV.get() {
        return *tv;
    }
    let characteristics = property(c"ro.build.characteristics")
        .is_some_and(|v| v.split(',').any(|c| c.trim() == "tv"));
    let asked = with_activity(|env, activity| {
        let service = env
            .get_static_field(
                jni_str!("android/content/Context"),
                jni_str!("UI_MODE_SERVICE"),
                jni_sig!("Ljava/lang/String;"),
            )?
            .l()?;
        let ui_mode = env
            .call_method(
                activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[(&service).into()],
            )?
            .l()?;
        // Configuration.UI_MODE_TYPE_TELEVISION
        let television = !ui_mode.is_null()
            && env
                .call_method(
                    &ui_mode,
                    jni_str!("getCurrentModeType"),
                    jni_sig!("()I"),
                    &[],
                )?
                .i()?
                == 4;
        let pm = env
            .call_method(
                activity,
                jni_str!("getPackageManager"),
                jni_sig!("()Landroid/content/pm/PackageManager;"),
                &[],
            )?
            .l()?;
        let leanback = env.new_string("android.software.leanback")?;
        let has_leanback = env
            .call_method(
                &pm,
                jni_str!("hasSystemFeature"),
                jni_sig!("(Ljava/lang/String;)Z"),
                &[(&leanback).into()],
            )?
            .z()?;
        Ok(television || has_leanback)
    });
    match asked {
        Ok(tv) => *TV.get_or_init(|| tv || characteristics),
        Err(_) => characteristics,
    }
}

/// Hand a downloaded, verified update APK to Android's installer (VeyloUpdate.java). Returns
/// "installing" (Android's "Update this app?" screen follows), or "permission" when the viewer
/// must first allow Veylo to install apps (that Settings page is opened; press Update again after).
/// Copies the APK into an installer session: call it off the UI thread (`spawn_blocking`).
/// A failure after the hand-off arrives later through [`update_error`].
pub fn install_update(apk: &Path) -> Result<String> {
    with_activity(|env, activity| {
        let cls = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloUpdate")?;
        let path = env.new_string(apk.to_string_lossy())?;
        let status = env
            .call_static_method(
                &cls,
                jni_str!("install"),
                jni_sig!("(Landroid/app/Activity;Ljava/lang/String;)Ljava/lang/String;"),
                &[activity.into(), (&path).into()],
            )?
            .l()?;
        if status.is_null() {
            return Err(jni::errors::Error::NullPtr("installer status"));
        }
        let status = env.cast_local::<jni::objects::JString>(status)?;
        status.try_to_string(env)
    })
    .map_err(|_| anyhow::anyhow!(tr!("Couldn't start Android's installer")))
}

/// How the last update ended after it was handed to Android, once; None while nothing went wrong.
/// The viewer said no (`Some(None)`), or the installer refused it, or its question could not be
/// shown: why, in plain words, never a path or URL. Poll it while an update is in progress.
pub fn update_error() -> Option<Option<String>> {
    let said = take_static_string("dev.veylo.nativeapp.VeyloUpdate", jni_str!("takeError"))?;
    if said.is_empty() {
        return Some(None);
    }
    // The Java side speaks English; the installer's own words after it are in the system's.
    Some(Some(match said.strip_prefix("The update wasn't installed: ") {
        Some(why) => tr!("The update wasn't installed: {why}"),
        None => crate::lang::say(&said).to_owned(),
    }))
}

/// The `stremio:` or `veylo:` link that opened the app or reached it while it runs, once
/// (VeyloActivity keeps the latest). None when there is none. Never log it: an add-on link can
/// carry a key. Cheap enough to poll a few times a second, e.g. on every resume.
#[allow(dead_code)] // polled by the app to open add-on links
pub fn launch_link() -> Option<String> {
    let link = take_static_string("dev.veylo.nativeapp.VeyloActivity", jni_str!("takeLink"))?;
    let (scheme, _) = link.split_once(':')?;
    (scheme.eq_ignore_ascii_case("stremio") || scheme.eq_ignore_ascii_case("veylo")).then_some(link)
}

/// The UI that a link reaching the running app wakes (see `wake_on_links`).
static LINK_WAKE: OnceLock<egui::Context> = OnceLock::new();
/// A link reached the running app and was not looked for yet.
static LINK_ARRIVED: AtomicBool = AtomicBool::new(false);

/// Whether a link reached the running app since the last call. The frame it woke must take it
/// even right after another look: an idle app may draw no other.
pub fn link_arrived() -> bool {
    LINK_ARRIVED.swap(false, Ordering::AcqRel)
}

/// Lets a link that reaches the running app wake the UI. An idle app draws no frames, and the
/// link is only taken on a frame (app.rs `poll_android`), so until something else moved it sat
/// unread. VeyloActivity calls its `linkArrived` once it keeps a link (or a picked file); this
/// registers it, and `saveNow` (see `save_now`), `insetsChanged` and `giveBack` with it.
pub fn wake_on_links(ctx: &egui::Context) {
    extern "system" fn wake(_env: *mut std::ffi::c_void, _class: *mut std::ffi::c_void) {
        LINK_ARRIVED.store(true, Ordering::Release);
        if let Some(ctx) = LINK_WAKE.get() {
            ctx.request_repaint();
        }
    }
    extern "system" fn insets_changed(_env: *mut std::ffi::c_void, _class: *mut std::ffi::c_void) {
        INSETS_EPOCH.fetch_add(1, Ordering::Relaxed);
        if let Some(ctx) = LINK_WAKE.get() {
            ctx.request_repaint();
        }
    }
    /// Memory that is free but kept goes back to the system. On Java's main thread, which does not
    /// wait for it.
    extern "system" fn give_back(_env: *mut std::ffi::c_void, _class: *mut std::ffi::c_void) {
        let _ = std::thread::Builder::new()
            .name("veylo-trim".into())
            .spawn(veylo_player::pool::trim_process_memory);
    }
    if LINK_WAKE.set(ctx.clone()).is_err() {
        return;
    }
    let registered = with_activity(|env, activity| {
        let class = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloActivity")?;
        // SAFETY: each is a static native method's function, `()V`: they take the JNIEnv and
        // the class and return nothing.
        let methods = unsafe {
            [
                jni::NativeMethod::from_raw_parts(
                    jni_str!("linkArrived"),
                    jni_str!("()V"),
                    wake as *mut std::ffi::c_void,
                ),
                jni::NativeMethod::from_raw_parts(
                    jni_str!("saveNow"),
                    jni_str!("()V"),
                    save_now as *mut std::ffi::c_void,
                ),
                jni::NativeMethod::from_raw_parts(
                    jni_str!("insetsChanged"),
                    jni_str!("()V"),
                    insets_changed as *mut std::ffi::c_void,
                ),
                jni::NativeMethod::from_raw_parts(
                    jni_str!("giveBack"),
                    jni_str!("()V"),
                    give_back as *mut std::ffi::c_void,
                ),
            ]
        };
        unsafe { env.register_native_methods(&class, &methods) }
    });
    if let Err(e) = registered {
        eprintln!("Links reaching the running app wait for the next frame: {e:#}");
    }
}

/// VeyloActivity is being destroyed and ends the process next: write the progress and the settings
/// that still wait. On Java's main thread, so never for longer than two seconds.
extern "system" fn save_now(_env: *mut std::ffi::c_void, _class: *mut std::ffi::c_void) {
    let (done, saved) = std::sync::mpsc::channel();
    let started = std::thread::Builder::new()
        .name("veylo-save".into())
        .spawn(move || {
            // Settings first: they never wait for a busy database.
            crate::backend::flush_writes();
            if let Ok(runtime) = crate::backend::runtime() {
                runtime.block_on(crate::backend::flush_progress());
                let _ = done.send(());
                // The rest of the time there is, for the device the film goes on with.
                let limit = std::time::Duration::from_secs(2);
                runtime.block_on(crate::backend::sync_before_leaving(limit));
            }
            let _ = done.send(());
        });
    if started.is_ok() {
        let end = std::time::Instant::now() + std::time::Duration::from_secs(2);
        // Saved, then sent.
        for _ in 0..2 {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if saved.recv_timeout(left).is_err() {
                return;
            }
        }
    }
}

/// Call `static String name()` on one of the app's classes, None when it returns null or fails.
pub(crate) fn take_static_string(
    class: &str,
    name: &'static jni::strings::JNIStr,
) -> Option<String> {
    with_activity(|env, activity| {
        let cls = load_app_class(env, activity, class)?;
        let obj = env
            .call_static_method(&cls, name, jni_sig!("()Ljava/lang/String;"), &[])?
            .l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let text = env.cast_local::<jni::objects::JString>(obj)?;
        Ok(Some(text.try_to_string(env)?))
    })
    .ok()
    .flatten()
}
/// NativeActivity's content rect (left, top, right, bottom in pixels; zero until known).
pub fn content_rect() -> (i32, i32, i32, i32) {
    current_app().map_or((0, 0, 0, 0), |app| {
        let r = app.content_rect();
        (r.left, r.top, r.right, r.bottom)
    })
}
/// Everything `insets::resolve` needs about the window. JNI failures (the decor view not
/// attached yet, a missing method on an old release) leave that part empty.
pub fn probe(window: (i32, i32), content: (i32, i32, i32, i32)) -> crate::insets::Probe {
    let mut probe = crate::insets::Probe {
        window,
        content,
        ..Default::default()
    };
    let Some(app) = current_app() else {
        return probe;
    };
    let vm_ptr = app.vm_as_ptr();
    let activity = app.activity_as_ptr();
    if vm_ptr.is_null() || activity.is_null() {
        return probe;
    }
    // SAFETY: android-activity hands out the process's JavaVM, valid for its lifetime.
    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr.cast()) };
    let _ = vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        probe.sdk = env
            .get_static_field(
                jni_str!("android/os/Build$VERSION"),
                jni_str!("SDK_INT"),
                jni_sig!("I"),
            )?
            .i()?;
        // SAFETY: `activity` is NativeActivity's global reference to the Java activity,
        // alive while the app runs. A local reference is made from it, so the wrapper
        // owns only what it is given; `ManuallyDrop` keeps the global one untouched.
        let global =
            std::mem::ManuallyDrop::new(unsafe { JObject::from_raw(env, activity.cast()) });
        let activity = env.new_local_ref(&*global)?;
        probe.bars = bar_dimensions(env, &activity);
        let told = window_insets(env, &activity, probe.sdk).ok().flatten();
        (probe.reported, probe.keyboard) = told.map_or((None, None), |(bars, keys)| (Some(bars), keys));
        Ok(())
    });
    probe
}
use jni::{jni_sig, jni_str, objects::JObject, Env};
/// The framework's own status and navigation bar heights, (0, 0) where unknown.
fn bar_dimensions(env: &mut Env, activity: &JObject) -> (i32, i32) {
    let mut size = |name: &'static jni::strings::JNIStr| -> jni::errors::Result<i32> {
        let res = env
            .call_method(
                activity,
                jni_str!("getResources"),
                jni_sig!("()Landroid/content/res/Resources;"),
                &[],
            )?
            .l()?;
        let name = env.new_string(name.to_str())?;
        let kind = env.new_string("dimen")?;
        let pkg = env.new_string("android")?;
        let id = env
            .call_method(
                &res,
                jni_str!("getIdentifier"),
                jni_sig!("(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)I"),
                &[(&name).into(), (&kind).into(), (&pkg).into()],
            )?
            .i()?;
        if id == 0 {
            return Ok(0);
        }
        env.call_method(
            &res,
            jni_str!("getDimensionPixelSize"),
            jni_sig!("(I)I"),
            &[id.into()],
        )?
        .i()
    };
    let status = size(jni_str!("status_bar_height")).unwrap_or(0);
    let nav = size(jni_str!("navigation_bar_height")).unwrap_or(0);
    (status, nav)
}
/// The decor view's root insets for the system bars and the display cutout: relative to
/// the window's own frame, so a window laid out inside the bars reports zero. With them what the
/// on-screen keyboard covers, where that is told apart (Android 11 on). `None` while the view is
/// not attached.
fn window_insets(
    env: &mut Env,
    activity: &JObject,
    sdk: i32,
) -> jni::errors::Result<Option<(crate::insets::PxInsets, Option<i32>)>> {
    let window = env
        .call_method(
            activity,
            jni_str!("getWindow"),
            jni_sig!("()Landroid/view/Window;"),
            &[],
        )?
        .l()?;
    if window.is_null() {
        return Ok(None);
    }
    // `peekDecorView` never builds the view hierarchy (this is not the UI thread).
    let decor = env
        .call_method(
            &window,
            jni_str!("peekDecorView"),
            jni_sig!("()Landroid/view/View;"),
            &[],
        )?
        .l()?;
    if decor.is_null() {
        return Ok(None);
    }
    let insets = env
        .call_method(
            &decor,
            jni_str!("getRootWindowInsets"),
            jni_sig!("()Landroid/view/WindowInsets;"),
            &[],
        )?
        .l()?;
    if insets.is_null() {
        return Ok(None);
    }
    if sdk >= 30 {
        let ty = |env: &mut Env, name: &'static jni::strings::JNIStr| -> jni::errors::Result<i32> {
            env.call_static_method(
                jni_str!("android/view/WindowInsets$Type"),
                name,
                jni_sig!("()I"),
                &[],
            )?
            .i()
        };
        let bars = ty(env, jni_str!("systemBars"))? | ty(env, jni_str!("displayCutout"))?;
        let keyboard = ty(env, jni_str!("ime"))?;
        let mut of = |types: i32| -> jni::errors::Result<Option<crate::insets::PxInsets>> {
            let box_ = env
                .call_method(
                    &insets,
                    jni_str!("getInsets"),
                    jni_sig!("(I)Landroid/graphics/Insets;"),
                    &[types.into()],
                )?
                .l()?;
            if box_.is_null() {
                return Ok(None);
            }
            let mut edge = |name: &'static jni::strings::JNIStr| -> jni::errors::Result<i32> {
                env.get_field(&box_, name, jni_sig!("I"))?.i()
            };
            Ok(Some(crate::insets::PxInsets {
                top: edge(jni_str!("top"))?,
                bottom: edge(jni_str!("bottom"))?,
                left: edge(jni_str!("left"))?,
                right: edge(jni_str!("right"))?,
            }))
        };
        // (Nothing of a keyboard that is away.)
        let (bars, keyboard) = (of(bars)?, of(keyboard)?.map(|k| k.bottom));
        Ok(bars.map(|bars| (bars, keyboard)))
    } else {
        let mut edge = |name: &'static jni::strings::JNIStr| -> jni::errors::Result<i32> {
            env.call_method(&insets, name, jni_sig!("()I"), &[])?.i()
        };
        let (top, bottom) = (
            edge(jni_str!("getSystemWindowInsetTop"))?,
            // (The keyboard is in the other one while it is up.)
            edge(jni_str!("getStableInsetBottom"))?,
        );
        let (left, right) = (
            edge(jni_str!("getSystemWindowInsetLeft"))?,
            edge(jni_str!("getSystemWindowInsetRight"))?,
        );
        let bars = crate::insets::PxInsets {
            top,
            bottom,
            left,
            right,
        };
        Ok(Some((bars, None)))
    }
}
/// Opens `url` in the system browser: `Intent(ACTION_VIEW, Uri.parse(url))` in a task of its
/// own, started from the activity on the calling thread (any thread; it is attached for the call).
/// Only https addresses are sent; a Java exception (no browser) is cleared and returned as an error.
pub fn open_url(url: &str) -> Result<()> {
    anyhow::ensure!(
        crate::account::browser_url_ok(url),
        tr!("Not a web address")
    );
    with_activity(|env, activity| {
        let text = env.new_string(url)?;
        let uri = env
            .call_static_method(
                jni_str!("android/net/Uri"),
                jni_str!("parse"),
                jni_sig!("(Ljava/lang/String;)Landroid/net/Uri;"),
                &[(&text).into()],
            )?
            .l()?;
        let view = env
            .get_static_field(
                jni_str!("android/content/Intent"),
                jni_str!("ACTION_VIEW"),
                jni_sig!("Ljava/lang/String;"),
            )?
            .l()?;
        let intent = env.new_object(
            jni_str!("android/content/Intent"),
            jni_sig!("(Ljava/lang/String;Landroid/net/Uri;)V"),
            &[(&view).into(), (&uri).into()],
        )?;
        let new_task = env
            .get_static_field(
                jni_str!("android/content/Intent"),
                jni_str!("FLAG_ACTIVITY_NEW_TASK"),
                jni_sig!("I"),
            )?
            .i()?;
        env.call_method(
            &intent,
            jni_str!("addFlags"),
            jni_sig!("(I)Landroid/content/Intent;"),
            &[new_task.into()],
        )?;
        env.call_method(
            activity,
            jni_str!("startActivity"),
            jni_sig!("(Landroid/content/Intent;)V"),
            &[(&intent).into()],
        )?;
        Ok(())
    })
    .map_err(|_| anyhow::anyhow!(tr!("No browser could open the page")))
}

/// Run a JNI block with the NativeActivity's local reference, clearing any Java exception on error.
pub(crate) fn with_activity<T>(
    f: impl FnOnce(&mut Env<'_>, &JObject<'_>) -> jni::errors::Result<T>,
) -> Result<T> {
    let app = current_app().context("Activity unavailable")?;
    let vm_ptr = app.vm_as_ptr();
    let activity = app.activity_as_ptr();
    anyhow::ensure!(
        !vm_ptr.is_null() && !activity.is_null(),
        "Activity unavailable"
    );
    // SAFETY: android-activity hands out the process's JavaVM, valid for its lifetime.
    let vm = unsafe { jni::JavaVM::from_raw(vm_ptr.cast()) };
    vm.attach_current_thread(|env| -> jni::errors::Result<T> {
        let out = (|| -> jni::errors::Result<T> {
            // SAFETY: as in `probe`: a local reference is made from NativeActivity's global one,
            // which `ManuallyDrop` leaves untouched.
            let global =
                std::mem::ManuallyDrop::new(unsafe { JObject::from_raw(env, activity.cast()) });
            let activity = env.new_local_ref(&*global)?;
            f(env, &activity)
        })();
        if out.is_err() && env.exception_check() {
            env.exception_clear();
        }
        out
    })
    .map_err(|_| anyhow::anyhow!("Android system call failed"))
}

/// Writes a file into Downloads, where the viewer finds it. Where it is there.
pub fn save_to_downloads(name: &str, kind: &str, data: &[u8]) -> Result<String> {
    let place = with_activity(|env, activity| {
        let class = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloFiles")?;
        let (name, kind) = (env.new_string(name)?, env.new_string(kind)?);
        let data = env.byte_array_from_slice(data)?;
        let place = env
            .call_static_method(
                &class,
                jni_str!("saveToDownloads"),
                jni_sig!(
                    "(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;[B)Ljava/lang/String;"
                ),
                &[activity.into(), (&name).into(), (&kind).into(), (&data).into()],
            )?
            .l()?;
        if place.is_null() {
            return Ok(None);
        }
        let place = env.cast_local::<jni::objects::JString>(place)?;
        Ok(Some(place.try_to_string(env)?))
    })?;
    place.context(tr!("Couldn't write the file"))
}
/// Opens Android's file picker; false where there is none. What was picked comes as
/// [`picked_file`].
pub fn pick_file() -> bool {
    with_activity(|env, activity| {
        let class = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloFiles")?;
        env.call_static_method(
            &class,
            jni_str!("pick"),
            jni_sig!("(Landroid/app/Activity;)Z"),
            &[activity.into()],
        )?
        .z()
    })
    .unwrap_or(false)
}
/// Veylo's copy of the file picked last, once.
pub fn picked_file() -> Option<PathBuf> {
    take_static_string("dev.veylo.nativeapp.VeyloFiles", jni_str!("takePicked")).map(Into::into)
}

/// Copy plain text to Android's system clipboard via `ClipboardManager`. Marked as sensitive:
/// Recovery Keys and add-on links pass through here, and Android would show them in a preview.
pub fn copy_text(label: &str, text: &str) -> Result<()> {
    with_activity(|env, activity| {
        let service = env
            .get_static_field(
                jni_str!("android/content/Context"),
                jni_str!("CLIPBOARD_SERVICE"),
                jni_sig!("Ljava/lang/String;"),
            )?
            .l()?;
        let clipboard = env
            .call_method(
                activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[(&service).into()],
            )?
            .l()?;
        if clipboard.is_null() {
            return Err(jni::errors::Error::NullPtr("ClipboardManager unavailable"));
        }
        let jlabel = env.new_string(label)?;
        let jtext = env.new_string(text)?;
        let clip = env
            .call_static_method(
                jni_str!("android/content/ClipData"),
                jni_str!("newPlainText"),
                jni_sig!(
                    "(Ljava/lang/CharSequence;Ljava/lang/CharSequence;)Landroid/content/ClipData;"
                ),
                &[(&jlabel).into(), (&jtext).into()],
            )?
            .l()?;
        let about = env
            .call_method(
                &clip,
                jni_str!("getDescription"),
                jni_sig!("()Landroid/content/ClipDescription;"),
                &[],
            )?
            .l()?;
        let marks = env.new_object(jni_str!("android/os/PersistableBundle"), jni_sig!("()V"), &[])?;
        // (`ClipDescription.EXTRA_IS_SENSITIVE`, by its value: the name is Android 13's.)
        let sensitive = env.new_string("android.content.extra.IS_SENSITIVE")?;
        env.call_method(
            &marks,
            jni_str!("putBoolean"),
            jni_sig!("(Ljava/lang/String;Z)V"),
            &[(&sensitive).into(), true.into()],
        )?;
        env.call_method(
            &about,
            jni_str!("setExtras"),
            jni_sig!("(Landroid/os/PersistableBundle;)V"),
            &[(&marks).into()],
        )?;
        env.call_method(
            &clipboard,
            jni_str!("setPrimaryClip"),
            jni_sig!("(Landroid/content/ClipData;)V"),
            &[(&clip).into()],
        )?;
        Ok(())
    })
}

/// Read plain text from Android's system clipboard via `ClipboardManager`, if any.
pub fn paste_text() -> Result<Option<String>> {
    with_activity(|env, activity| {
        let service = env
            .get_static_field(
                jni_str!("android/content/Context"),
                jni_str!("CLIPBOARD_SERVICE"),
                jni_sig!("Ljava/lang/String;"),
            )?
            .l()?;
        let clipboard = env
            .call_method(
                activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[(&service).into()],
            )?
            .l()?;
        if clipboard.is_null() {
            return Ok(None);
        }
        let has = env
            .call_method(&clipboard, jni_str!("hasPrimaryClip"), jni_sig!("()Z"), &[])?
            .z()?;
        if !has {
            return Ok(None);
        }
        let clip = env
            .call_method(
                &clipboard,
                jni_str!("getPrimaryClip"),
                jni_sig!("()Landroid/content/ClipData;"),
                &[],
            )?
            .l()?;
        if clip.is_null() {
            return Ok(None);
        }
        let count = env
            .call_method(&clip, jni_str!("getItemCount"), jni_sig!("()I"), &[])?
            .i()?;
        if count <= 0 {
            return Ok(None);
        }
        let item = env
            .call_method(
                &clip,
                jni_str!("getItemAt"),
                jni_sig!("(I)Landroid/content/ClipData$Item;"),
                &[0i32.into()],
            )?
            .l()?;
        if item.is_null() {
            return Ok(None);
        }
        let chars = env
            .call_method(
                &item,
                jni_str!("coerceToText"),
                jni_sig!("(Landroid/content/Context;)Ljava/lang/CharSequence;"),
                &[activity.into()],
            )?
            .l()?;
        if chars.is_null() {
            return Ok(None);
        }
        let text_obj = env
            .call_method(
                &chars,
                jni_str!("toString"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        if text_obj.is_null() {
            return Ok(None);
        }
        let jstr = env.cast_local::<jni::objects::JString>(text_obj)?;
        Ok(Some(jstr.try_to_string(env)?))
    })
}
/// Load an app class bundled in `classes.dex` using the Activity's class loader (system
/// `FindClass` from native threads only searches boot classes).
pub(crate) fn load_app_class<'local>(
    env: &mut Env<'local>,
    activity: &JObject<'_>,
    name: &str,
) -> jni::errors::Result<jni::objects::JClass<'local>> {
    let loader = env
        .call_method(
            activity,
            jni_str!("getClassLoader"),
            jni_sig!("()Ljava/lang/ClassLoader;"),
            &[],
        )?
        .l()?;
    let jname = env.new_string(name)?;
    let cls_obj = env
        .call_method(
            &loader,
            jni_str!("loadClass"),
            jni_sig!("(Ljava/lang/String;)Ljava/lang/Class;"),
            &[(&jname).into()],
        )?
        .l()?;
    env.cast_local::<jni::objects::JClass>(cls_obj)
}

pub fn insets_epoch() -> u64 {
    INSETS_EPOCH.load(Ordering::Relaxed)
}

/// What a film asks of Android and Android of the film (VeyloPlayback.java): the screen stays on
/// and other sound stops while it plays; it pauses when the headphones go, a call comes or the
/// app is left; and the headphones' button, the small window's and a watch's reach it.
pub mod film {
    use super::*;
    use std::sync::Mutex;
    use std::time::Instant;
    use veylo_player::engine::EngineState;

    /// The films in a player, and those of them that play: of two sessions the older one ends
    /// after the newer has begun.
    static FILMS: Mutex<(u32, u32)> = Mutex::new((0, 0));
    /// What was told last (VeyloPlayback's own numbers).
    static TOLD: AtomicU32 = AtomicU32::new(0);
    /// 0: nothing; 1: pause; 2: go on.
    static WISH: AtomicU32 = AtomicU32::new(0);
    /// Veylo is behind another app.
    static AWAY: AtomicBool = AtomicBool::new(false);
    /// What else is asked for, which the player's screen does as if a key had been pressed.
    static ASKED: Mutex<Vec<Asked>> = Mutex::new(Vec::new());
    /// Which episode it is, and whether there is one to go on to: the player's screen knows.
    static BESIDE: Mutex<(String, bool)> = Mutex::new((String::new(), false));
    /// Counts what changes there.
    static BESIDES: AtomicU32 = AtomicU32::new(0);

    /// VeyloPlayback's own numbers, from 3 on.
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub enum Asked {
        Stop,
        Next,
        Previous,
        Forward,
        Back,
        /// To this second.
        Seek(f64),
    }

    /// A film in a player.
    pub struct Open {
        /// What Android was told of it last, and when.
        told: Option<(About, Instant)>,
    }

    /// What Android shows of a film.
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct About {
        at: f64,
        length: f64,
        plays: bool,
        /// How fast its time runs now.
        speed: f64,
        beside: u32,
    }

    impl About {
        /// Whether `now`, `secs` later, is what follows from it by itself.
        fn leads_to(&self, now: &About, secs: f64) -> bool {
            const NEAR: f64 = 1.5;
            let from = About {
                at: now.at,
                ..*self
            };
            from == *now && (self.at + self.speed * secs - now.at).abs() < NEAR
        }
    }

    impl Default for Open {
        fn default() -> Self {
            // (What was wished of the one before is not for this one.)
            WISH.store(0, Ordering::Release);
            ASKED.lock().unwrap_or_else(|p| p.into_inner()).clear();
            beside("", false);
            count(|f| f.0 += 1);
            Self { told: None }
        }
    }

    impl Open {
        /// Asked with every picture; says something only where Android would be wrong by now.
        pub fn is_at(&mut self, title: &str, s: &EngineState) {
            if !s.loaded {
                return;
            }
            let plays = !s.paused && !s.ended;
            let now = About {
                at: s.position_secs.max(0.),
                length: s.duration_secs.max(0.),
                plays,
                speed: if plays && !s.buffering { s.speed as f64 } else { 0. },
                beside: BESIDES.load(Ordering::Relaxed),
            };
            let right = (self.told.as_ref())
                .is_some_and(|(was, when)| was.leads_to(&now, when.elapsed().as_secs_f64()));
            if !right {
                self.told = Some((now, Instant::now()));
                about(title, now);
            }
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            count(|f| f.0 = f.0.saturating_sub(1));
        }
    }

    /// Which episode it is ("" for a film), and whether there is one, or a clip, to go on to.
    pub fn beside(line: &str, next: bool) {
        let mut known = BESIDE.lock().unwrap_or_else(|p| p.into_inner());
        if known.0 != line || known.1 != next {
            *known = (line.to_owned(), next);
            BESIDES.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// One that plays.
    pub struct Hold(());

    impl Hold {
        pub fn new() -> Self {
            count(|f| f.1 += 1);
            Self(())
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            count(|f| f.1 = f.1.saturating_sub(1));
        }
    }

    /// Whether Android wants the film to go on (after a call) or to pause, once.
    pub fn wish() -> Option<bool> {
        match WISH.swap(0, Ordering::AcqRel) {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        }
    }

    /// Whether nobody sees the film: Veylo is not on the screen, not even as a small window.
    pub fn away() -> bool {
        AWAY.load(Ordering::Acquire)
    }

    /// What else was asked of the film since the last call.
    pub fn asked() -> Vec<Asked> {
        std::mem::take(&mut *ASKED.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn count(change: impl FnOnce(&mut (u32, u32))) {
        // Held while Java is told, so that the last word is the right one.
        let mut films = FILMS.lock().unwrap_or_else(|p| p.into_inner());
        change(&mut films);
        let state = match *films {
            (_, 1..) => 2,
            (1.., 0) => 1,
            (0, 0) => 0,
        };
        if TOLD.swap(state, Ordering::AcqRel) != state {
            tell(state);
        }
    }

    extern "system" fn wished(
        _env: *mut std::ffi::c_void,
        _class: *mut std::ffi::c_void,
        what: jni::sys::jint,
        at: jni::sys::jlong,
    ) {
        let asked = match what {
            1 | 2 => {
                println!(
                    "Android wants the film to {}",
                    if what == 2 { "go on" } else { "pause" }
                );
                WISH.store(what as u32, Ordering::Release);
                return;
            }
            3 => Asked::Stop,
            4 => Asked::Next,
            5 => Asked::Previous,
            6 => Asked::Forward,
            7 => Asked::Back,
            8 => Asked::Seek(at as f64 / 1000.),
            9 => return AWAY.store(true, Ordering::Release),
            10 => {
                // (Before the film asks for it.)
                crate::video_layer_android::expect_surface();
                return AWAY.store(false, Ordering::Release);
            }
            _ => return,
        };
        ASKED
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push(asked);
        if let Some(ctx) = LINK_WAKE.get() {
            ctx.request_repaint();
        }
    }

    fn tell(state: u32) {
        static LINKED: AtomicBool = AtomicBool::new(false);
        let told = with_activity(|env, activity| {
            let class = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloPlayback")?;
            if !LINKED.swap(true, Ordering::AcqRel) {
                // SAFETY: a static native method's function, `(IJ)V`: the JNIEnv, the class, an int
                // and a long, and nothing back; it lives as long as the library.
                unsafe {
                    let wish = jni::NativeMethod::from_raw_parts(
                        jni_str!("wish"),
                        jni_str!("(IJ)V"),
                        wished as *mut std::ffi::c_void,
                    );
                    env.register_native_methods(&class, &[wish])?;
                }
            }
            env.call_static_method(
                &class,
                jni_str!("film"),
                jni_sig!("(Landroid/app/Activity;I)V"),
                &[activity.into(), (state as i32).into()],
            )?;
            Ok(())
        });
        if let Err(e) = told {
            eprintln!("Android was not told of the film: {e:#}");
        }
    }

    fn about(title: &str, now: About) {
        let (line, next) = BESIDE.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let told = with_activity(|env, activity| {
            let class = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloPlayback")?;
            let title = env.new_string(title)?;
            let line = env.new_string(line)?;
            env.call_static_method(
                &class,
                jni_str!("about"),
                jni_sig!("(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;JJZFZ)V"),
                &[
                    activity.into(),
                    (&title).into(),
                    (&line).into(),
                    ((now.at * 1000.) as i64).into(),
                    ((now.length * 1000.) as i64).into(),
                    now.plays.into(),
                    (now.speed as f32).into(),
                    next.into(),
                ],
            )?;
            Ok(())
        });
        if let Err(e) = told {
            eprintln!("Android was not told where the film is: {e:#}");
        }
    }
}

/// Toggle Android sticky immersive fullscreen (hides status/navigation bars; restores normal
/// edge-to-edge system bars on exit).
pub fn set_immersive(on: bool) {
    INSETS_EPOCH.fetch_add(1, Ordering::Relaxed);
    let _ = with_activity(|env, activity| {
        let cls = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloAccount")?;
        env.call_static_method(
            &cls,
            jni_str!("setImmersive"),
            jni_sig!("(Landroid/app/Activity;Z)V"),
            &[activity.into(), on.into()],
        )?;
        Ok(())
    });
}

/// Whether this Android device supports Picture-in-Picture (cached once per process).
pub fn pip_supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        with_activity(|env, activity| {
            let cls = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloAccount")?;
            env.call_static_method(
                &cls,
                jni_str!("isPipSupported"),
                jni_sig!("(Landroid/app/Activity;)Z"),
                &[activity.into()],
            )?
            .z()
        })
        .unwrap_or(false)
    })
}

/// Says something in a line of the system's own, and waits until it was there to be read: Veylo is
/// about to end, and before Android 11 the line would go with it.
pub fn toast(text: &str) {
    let said = with_activity(|env, activity| {
        let cls = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloActivity")?;
        let text = env.new_string(text)?;
        env.call_static_method(
            &cls,
            jni_str!("toast"),
            jni_sig!("(Landroid/app/Activity;Ljava/lang/String;)V"),
            &[activity.into(), (&text).into()],
        )?;
        Ok(())
    });
    if said.is_ok() {
        std::thread::sleep(std::time::Duration::from_millis(3500));
    }
}

/// Request Picture-in-Picture mode for the activity with the video's aspect ratio `num:den`.
pub fn enter_pip(num: i32, den: i32) -> bool {
    with_activity(|env, activity| {
        let cls = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloAccount")?;
        env.call_static_method(
            &cls,
            jni_str!("enterPip"),
            jni_sig!("(Landroid/app/Activity;II)Z"),
            &[activity.into(), num.into(), den.into()],
        )?
        .z()
    })
    .unwrap_or(false)
}

/// Keep Android 12+ auto-enter PiP parameters synced with playback state.
pub fn update_pip(playing: bool, num: i32, den: i32) {
    let _ = with_activity(|env, activity| {
        let cls = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloAccount")?;
        env.call_static_method(
            &cls,
            jni_str!("updatePip"),
            jni_sig!("(Landroid/app/Activity;ZII)V"),
            &[activity.into(), playing.into(), num.into(), den.into()],
        )?;
        Ok(())
    });
}

/// Whether the activity is currently displayed inside a Picture-in-Picture window.
pub fn is_in_pip() -> bool {
    with_activity(|env, activity| {
        env.call_method(
            activity,
            jni_str!("isInPictureInPictureMode"),
            jni_sig!("()Z"),
            &[],
        )?
        .z()
    })
    .unwrap_or(false)
}

/// The network in use is paid by what comes over it: mobile data, or a Wi-Fi said to be so.
pub fn is_metered() -> bool {
    with_activity(|env, activity| {
        let service = env.new_string("connectivity")?;
        let manager = env
            .call_method(
                activity,
                jni_str!("getSystemService"),
                jni_sig!("(Ljava/lang/String;)Ljava/lang/Object;"),
                &[(&service).into()],
            )?
            .l()?;
        env.call_method(
            &manager,
            jni_str!("isActiveNetworkMetered"),
            jni_sig!("()Z"),
            &[],
        )?
        .z()
    })
    .unwrap_or(false)
}

/// Send Veylo to the background, as Android's own Back does at the bottom of an app's
/// history (the remote's Back on the television's Home).
pub fn move_to_back() {
    let _ = with_activity(|env, activity| {
        env.call_method(
            activity,
            jni_str!("moveTaskToBack"),
            jni_sig!("(Z)Z"),
            &[true.into()],
        )?
        .z()
    });
}

/// Start Android's native Google account sheet (`dev.veylo.nativeapp.VeyloAccount`, backed by
/// platform CredentialManager on Android 14+). The answer is polled via `account_result()`.
pub fn google_id_token(web_client: &str) -> Result<()> {
    with_activity(|env, activity| {
        let cls = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloAccount")?;
        let jclient = env.new_string(web_client)?;
        env.call_static_method(
            &cls,
            jni_str!("signInWithGoogle"),
            jni_sig!("(Landroid/app/Activity;Ljava/lang/String;)V"),
            &[activity.into(), (&jclient).into()],
        )?;
        Ok(())
    })
}
/// Take the pending result from `VeyloAccount` (`token:...`, `cancel:`, `fallback:...`, `error:...`).
pub fn account_result() -> Option<String> {
    with_activity(|env, activity| {
        let cls = load_app_class(env, activity, "dev.veylo.nativeapp.VeyloAccount")?;
        let obj = env
            .call_static_method(
                &cls,
                jni_str!("take"),
                jni_sig!("()Ljava/lang/String;"),
                &[],
            )?
            .l()?;
        if obj.is_null() {
            return Ok(None);
        }
        let jstr = env.cast_local::<jni::objects::JString>(obj)?;
        Ok(Some(jstr.try_to_string(env)?))
    })
    .ok()
    .flatten()
}
/// The model's copies of other versions go, also when nothing needs the model now: a set that is
/// already full of them cannot take an update.
pub fn remove_old_models() {
    if let Ok(root) = files_dir() {
        crate::picks_ai::remove_other_folders(&root, &crate::picks_ai::folder_name());
    }
}
pub fn picks_ai_paths() -> Result<(PathBuf, PathBuf)> {
    #[cfg(target_arch = "aarch64")]
    let runtime = include_bytes!("../picks-ai/android-arm64/libonnxruntime.so").as_slice();
    #[cfg(target_arch = "arm")]
    let runtime = include_bytes!("../picks-ai/android-armv7/libonnxruntime.so").as_slice();
    #[cfg(not(any(target_arch = "aarch64", target_arch = "arm")))]
    let runtime = include_bytes!("../picks-ai/android-x86_64/libonnxruntime.so").as_slice();
    let files = [
        (
            "model.onnx",
            include_bytes!("../picks-ai/model/model.onnx").as_slice(),
        ),
        (
            "tokenizer.json",
            include_bytes!("../picks-ai/model/tokenizer.json").as_slice(),
        ),
        ("libonnxruntime.so", runtime),
    ];
    let name = crate::picks_ai::folder_name();
    let dir = crate::picks_ai::unpack_files(&files_dir()?, &name, &files)?;
    Ok((dir.clone(), dir.join("libonnxruntime.so")))
}
