//! The way in from `NativeActivity`, private storage, and what is asked of Android besides the window, which is
//! `crates/window`'s. There is no interface of Java's: all is asked from here through Android's own classes, and what
//! it calls is answered here (`crates/base`, java). Of our own there are four small classes without a word of what to
//! do (android/java): the activity, what the keyboard on the screen writes into, the buttons of headphones, and a door
//! for everything else.
use std::{
    ffi::c_void,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex, OnceLock, PoisonError,
    },
};
use veylo_base::error::{Context, Result};
use veylo_base::java::{self, on_main, sdk, Java, Object, Value};
use veylo_window::android as window;

pub mod account;
pub mod codecs;
pub mod files;
pub mod film;
pub mod screen;
pub mod surface;
pub mod update;

static FILES: OnceLock<PathBuf> = OnceLock::new();
/// Bumped whenever the system's bars are hidden or shown, or the window says that what the system draws over it
/// changed (the keyboard, the bars, the camera's side): cached window insets are asked again.
static INSETS_EPOCH: AtomicU64 = AtomicU64::new(0);
/// Where Android begins (the manifest's `android.app.func_name`).
///
/// # Safety
/// Called by `NativeActivity` alone, on its main thread, with its own pointers.
#[no_mangle]
#[allow(non_snake_case)]
pub unsafe extern "C" fn Veylo_onCreate(activity: *mut c_void, saved: *mut c_void, _size: usize) {
    let hears = window::Hears {
        seen: |is| {
            if is {
                film::back();
            } else {
                film::left();
            }
            update::seen(is);
        },
        intent: keep_link,
        result: files::came,
        covered: || {
            covered();
            wake();
        },
        // Memory that is free but kept goes back to the system. (The main thread does not wait for it.)
        trim: || {
            let thread = std::thread::Builder::new().name("veylo-trim".into());
            let _ = thread.spawn(veylo_player::pool::trim_process_memory);
        },
        // The progress and the settings that still wait. (Downloads under way go on at the next start, and an update
        // that was handed on does not need Veylo any more.)
        ends: || crate::backend::save_before_the_end(std::time::Duration::from_secs(2)),
    };
    // Before anything else can fail: whatever is said reaches logcat.
    route_stdio_to_logcat();
    // SAFETY: what the caller says.
    unsafe { window::begin(activity, saved, main, hears) };
    if let Err(why) = java::with(film::register) {
        eprintln!("The buttons of headphones reach nobody: {why:#}");
    }
}
/// Whether the frame that begins is the last one before Veylo leaves a television's screen: the
/// pictures of its pages, up to 40 MB of a set that has little for anybody, go with it.
pub fn leaves() -> bool {
    window::is_leaving()
}

