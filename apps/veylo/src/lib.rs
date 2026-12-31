//! Native Veylo: the egui shell, the data modules and the bridge to `veylo-player`.

// `tr!` and `word!`, in every module: the interface's text in English and Italian (`lang.rs`).
#[macro_use]
extern crate veylo_lang;

mod addons;
mod awake;
mod backend;
mod brain;
mod engine;
mod gist;
/// The shared look: tokens, glass controls, focus and motion (also for the player).
pub(crate) mod glass;
// The open path uses the core of it; prewarming, audio outputs, subtitle fetches and source
// fallback are wired in by the screens that need them.
/// Which renderer (gl or wgpu) draws the window and the video; `VEYLO_RENDERER`.
#[cfg_attr(feature = "webos", allow(dead_code))]
mod gpu;
#[cfg(windows)]
mod gpu_windows;
#[cfg(target_os = "macos")]
mod links_macos;
mod picks_metadata;
mod picks_rules;
/// `VEYLO_PICTURE_TEST`: the CI colour-bar check of what the renderer drew.
#[cfg_attr(feature = "webos", allow(dead_code))]
mod picture_test;
mod playback;
mod player;
mod player_log;
mod presenter;
mod shell;
mod tracks;
mod updater;
/// The video layer under the interface (direct-to-display output): geometry and pacing.
mod video_layer;
#[cfg(target_os = "android")]
mod video_layer_android;
/// The screen the app shows on, as far as the platform tells: Android asks its display for its HDR
/// formats (`Display.getHdrCapabilities`) and the device for Dolby Vision decoders
/// (`video_layer_android.rs`); elsewhere nothing is known and HDR is tone-mapped.
mod display {
    pub struct Screen {
        /// The display shows Dolby Vision and a decoder for it exists.
        pub dolby_vision: bool,
        /// A picture in HDR leaves as it is.
        pub hdr: bool,
    }
    pub fn screen() -> Option<Screen> {
        #[cfg(target_os = "android")]
        return crate::video_layer_android::screen();
        #[cfg(feature = "webos")]
        return crate::webos::has_video_window().then(|| {
            let panel = crate::webos::set::panel();
            Screen {
                dolby_vision: panel.dolby_vision,
                hdr: panel.hdr,
            }
        });
        #[cfg(any(windows, target_os = "macos"))]
        return crate::presenter::VideoPresenter::shows_hdr().map(|hdr| Screen {
            dolby_vision: false,
            hdr,
        });
        #[cfg(not(any(target_os = "android", feature = "webos", windows, target_os = "macos")))]
        None
    }
    pub fn summary(_: Option<Screen>) -> (String, String) {
        #[cfg(target_os = "android")]
        if let Some(summary) = crate::video_layer_android::summary() {
            return summary;
        }
        // Windows and macOS: the video layer under the UI knows the display.
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(s) = crate::presenter::VideoPresenter::display_summary() {
            return s;
        }
        #[cfg(feature = "webos")]
        if crate::webos::has_video_window() {
            return (
                "Dolby Vision, HDR10, HLG".into(),
                tr!("The television shows the picture itself.").into(),
            );
        }
        (
            "SDR".into(),
            tr!("HDR is tone-mapped for this surface.").into(),
        )
    }
}
/// Lower-case hex of `bytes` (digests, cache keys).
pub(crate) fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}
/// Whether pages open in a browser on this device: a television has none, or a poor one.
fn browser_here() -> bool {
    !cfg!(feature = "webos") && !is_tv()
}
/// Open an https page in the system browser (Android: an ACTION_VIEW intent); whether one took it.
/// (`App::open_page` shows it for a phone to open where there is none.)
fn open_external(url: &str) -> bool {
    if !url.starts_with("https://") {
        return false;
    }
    #[cfg(target_os = "android")]
    return android::open_url(url).is_ok();
    #[cfg(feature = "webos")]
    return false;
    #[cfg(not(any(target_os = "android", feature = "webos")))]
    system::open(url).is_ok()
}
/// What a `stremio://` or `veylo://` link opened Veylo for, once: from the command line on Windows
/// and Linux (the installers register `veylo-dx.exe "%1"` and `veylo %u`; while Veylo runs,
/// `instance.rs` hands the second start's over), from the activity's intent on Android (also
/// while running). See `addons::parse_deep_link` for what is taken.
fn take_launch_link() -> Option<addons::Link> {
    // A test link (`veylo://debug-play`, test builds only) is kept for the player instead.
    #[cfg(target_os = "android")]
    return android::launch_link()
        .filter(|raw| !video_layer_android::keep_debug_play(raw))
        .and_then(|raw| addons::parse_deep_link(&raw));
    #[cfg(not(target_os = "android"))]
    return LAUNCH_LINK.lock().ok().and_then(|mut l| l.take());
}
#[cfg(not(target_os = "android"))]
static LAUNCH_LINK: std::sync::Mutex<Option<addons::Link>> = std::sync::Mutex::new(None);
// Wave 1A: Google sign-in and account sync.
mod account;
#[cfg(target_os = "android")]
mod android;
mod app;
mod art;
mod atlas;
mod icons;
mod insets;
#[cfg(any(windows, target_os = "linux"))]
mod instance;
mod kept;
mod lang;
mod light;
mod probe;
mod reward;
mod roll;
mod secrets;
mod system;
mod touch;
/// LG televisions: the window, the remote and the event loop.
#[cfg(feature = "webos")]
mod webos;
mod wheel;
/// In-app trailers: YouTube clips resolved to streams the native player opens.
mod youtube;
pub fn run() {
    // (A file's name may be in no encoding text can hold; the flags and links are plain text.)
    let args: Vec<_> = std::env::args_os().collect();
    let args: Vec<_> = args
        .iter()
        .map(|a| a.to_str().unwrap_or_default())
        .collect();
    // A Windows release build has no console of its own: the command-line flags print to the
    // terminal that started them (a redirected or piped output works without this).
    #[cfg(windows)]
    if args.iter().skip(1).any(|a| a.starts_with("--")) {
        attach_parent_console();
    }
    if args.iter().skip(1).any(|a| *a == "--version") {
        println!("{}", env!("CARGO_PKG_VERSION"));
        return;
    }
    veylo_player::pool::settle_the_allocator();
    // Before anything asks for the data folder.
    #[cfg(feature = "webos")]
    webos::prepare();
    // The script that put this copy in place waits to hear that it is up (`updater::shown`).
    #[cfg(not(target_os = "android"))]
    if let Some(at) = args.iter().position(|a| *a == "--updated") {
        if let Some(told) = std::env::args_os().nth(at + 1) {
            updater::started_by_update(std::path::Path::new(&told));
        }
    }
    // Frame-timing profile of one stream. The source arrives on stdin so it
    // never shows up in the process list; errors stay generic because they can
    // carry the source or its credentials.
    if args.iter().skip(1).any(|a| *a == "--profile-stream") {
        if probe::profile_stream().is_err() {
            eprintln!("Stream profile failed");
            std::process::exit(1)
        }
        return;
    }
    if args.contains(&"--self-test") {
        if let Err(e) = probe::run(args.contains(&"--require-hardware")) {
            eprintln!("{e}");
            std::process::exit(1)
        }
        return;
    }
    // CI's end-to-end update check against a local fake release (see `updater::update_now`).
    #[cfg(not(target_os = "android"))]
    if args.iter().skip(1).any(|a| *a == "--update-now") {
        if backend::init().is_err() {
            println!("update: failed Could not open the Veylo store");
            std::process::exit(1);
        }
        std::process::exit(updater::update_now());
    }
    #[cfg(any(windows, target_os = "linux"))]
    {
        let raw = args.iter().skip(1).map(|a| (*a).to_owned());
        // Handed on by the start before this one (see `start_over_with`), and nobody else's.
        let kept = std::env::var(LINK_KEPT).ok();
        std::env::remove_var(LINK_KEPT);
        let mut links = kept.into_iter().chain(raw);
        let link = links.find_map(|raw| Some((addons::parse_deep_link(&raw)?, raw)));
        #[cfg(target_os = "linux")]
        if let Some((_, raw)) = &link {
            if args.iter().any(|a| a == raw) {
                start_over_with(raw);
            }
        }
        let dir = backend::data_dir();
        let request = match &link {
            Some((_, raw)) => instance::Request::Link(raw.clone()),
            None => second_start(),
        };
        let _ = std::fs::create_dir_all(&dir);
        // Before the slower parts of starting, for the second click of a double click.
        if !instance::first(&dir, &request) {
            // (It works, and another one is open already.)
            updater::shown();
            return;
        }
        if let Some((link, _)) = link {
            keep_launch_link(link);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let kept = std::env::var(LINK_KEPT).ok();
        std::env::remove_var(LINK_KEPT);
        if let Some(link) = kept.and_then(|raw| addons::parse_deep_link(&raw)) {
            keep_launch_link(link);
        }
        links_macos::listen();
    }
    #[cfg(eframe)]
    launch(Default::default());
    #[cfg(not(eframe))]
    launch();
}
#[cfg(not(target_os = "android"))]
fn keep_launch_link(link: addons::Link) {
    if let Ok(mut slot) = LAUNCH_LINK.lock() {
        *slot = Some(link);
    }
}
/// Where [`start_over_with`] and [`start_anew`] leave the link.
#[cfg(not(target_os = "android"))]
const LINK_KEPT: &str = "VEYLO_LINK";
/// Starts Veylo anew in this one's place, with a link or a file to open: the graphics device it
/// drew with is gone, and no window can be opened again in this process.
#[cfg(not(any(target_os = "android", feature = "webos")))]
pub(crate) fn start_anew(link: Option<String>, file: Option<std::path::PathBuf>) {
    /// So often in a row already.
    const TIMES: &str = "VEYLO_ANEW";
    /// One that ran for so long is no failure of the last attempt.
    const RAN: std::time::Duration = std::time::Duration::from_secs(300);
    let times = std::env::var(TIMES)
        .ok()
        .and_then(|t| t.parse::<u32>().ok());
    let times = times
        .filter(|_| gpu::started().elapsed() < RAN)
        .unwrap_or(0);
    if times < 2 {
        if let Ok(exe) = std::env::current_exe() {
            let mut next = std::process::Command::new(exe);
            next.env(TIMES, (times + 1).to_string()).args(file);
            if let Some(link) = link {
                next.env(LINK_KEPT, link);
            }
            if next.spawn().is_ok() {
                updater::shown();
                std::process::exit(0);
            }
        }
    }
    start_failed(
        tr!("The graphics driver stopped working. Start Veylo again; should it happen more often, install the latest driver."),
        None,
    );
}
/// An add-on's link can carry a key, and every user of a computer can read what a program was
/// started with for as long as it runs: Veylo starts over without it and finds it in its
/// environment, which is this user's alone. Returns when that did not work.
#[cfg(target_os = "linux")]
fn start_over_with(link: &str) {
    use std::os::unix::process::CommandExt;
    if let Ok(exe) = std::env::current_exe() {
        let _ = std::process::Command::new(exe).env(LINK_KEPT, link).exec();
    }
}
/// What this start would open, for the copy already running to open instead.
#[cfg(any(windows, target_os = "linux"))]
fn second_start() -> instance::Request {
    // The first argument, as `App::new` reads it; the other copy has its own working directory.
    match std::env::args_os().nth(1).map(std::path::PathBuf::from) {
        Some(file) if file.is_file() => {
            std::path::absolute(file).map_or(instance::Request::Show, instance::Request::File)
        }
        _ => instance::Request::Show,
    }
}
#[cfg(windows)]
fn attach_parent_console() {
    use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
    // SAFETY: plain Win32 call; failing (no parent console) leaves output where it was.
    let _ = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) };
}
/// `VEYLO_PROFILE`: the profile lines on stderr. An Android app gets no environment, so there
/// `adb shell setprop debug.veylo.profile 1` (before the app starts) turns them on.
fn profile_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        #[cfg(target_os = "android")]
        if android::property(c"debug.veylo.profile").is_some_and(|v| v.trim() == "1") {
            return true;
        }
        std::env::var_os("VEYLO_PROFILE").is_some()
    })
}
/// The remote's Play/Pause (and Play) key.
pub(crate) const MEDIA_PLAY: egui::Key = egui::Key::MediaPlayPause;
/// The remote's Menu key (Android's KEYCODE_MENU, mapped by the vendored egui-winit: see
/// `vendor/egui-winit/VEYLO-PATCH.md`; a keyboard's context-menu key on a desktop).
pub(crate) const MENU_KEY: egui::Key = egui::Key::Menu;
/// Whether to lay the app out for a television and its remote (`VEYLO_TV` forces it anywhere).
fn is_tv() -> bool {
    #[cfg(test)]
    if TEST_TV.get() {
        return true;
    }
    static FORCED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let forced = *FORCED.get_or_init(|| std::env::var_os("VEYLO_TV").is_some());
    // Android asks the activity once and keeps the answer (android.rs).
    #[cfg(target_os = "android")]
    return forced || android::is_tv();
    #[cfg(not(target_os = "android"))]
    return forced || cfg!(all(feature = "webos", not(test)));
}
#[cfg(test)]
thread_local! {
    /// The test on this thread runs as a television.
    pub(crate) static TEST_TV: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// What every start begins with. False: there is nothing to start.
fn ready() -> bool {
    player_log::listen();
    if backend::init().is_err() {
        eprintln!("Could not open the Veylo store");
        start_failed(tr!("Veylo could not open its data folder."), None);
        return false;
    }
    true
}
/// Veylo's own picture, for its window.
#[cfg(not(feature = "webos"))]
fn icon() -> Option<veylo_player::pictures::Picture> {
    let icon = include_bytes!("../../../branding/veylo-icon.png");
    veylo_player::pictures::read(icon, |size, _| size)
}
/// Why there is no window.
#[cfg(not(feature = "webos"))]
fn no_window() -> &'static str {
    tr!(
        "Veylo could not open its window: this computer's graphics driver could not start \
         the graphics Veylo draws with. Installing the latest graphics driver from the \
         maker of the graphics card (Intel, AMD or NVIDIA) usually fixes this."
    )
}
#[cfg(not(eframe))]
fn launch() {
    if !ready() {
        return;
    }
    let create: veylo_window::Create<'_> = Box::new(|cc| {
        gpu::on_gl(&cc.egui_ctx);
        // (Letters that the app's own typefaces lack are the system's.)
        let others = egui_system_font_provider::SystemFontProvider::new();
        cc.egui_ctx.add_font_provider(std::sync::Arc::new(others));
        let presenter = presenter::VideoPresenter::init(cc);
        Ok(picture_test::wrap(app::App::new(cc, presenter)))
    });
    #[cfg(feature = "webos")]
    if let Err(e) = webos::run(create) {
        start_failed(tr!("Veylo could not open its window."), Some(&e));
    }
    #[cfg(not(feature = "webos"))]
    {
        let icon = icon().map(|icon| veylo_window::Icon {
            wide: icon.wide as u32,
            high: icon.high as u32,
            points: icon.with_four().bytes,
        });
        let look = veylo_window::Look {
            title: "Veylo".into(),
            // The Wayland app id and X11 class: install.sh's desktop file says StartupWMClass=veylo.
            id: "veylo".into(),
            size: SIZE,
            least: LEAST,
            icon,
        };
        gpu::started();
        match veylo_window::run(&look, create) {
            Ok(()) => picture_test::exit_if_done(),
            Err(veylo_window::Failed::None(why)) => {
                eprintln!("Could not create the native GPU window");
                start_failed(no_window(), Some(&why));
            }
            // (The app has seen to it already. Or: logged out, or the desktop fell over, and there is nobody to
            // say anything to.)
            Err(veylo_window::Failed::Lost(why) | veylo_window::Failed::Gone(why)) => {
                eprintln!("veylo: {why}");
                // (Nobody starts it anew there.)
                #[cfg(target_os = "android")]
                message_box(tr!("The graphics driver stopped working. Start Veylo again; should it happen more often, install the latest driver."));
            }
        }
    }
}
/// How large the window is when it opens, and the least it can be, in points.
#[cfg(not(feature = "webos"))]
const SIZE: [f32; 2] = [1280., 820.];
#[cfg(not(feature = "webos"))]
const LEAST: [f32; 2] = [320., 400.];
#[cfg(eframe)]
fn launch(mut opts: eframe::NativeOptions) {
    if !ready() {
        return;
    }
    opts.viewport = egui::ViewportBuilder::default()
        .with_title("Veylo")
        .with_app_id("veylo")
        .with_inner_size(SIZE)
        .with_min_inner_size(LEAST);
    if let Some(icon) = icon() {
        opts.viewport = opts.viewport.with_icon(egui::IconData {
            width: icon.wide as u32,
            height: icon.high as u32,
            rgba: icon.with_four().bytes,
        });
    }
    // The starting point only: gpu::run_native picks the renderer for this platform
    // (VEYLO_RENDERER overrides it) and falls back to the other one when the first cannot start.
    opts.renderer = eframe::Renderer::Glow;
    if let Err(e) = gpu::run_native(
        "Veylo",
        opts,
        Box::new(|cc| {
            // On eframe's GL context or its wgpu device, whichever renderer runs (`gpu.rs`).
            let presenter = presenter::VideoPresenter::init(cc);
            if gpu::reopens() {
                return Ok(Box::new(gpu::Nothing));
            }
            Ok(picture_test::wrap(app::App::new(cc, presenter)))
        }),
    ) {
        eprintln!("Could not create the native GPU window");
        start_failed(no_window(), Some(&e.to_string()));
    }
}
/// Veylo cannot start: say why on stderr (and logcat), and where whoever started it from an icon sees
/// it; then exit with status 2. `VEYLO_NO_DIALOG` leaves the second out (CI checks).
fn start_failed(why: &str, detail: Option<&str>) {
    // The detail is the toolkit's error, redacted all the same.
    let detail = detail.map(backend::redact_diagnostic);
    eprintln!("{why}");
    if let Some(d) = &detail {
        eprintln!("Details: {d}");
    }
    #[cfg(target_os = "android")]
    android::log(&format!("{why} {}", detail.as_deref().unwrap_or_default()));
    if std::env::var_os("VEYLO_NO_DIALOG").is_none() {
        let text = match &detail {
            Some(d) if cfg!(windows) => format!("{why}\n\nDetails: {d}"),
            _ => why.to_owned(),
        };
        message_box(&text);
    }
    #[cfg(feature = "webos")]
    webos::leave(2);
    #[cfg(not(any(target_os = "android", feature = "webos")))]
    std::process::exit(2);
}
/// A desktop notification: with no window of its own Veylo has nothing better, and every desktop has
/// the command. In a terminal the words are there already.
#[cfg(all(target_os = "linux", not(feature = "webos")))]
fn message_box(text: &str) {
    use std::io::IsTerminal;
    if !std::io::stderr().is_terminal() {
        let _ = std::process::Command::new("notify-send")
            .args([
                "--app-name=Veylo",
                "--icon=veylo",
                "--urgency=critical",
                "--",
            ])
            .args(["Veylo", text])
            .status();
    }
}
#[cfg(target_os = "macos")]
fn message_box(text: &str) {
    use std::io::IsTerminal;
    if !std::io::stderr().is_terminal() {
        // (The words are an argument of the script's, not a part of it.)
        let _ = std::process::Command::new("/usr/bin/osascript")
            .args(["-e", "on run said"])
            .args([
                "-e",
                "display alert \"Veylo\" message (item 1 of said) as critical",
            ])
            .args(["-e", "end run", text])
            .stdout(std::process::Stdio::null())
            .status();
    }
}
#[cfg(feature = "webos")]
fn message_box(text: &str) {
    webos::luna::toast(text);
}
#[cfg(target_os = "android")]
fn message_box(text: &str) {
    android::toast(text);
}
#[cfg(windows)]
fn message_box(text: &str) {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let (text, title) = (wide(text), wide("Veylo"));
    // SAFETY: both strings are NUL-terminated UTF-16 that outlive the call; no owner window.
    unsafe {
        MessageBoxW(
            None,
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// One frame of a headless egui for the tests; the frame's texture changes, which no renderer
/// takes here, are let go (egui asserts that every change is handled).
#[cfg(test)]
pub(crate) fn run_headless(
    ctx: &egui::Context,
    input: egui::RawInput,
    ui: impl FnMut(&mut egui::Ui),
) -> egui::FullOutput {
    let mut out = ctx.run_ui(input, ui);
    out.textures_delta.clear();
    out
}

#[cfg(test)]
pub(crate) fn init_test_backend() -> std::path::PathBuf {
    static INIT: std::sync::OnceLock<(Option<veylo_base::temp::Folder>, std::path::PathBuf)> =
        std::sync::OnceLock::new();
    INIT.get_or_init(|| {
        let temp = if std::env::var_os("VEYLO_DX_DATA").is_none() {
            let dir = veylo_base::temp::folder().expect("tempdir for isolated test store");
            std::env::set_var("VEYLO_DX_DATA", dir.path());
            Some(dir)
        } else {
            None
        };
        let _ = backend::init();
        (temp, backend::backend_data_dir())
    })
    .1
    .clone()
}
