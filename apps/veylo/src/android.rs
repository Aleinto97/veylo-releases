//! The way in from `NativeActivity`, private storage, and what is asked of Java. No Java UI is
//! involved: the activity is `dev.veylo.nativeapp.VeyloActivity` (android/java), a NativeActivity that
//! also keeps the add-on link it was opened with. Also logcat, TV detection, in-app updates
//! (VeyloUpdate.java) and links. The window itself is `crates/window`'s.
use std::{
    ffi::c_void,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        OnceLock,
    },
};
use veylo_base::error::{Context, Result};
use veylo_base::java::{self, Java, Object, Value};
use veylo_window::android as window;
static FILES: OnceLock<PathBuf> = OnceLock::new();
/// Bumped whenever immersive mode changes, or the window says that what the system draws over it
/// did (the keyboard, the bars, the camera's side): cached window insets are asked again.
static INSETS_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Where Android begins (the manifest's `android.app.func_name`).
///
/// # Safety
/// Called by `NativeActivity` alone, on its main thread, with its own pointers.
#[no_mangle]
#[allow(non_snake_case)]
pub unsafe extern "C" fn Veylo_onCreate(activity: *mut c_void, _saved: *mut c_void, _size: usize) {
    // SAFETY: what the caller says.
    unsafe { window::begin(activity, main) };
}
/// Whether the frame that begins is the last one before Veylo leaves a television's screen: the
/// pictures of its pages, up to 40 MB of a set that has little for anybody, go with it.
pub fn leaves() -> bool {
    window::is_leaving()
}

/// On a thread of its own.
fn main() {
    // Before anything else can fail: stdout/stderr (every `eprintln!`) and panics reach logcat.
    route_stdio_to_logcat();
    let Some(dir) = window::files() else {
        log("Veylo can't start: Android gave it no private storage");
        return;
    };
    install_early_panic_hook(dir.join("last-panic.txt"));
    // The player's stream cache and downloaded subtitles: <files>/cache/veylo/..., the folder the
    // Flutter app used, so an update keeps using (and bounding) the same cache. Android's temp
    // dir (/data/local/tmp) is not writable by apps and HOME is unset.
    veylo_player::io::set_cache_root(dir.join("cache"));
    let _ = FILES.set(dir);
    log(concat!("Veylo ", env!("CARGO_PKG_VERSION"), " starting"));
    window::draw_when_left(is_tv());
    crate::launch();
}
/// The activity has been handed over (what is asked of Java can work).
pub(crate) fn activity_ready() -> bool {
    java::is_there()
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
pub fn is_tv() -> bool {
    static TV: OnceLock<bool> = OnceLock::new();
    if let Some(tv) = TV.get() {
        return *tv;
    }
    let characteristics = property(c"ro.build.characteristics")
        .is_some_and(|v| v.split(',').any(|c| c.trim() == "tv"));
    let asked = java::with(|java| {
        // Configuration.UI_MODE_TYPE_TELEVISION
        let mode = java.call(java.service("uimode")?, c"getCurrentModeType", c"()I", &[])?;
        let kinds = c"()Landroid/content/pm/PackageManager;";
        let has = java.call(java.activity()?, c"getPackageManager", kinds, &[])?;
        let leanback = java.text("android.software.leanback")?;
        let has = java.call(
            has.object().context("no packages")?,
            c"hasSystemFeature",
            c"(Ljava/lang/String;)Z",
            &[leanback.into()],
        )?;
        Ok(mode.int() == 4 || has.truth())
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
    java::with(|java| {
        let class = java.own_class(UPDATE)?;
        let kinds = c"(Landroid/app/Activity;Ljava/lang/String;)Ljava/lang/String;";
        let with = [
            java.activity()?.into(),
            java.text(&apk.to_string_lossy())?.into(),
        ];
        let status = java.call_static(class, c"install", kinds, &with)?;
        java.read_value(status)
            .context("no status of the installer")
    })
    .map_err(|_| veylo_base::error!(tr!("Couldn't start Android's installer")))
}

/// Whether Android puts an update in without asking anybody.
pub fn updates_quietly() -> bool {
    let kinds = c"(Landroid/app/Activity;)Z";
    ask_class(UPDATE, c"canBeQuiet", kinds, &[], |said| said.truth()).unwrap_or(false)
}
/// Has the APK ready, so that it only takes a word once Veylo is left. (Slow, as [`install_update`].)
pub fn prepare_update(apk: &Path) -> Result<()> {
    java::with(|java| {
        let class = java.own_class(UPDATE)?;
        let kinds = c"(Landroid/app/Activity;Ljava/lang/String;)V";
        let with = [
            java.activity()?.into(),
            java.text(&apk.to_string_lossy())?.into(),
        ];
        java.call_static(class, c"prepare", kinds, &with)?;
        Ok(())
    })
    .map_err(|_| veylo_base::error!(tr!("Couldn't start Android's installer")))
}
/// A film was opened or closed.
pub fn update_minds_film(is: bool) {
    let _ = java::with(|java| {
        let class = java.own_class(UPDATE)?;
        java.call_static(class, c"hasFilm", c"(Z)V", &[is.into()])?;
        Ok(())
    });
}
const UPDATE: &str = "dev.veylo.nativeapp.VeyloUpdate";

/// How the last update ended after it was handed to Android, once; None while nothing went wrong.
/// The viewer said no (`Some(None)`), or the installer refused it, or its question could not be
/// shown: why, in plain words, never a path or URL. Poll it while an update is in progress.
pub fn update_error() -> Option<Option<String>> {
    let said = take_static_string(UPDATE, c"takeError")?;
    if said.is_empty() {
        return Some(None);
    }
    // The Java side speaks English; the installer's own words after it are in the system's.
    Some(Some(
        match said.strip_prefix("The update wasn't installed: ") {
            Some(why) => tr!("The update wasn't installed: {why}"),
            None => crate::lang::say(&said).to_owned(),
        },
    ))
}

/// The `stremio:` or `veylo:` link that opened the app or reached it while it runs, once
/// (VeyloActivity keeps the latest). None when there is none. Never log it: an add-on link can
/// carry a key. Cheap enough to poll a few times a second, e.g. on every resume.
pub fn launch_link() -> Option<String> {
    let link = take_static_string("dev.veylo.nativeapp.VeyloActivity", c"takeLink")?;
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
    let registered = java::with(|java| {
        let class = java.own_class("dev.veylo.nativeapp.VeyloActivity")?;
        // SAFETY: each is a static native method's function, `()V`: they take Java's table and
        // the class and return nothing.
        unsafe {
            java.register(
                class,
                &[
                    (c"linkArrived", c"()V", wake as *const c_void),
                    (c"saveNow", c"()V", save_now as *const c_void),
                    (c"insetsChanged", c"()V", insets_changed as *const c_void),
                    (c"giveBack", c"()V", give_back as *const c_void),
                ],
            )
        }
    });
    if let Err(e) = registered {
        eprintln!("Links reaching the running app wait for the next frame: {e:#}");
    }
}

/// VeyloActivity is being destroyed and ends the process next: write the progress and the settings
/// that still wait. On Java's main thread, so never for longer than two seconds.
extern "system" fn save_now(_env: *mut std::ffi::c_void, _class: *mut std::ffi::c_void) {
    crate::backend::save_before_the_end(std::time::Duration::from_secs(2));
}

/// Call `static String name()` on one of the app's classes, None when it returns null or fails.
pub(crate) fn take_static_string(class: &str, name: &std::ffi::CStr) -> Option<String> {
    java::with(|java| {
        let class = java.own_class(class)?;
        let said = java.call_static(class, name, c"()Ljava/lang/String;", &[])?;
        Ok(java.read_value(said))
    })
    .ok()
    .flatten()
}
/// Calls a static method of one of the app's classes that takes the activity first, and `with` after it.
fn ask_class<T>(
    class: &str,
    name: &std::ffi::CStr,
    kinds: &std::ffi::CStr,
    with: &[Value<'_>],
    what: impl FnOnce(Value<'_>) -> T,
) -> Result<T> {
    java::with(|java| {
        let class = java.own_class(class)?;
        let mut all = vec![java.activity()?.into()];
        all.extend_from_slice(with);
        Ok(what(java.call_static(class, name, kinds, &all)?))
    })
}
const ACCOUNT: &str = "dev.veylo.nativeapp.VeyloAccount";
/// NativeActivity's content rect (left, top, right, bottom in pixels; zero until known).
pub fn content_rect() -> (i32, i32, i32, i32) {
    window::content_rect().into()
}
/// Everything `insets::resolve` needs about the window. JNI failures (the decor view not
/// attached yet, a missing method on an old release) leave that part empty.
pub fn probe(window: (i32, i32), content: (i32, i32, i32, i32)) -> crate::insets::Probe {
    let mut probe = crate::insets::Probe {
        window,
        content,
        ..Default::default()
    };
    let _ = java::with(|java| {
        let version = java.class(c"android/os/Build$VERSION")?;
        probe.sdk = java.static_number(version, c"SDK_INT")?;
        let activity = java.activity()?;
        probe.bars = bar_dimensions(java, activity);
        let told = window_insets(java, activity, probe.sdk).ok().flatten();
        (probe.reported, probe.keyboard) =
            told.map_or((None, None), |(bars, keys)| (Some(bars), keys));
        Ok(())
    });
    probe
}
/// The framework's own status and navigation bar heights, (0, 0) where unknown.
fn bar_dimensions(java: Java<'_>, activity: Object<'_>) -> (i32, i32) {
    let size = |name: &str| -> Result<i32> {
        let kinds = c"()Landroid/content/res/Resources;";
        let all = java.call(activity, c"getResources", kinds, &[])?.object();
        let all = all.context("no resources")?;
        let words = [java.text(name)?, java.text("dimen")?, java.text("android")?];
        let kinds = c"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)I";
        let id = java
            .call(all, c"getIdentifier", kinds, &words.map(Value::from))?
            .int();
        if id == 0 {
            return Ok(0);
        }
        Ok(java
            .call(all, c"getDimensionPixelSize", c"(I)I", &[id.into()])?
            .int())
    };
    let status = size("status_bar_height").unwrap_or(0);
    let nav = size("navigation_bar_height").unwrap_or(0);
    (status, nav)
}
/// The decor view's root insets for the system bars and the display cutout: relative to
/// the window's own frame, so a window laid out inside the bars reports zero. With them what the
/// on-screen keyboard covers, where that is told apart (Android 11 on). `None` while the view is
/// not attached.
fn window_insets(
    java: Java<'_>,
    activity: Object<'_>,
    sdk: i32,
) -> Result<Option<(crate::insets::PxInsets, Option<i32>)>> {
    let kinds = c"()Landroid/view/Window;";
    let Some(window) = java.call(activity, c"getWindow", kinds, &[])?.object() else {
        return Ok(None);
    };
    // `peekDecorView` never builds the view hierarchy (this is not the UI thread).
    let kinds = c"()Landroid/view/View;";
    let Some(decor) = java.call(window, c"peekDecorView", kinds, &[])?.object() else {
        return Ok(None);
    };
    let kinds = c"()Landroid/view/WindowInsets;";
    let Some(insets) = java
        .call(decor, c"getRootWindowInsets", kinds, &[])?
        .object()
    else {
        return Ok(None);
    };
    if sdk >= 30 {
        let all = java.class(c"android/view/WindowInsets$Type")?;
        let ty = |name| {
            Ok::<i32, veylo_base::error::Error>(java.call_static(all, name, c"()I", &[])?.int())
        };
        let bars = ty(c"systemBars")? | ty(c"displayCutout")?;
        let keyboard = ty(c"ime")?;
        let of = |types: i32| -> Result<Option<crate::insets::PxInsets>> {
            let kinds = c"(I)Landroid/graphics/Insets;";
            let Some(sides) = java
                .call(insets, c"getInsets", kinds, &[types.into()])?
                .object()
            else {
                return Ok(None);
            };
            Ok(Some(crate::insets::PxInsets {
                top: java.number(sides, c"top")?,
                bottom: java.number(sides, c"bottom")?,
                left: java.number(sides, c"left")?,
                right: java.number(sides, c"right")?,
            }))
        };
        // (Nothing of a keyboard that is away.)
        let (bars, keyboard) = (of(bars)?, of(keyboard)?.map(|k| k.bottom));
        Ok(bars.map(|bars| (bars, keyboard)))
    } else {
        let edge =
            |name| Ok::<i32, veylo_base::error::Error>(java.call(insets, name, c"()I", &[])?.int());
        let bars = crate::insets::PxInsets {
            top: edge(c"getSystemWindowInsetTop")?,
            // (The keyboard is in the other one while it is up.)
            bottom: edge(c"getStableInsetBottom")?,
            left: edge(c"getSystemWindowInsetLeft")?,
            right: edge(c"getSystemWindowInsetRight")?,
        };
        Ok(Some((bars, None)))
    }
}
/// Opens `url` in the system browser: `Intent(ACTION_VIEW, Uri.parse(url))` in a task of its
/// own, started from the activity on the calling thread (any thread; it is attached for the call).
/// Only https addresses are sent; a Java exception (no browser) is cleared and returned as an error.
pub fn open_url(url: &str) -> Result<()> {
    veylo_base::ensure!(
        crate::account::browser_url_ok(url),
        tr!("Not a web address")
    );
    java::with(|java| {
        let kinds = c"(Ljava/lang/String;)Landroid/net/Uri;";
        let with = [java.text(url)?.into()];
        let uri = java.call_static(java.class(c"android/net/Uri")?, c"parse", kinds, &with)?;
        let view = java.text("android.intent.action.VIEW")?;
        let intent = java.make(
            java.class(c"android/content/Intent")?,
            c"(Ljava/lang/String;Landroid/net/Uri;)V",
            &[view.into(), uri],
        )?;
        // `Intent.FLAG_ACTIVITY_NEW_TASK`
        let kinds = c"(I)Landroid/content/Intent;";
        java.call(intent, c"addFlags", kinds, &[0x1000_0000.into()])?;
        let kinds = c"(Landroid/content/Intent;)V";
        java.call(java.activity()?, c"startActivity", kinds, &[intent.into()])?;
        Ok(())
    })
    .map_err(|_| veylo_base::error!(tr!("No browser could open the page")))
}

/// Writes a file into Downloads, where the viewer finds it. Where it is there.
pub fn save_to_downloads(name: &str, kind: &str, data: &[u8]) -> Result<String> {
    let place = java::with(|java| {
        let class = java.own_class("dev.veylo.nativeapp.VeyloFiles")?;
        let kinds =
            c"(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;[B)Ljava/lang/String;";
        let with = [
            java.activity()?,
            java.text(name)?,
            java.text(kind)?,
            java.bytes(data)?,
        ];
        let with = with.map(Value::from);
        let place = java.call_static(class, c"saveToDownloads", kinds, &with)?;
        Ok(java.read_value(place))
    })?;
    place.context(tr!("Couldn't write the file"))
}
/// Opens Android's file picker; false where there is none. What was picked comes as
/// [`picked_file`].
pub fn pick_file() -> bool {
    let files = "dev.veylo.nativeapp.VeyloFiles";
    ask_class(files, c"pick", c"(Landroid/app/Activity;)Z", &[], |said| {
        said.truth()
    })
    .unwrap_or(false)
}
/// Veylo's copy of the file picked last, once.
pub fn picked_file() -> Option<PathBuf> {
    take_static_string("dev.veylo.nativeapp.VeyloFiles", c"takePicked").map(Into::into)
}

pub use window::{copy as copy_text, paste as paste_text};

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

    const PLAYBACK: &str = "dev.veylo.nativeapp.VeyloPlayback";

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
                speed: if plays && !s.buffering { s.speed } else { 0. },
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

    extern "system" fn wished(_table: *mut c_void, _class: *mut c_void, what: i32, at: i64) {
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
        ASKED.lock().unwrap_or_else(|p| p.into_inner()).push(asked);
        if let Some(ctx) = LINK_WAKE.get() {
            ctx.request_repaint();
        }
    }

    fn tell(state: u32) {
        static LINKED: AtomicBool = AtomicBool::new(false);
        let told = java::with(|java| {
            let class = java.own_class(PLAYBACK)?;
            if !LINKED.swap(true, Ordering::AcqRel) {
                // SAFETY: a static native method's function, `(IJ)V`: Java's table, the class, an int
                // and a long, and nothing back; it lives as long as the library.
                unsafe { java.register(class, &[(c"wish", c"(IJ)V", wished as *const c_void)])? };
            }
            let with = [java.activity()?.into(), (state as i32).into()];
            java.call_static(class, c"film", c"(Landroid/app/Activity;I)V", &with)?;
            Ok(())
        });
        if let Err(e) = told {
            eprintln!("Android was not told of the film: {e:#}");
        }
    }

    fn about(title: &str, now: About) {
        let (line, next) = BESIDE.lock().unwrap_or_else(|p| p.into_inner()).clone();
        let told = java::with(|java| {
            let class = java.own_class(PLAYBACK)?;
            let with = [
                java.activity()?.into(),
                java.text(title)?.into(),
                java.text(&line)?.into(),
                ((now.at * 1000.) as i64).into(),
                ((now.length * 1000.) as i64).into(),
                now.plays.into(),
                (now.speed as f32).into(),
                next.into(),
            ];
            let kinds = c"(Landroid/app/Activity;Ljava/lang/String;Ljava/lang/String;JJZFZ)V";
            java.call_static(class, c"about", kinds, &with)?;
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
    let kinds = c"(Landroid/app/Activity;Z)V";
    let _ = ask_class(ACCOUNT, c"setImmersive", kinds, &[on.into()], |_| ());
}

/// Whether this Android device supports Picture-in-Picture (cached once per process).
pub fn pip_supported() -> bool {
    static SUPPORTED: OnceLock<bool> = OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        let kinds = c"(Landroid/app/Activity;)Z";
        ask_class(ACCOUNT, c"isPipSupported", kinds, &[], |said| said.truth()).unwrap_or(false)
    })
}

/// Says something in a line of the system's own, and waits until it was there to be read: Veylo is
/// about to end, and before Android 11 the line would go with it.
pub fn toast(text: &str) {
    let said = java::with(|java| {
        let class = java.own_class("dev.veylo.nativeapp.VeyloActivity")?;
        let kinds = c"(Landroid/app/Activity;Ljava/lang/String;)V";
        let with = [java.activity()?.into(), java.text(text)?.into()];
        java.call_static(class, c"toast", kinds, &with).map(|_| ())
    });
    if said.is_ok() {
        std::thread::sleep(std::time::Duration::from_millis(3500));
    }
}

/// Request Picture-in-Picture mode for the activity with the video's aspect ratio `num:den`.
pub fn enter_pip(num: i32, den: i32) -> bool {
    let kinds = c"(Landroid/app/Activity;II)Z";
    let shape = [num.into(), den.into()];
    ask_class(ACCOUNT, c"enterPip", kinds, &shape, |said| said.truth()).unwrap_or(false)
}

/// Keep Android 12+ auto-enter PiP parameters synced with playback state.
pub fn update_pip(playing: bool, num: i32, den: i32) {
    let kinds = c"(Landroid/app/Activity;ZII)V";
    let now = [playing.into(), num.into(), den.into()];
    let _ = ask_class(ACCOUNT, c"updatePip", kinds, &now, |_| ());
}

/// Whether the activity is currently displayed inside a Picture-in-Picture window.
pub fn is_in_pip() -> bool {
    java::with(|java| {
        let is_small = java.call(java.activity()?, c"isInPictureInPictureMode", c"()Z", &[])?;
        Ok(is_small.truth())
    })
    .unwrap_or(false)
}

/// The network in use is paid by what comes over it: mobile data, or a Wi-Fi said to be so.
pub fn is_metered() -> bool {
    java::with(|java| {
        let network = java.service("connectivity")?;
        Ok(java
            .call(network, c"isActiveNetworkMetered", c"()Z", &[])?
            .truth())
    })
    .unwrap_or(false)
}
/// Send Veylo to the background, as Android's own Back does at the bottom of an app's
/// history (the remote's Back on the television's Home).
pub fn move_to_back() {
    let _ = java::with(|java| {
        java.call(java.activity()?, c"moveTaskToBack", c"(Z)Z", &[true.into()])
            .map(|_| ())
    });
}

/// Start Android's native Google account sheet (`dev.veylo.nativeapp.VeyloAccount`, backed by
/// platform CredentialManager on Android 14+). The answer is polled via `account_result()`.
pub fn google_id_token(web_client: &str) -> Result<()> {
    java::with(|java| {
        let class = java.own_class(ACCOUNT)?;
        let kinds = c"(Landroid/app/Activity;Ljava/lang/String;)V";
        let with = [java.activity()?.into(), java.text(web_client)?.into()];
        java.call_static(class, c"signInWithGoogle", kinds, &with)
            .map(|_| ())
    })
}
/// Take the pending result from `VeyloAccount` (`token:...`, `cancel:`, `fallback:...`, `error:...`).
pub fn account_result() -> Option<String> {
    take_static_string(ACCOUNT, c"take")
}
/// The model that versions until 0.26 unpacked here, 60 to 70 MB: nothing reads it any more, and a
/// set that is full cannot take an update.
pub fn remove_old_models() {
    let Ok(root) = files_dir() else { return };
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().starts_with("picks-ai-") {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}