/// On a thread of its own.
fn main() {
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
            prio: std::ffi::c_int,
            tag: *const std::ffi::c_char,
            text: *const std::ffi::c_char,
        ) -> std::ffi::c_int;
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
        let Ok((reader, writer)) = std::io::pipe() else {
            return;
        };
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
        // (Without a reader the write end is dropped, never left to fill up.)
        if spawned.is_ok() {
            let writer = writer.into();
            veylo_base::unix::stand_in(&writer, 1);
            veylo_base::unix::stand_in(&writer, 2);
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
pub(crate) use veylo_base::unix::property;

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
        // `Configuration.UI_MODE_TYPE_TELEVISION`
        let mode = "android/app/UiModeManager.getCurrentModeType()I";
        let mode = java.call(java.service("uimode")?, mode, &[])?;
        Ok(mode.int() == 4 || has(java, "android.software.leanback")?)
    });
    match asked {
        Ok(tv) => *TV.get_or_init(|| tv || characteristics),
        Err(_) => characteristics,
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// What several of these ask for

fn has(java: Java<'_>, feature: &str) -> Result<bool> {
    let has = "android/content/pm/PackageManager.hasSystemFeature(Ljava/lang/String;)Z";
    Ok(java
        .call(packages(java)?, has, &[java.text(feature)?.into()])?
        .truth())
}
fn packages(java: Java<'_>) -> Result<Object<'_>> {
    let all = "android/content/Context.getPackageManager()Landroid/content/pm/PackageManager;";
    let all = java.call(java.activity()?, all, &[])?;
    all.object().context("no packages")
}
/// What Android calls Veylo.
fn package(java: Java<'_>) -> Result<String> {
    let name = "android/content/Context.getPackageName()Ljava/lang/String;";
    let name = java.call(java.activity()?, name, &[])?;
    java.read_value(name).context("no name")
}
/// What is there for as long as the process, whatever becomes of the activity.
fn whole_app(java: Java<'_>) -> Result<Object<'_>> {
    let app = "android/content/Context.getApplicationContext()Landroid/content/Context;";
    let app = java.call(java.activity()?, app, &[])?;
    app.object().context("no app")
}
fn window_of(java: Java<'_>) -> Result<Object<'_>> {
    let window = "android/app/Activity.getWindow()Landroid/view/Window;";
    let window = java.call(java.activity()?, window, &[])?;
    window.object().context("no window")
}
/// `Uri`
fn address<'a>(java: Java<'a>, address: &str) -> Result<Object<'a>> {
    let parse = "android/net/Uri.parse(Ljava/lang/String;)Landroid/net/Uri;";
    let address = java.call_static(parse, &[java.text(address)?.into()])?;
    address.object().context("no address")
}
fn open(java: Java<'_>, context: Object<'_>, intent: Object<'_>) -> Result<()> {
    let start = "android/content/Context.startActivity(Landroid/content/Intent;)V";
    java.call(context, start, &[intent.into()]).map(|_| ())
}

// ---------------------------------------------------------------------------------------------------------------------
// Links, and what else wakes the interface

/// The latest link that opened Veylo or reached it, until somebody asks for it.
static LINK: Mutex<Option<String>> = Mutex::new(None);
/// Longer ones are no add-on links.
const LONGEST: usize = 8192;
/// The address in an intent.
const DATA: &str = "android/content/Intent.getData()Landroid/net/Uri;";

/// Keeps the link an intent brings. (It is never logged: an add-on's address can have a key in it.)
fn keep_link(java: Java<'_>, intent: Object<'_>) -> Result<()> {
    /// Opened anew from the list of apps: it was taken when it came.
    const FROM_HISTORY: i32 = 0x0010_0000;
    let action = "android/content/Intent.getAction()Ljava/lang/String;";
    let action = java.read_value(java.call(intent, action, &[])?);
    let flags = java.call(intent, "android/content/Intent.getFlags()I", &[])?;
    if action.as_deref() != Some("android.intent.action.VIEW") || flags.int() & FROM_HISTORY != 0 {
        return Ok(());
    }
    let link = "android/content/Intent.getDataString()Ljava/lang/String;";
    let link = java.read_value(java.call(intent, link, &[])?);
    let ours = |link: &String| {
        let scheme = link.split_once(':').map(|(scheme, _)| scheme);
        link.len() <= LONGEST
            && scheme.is_some_and(|scheme| {
                scheme.eq_ignore_ascii_case("stremio") || scheme.eq_ignore_ascii_case("veylo")
            })
    };
    if let Some(link) = link.filter(ours) {
        *LINK.lock().unwrap_or_else(PoisonError::into_inner) = Some(link);
        arrived();
    }
    Ok(())
}
/// The `stremio:` or `veylo:` link that opened the app or reached it while it runs, once. Never log it. Cheap enough
/// to ask a few times a second.
pub fn launch_link() -> Option<String> {
    LINK.lock().unwrap_or_else(PoisonError::into_inner).take()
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
/// Has the interface look at what waits for it here: a link, a picked file.
fn arrived() {
    LINK_ARRIVED.store(true, Ordering::Release);
    wake();
}
fn wake() {
    if let Some(ctx) = LINK_WAKE.get() {
        ctx.request_repaint();
    }
}
/// Lets a link that reaches the running app wake the UI. An idle app draws no frames, and the
/// link is only taken on a frame (app.rs `poll_android`), so until something else moved it sat
/// unread.
pub fn wake_on_links(ctx: &egui::Context) {
    let _ = LINK_WAKE.set(ctx.clone());
}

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
    probe.sdk = sdk();
    let _ = java::with(|java| {
        probe.bars = bar_dimensions(java);
        let told = window_insets(java, probe.sdk).ok().flatten();
        (probe.reported, probe.keyboard) =
            told.map_or((None, None), |(bars, keys)| (Some(bars), keys));
        Ok(())
    });
    probe
}
/// The framework's own status and navigation bar heights, (0, 0) where unknown.
fn bar_dimensions(java: Java<'_>) -> (i32, i32) {
    let size = |name: &str| -> Result<i32> {
        let all = "android/content/Context.getResources()Landroid/content/res/Resources;";
        let all = java.call(java.activity()?, all, &[])?.object();
        let all = all.context("no resources")?;
        let words = [java.text(name)?, java.text("dimen")?, java.text("android")?];
        let id = "android/content/res/Resources.getIdentifier(Ljava/lang/String;\
                  Ljava/lang/String;Ljava/lang/String;)I";
        let id = java.call(all, id, &words.map(Value::from))?.int();
        if id == 0 {
            return Ok(0);
        }
        let size = "android/content/res/Resources.getDimensionPixelSize(I)I";
        Ok(java.call(all, size, &[id.into()])?.int())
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
    sdk: i32,
) -> Result<Option<(crate::insets::PxInsets, Option<i32>)>> {
    // `peekDecorView` never builds the view hierarchy (this is not the UI thread).
    let view = "android/view/Window.peekDecorView()Landroid/view/View;";
    let Some(view) = java.call(window_of(java)?, view, &[])?.object() else {
        return Ok(None);
    };
    let insets = "android/view/View.getRootWindowInsets()Landroid/view/WindowInsets;";
    let Some(insets) = java.call(view, insets, &[])?.object() else {
        return Ok(None);
    };
    if sdk >= 30 {
        let kind = |line| Ok::<_, veylo_base::error::Error>(java.call_static(line, &[])?.int());
        let bars = kind("30 android/view/WindowInsets$Type.systemBars()I")?
            | kind("30 android/view/WindowInsets$Type.displayCutout()I")?;
        let keyboard = kind("30 android/view/WindowInsets$Type.ime()I")?;
        let of = |kinds: i32| -> Result<Option<crate::insets::PxInsets>> {
            let of = "30 android/view/WindowInsets.getInsets(I)Landroid/graphics/Insets;";
            let Some(sides) = java.call(insets, of, &[kinds.into()])?.object() else {
                return Ok(None);
            };
            Ok(Some(crate::insets::PxInsets {
                top: java.number(sides, "29 android/graphics/Insets.top:I")?,
                bottom: java.number(sides, "29 android/graphics/Insets.bottom:I")?,
                left: java.number(sides, "29 android/graphics/Insets.left:I")?,
                right: java.number(sides, "29 android/graphics/Insets.right:I")?,
            }))
        };
        // (Nothing of a keyboard that is away.)
        let (bars, keyboard) = (of(bars)?, of(keyboard)?.map(|k| k.bottom));
        Ok(bars.map(|bars| (bars, keyboard)))
    } else {
        let edge = |line| Ok::<_, veylo_base::error::Error>(java.call(insets, line, &[])?.int());
        let bars = crate::insets::PxInsets {
            top: edge("android/view/WindowInsets.getSystemWindowInsetTop()I")?,
            // (The keyboard is in the other one while it is up.)
            bottom: edge("android/view/WindowInsets.getStableInsetBottom()I")?,
            left: edge("android/view/WindowInsets.getSystemWindowInsetLeft()I")?,
            right: edge("android/view/WindowInsets.getSystemWindowInsetRight()I")?,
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
        let intent = "android/content/Intent.<init>(Ljava/lang/String;Landroid/net/Uri;)V";
        let view = java.text("android.intent.action.VIEW")?;
        let intent = java.make(intent, &[view.into(), address(java, url)?.into()])?;
        // `Intent.FLAG_ACTIVITY_NEW_TASK`
        let add = "android/content/Intent.addFlags(I)Landroid/content/Intent;";
        java.call(intent, add, &[0x1000_0000.into()])?;
        open(java, java.activity()?, intent)
    })
    .map_err(|_| veylo_base::error!(tr!("No browser could open the page")))
}

pub use window::{copy as copy_text, paste as paste_text};

pub fn insets_epoch() -> u64 {
    INSETS_EPOCH.load(Ordering::Relaxed)
}

fn covered() {
    INSETS_EPOCH.fetch_add(1, Ordering::Relaxed);
}

/// Says something in a line of the system's own, and waits until it was there to be read: Veylo is
/// about to end, and before Android 11 the line would go with it.
pub fn toast(text: &str) {
    let text = text.to_owned();
    on_main(move || {
        let said = java::with(|java| {
            let line = "android/widget/Toast.makeText(Landroid/content/Context;\
                        Ljava/lang/CharSequence;I)Landroid/widget/Toast;";
            // `Toast.LENGTH_LONG`
            let with = [java.activity()?.into(), java.text(&text)?.into(), 1.into()];
            let line = java.call_static(line, &with)?.object();
            java.call(
                line.context("no line")?,
                "android/widget/Toast.show()V",
                &[],
            )
            .map(|_| ())
        });
        if let Err(why) = said {
            eprintln!("Nothing was said: {why:#}");
        }
    });
    std::thread::sleep(std::time::Duration::from_millis(3500));
}

/// The network in use is paid by what comes over it: mobile data, or a Wi-Fi said to be so.
pub fn is_metered() -> bool {
    java::with(|java| {
        let is = "android/net/ConnectivityManager.isActiveNetworkMetered()Z";
        Ok(java.call(java.service("connectivity")?, is, &[])?.truth())
    })
    .unwrap_or(false)
}
/// Send Veylo to the background, as Android's own Back does at the bottom of an app's
/// history (the remote's Back on the television's Home).
pub fn move_to_back() {
    let _ = java::with(|java| {
        let back = "android/app/Activity.moveTaskToBack(Z)Z";
        java.call(java.activity()?, back, &[true.into()])
            .map(|_| ())
    });
}
/// Whether somebody may look into this build: CI's test APK.
pub fn is_debuggable() -> bool {
    static IS: OnceLock<bool> = OnceLock::new();
    *IS.get_or_init(|| {
        java::with(|java| {
            let about = "android/content/Context.getApplicationInfo()\
                         Landroid/content/pm/ApplicationInfo;";
            let about = java.call(java.activity()?, about, &[])?.object();
            // `FLAG_DEBUGGABLE`
            let flags = "android/content/pm/ApplicationInfo.flags:I";
            Ok(java.number(about.context("nothing about the app")?, flags)? & 2 != 0)
        })
        .unwrap_or(false)
    })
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
