//! LG televisions (webOS): the window, the remote and the event loop.
//!
//! winit speaks a Wayland shell webOS does not have, so eframe cannot open a window there. The
//! television's own SDL2 can, and knows the rest too: the Magic Remote, the on-screen keyboard and
//! the hole in the window behind which the video plays. It is opened at run time; the app itself is
//! the same `eframe::App` as everywhere, driven from here.
//!
//! On a computer with SDL2 the same loop runs in a plain window (feature `webos`), without the
//! television's video layer.

pub mod awake;
pub mod luna;
pub mod set;

use egui_glow::glow::{self, HasContext};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};
use veylo_player::hwdec::starfish;

// ---------------------------------------------------------------------------
// SDL2, as far as it is needed

const INIT_VIDEO: u32 = 0x20;
const WINDOW_FULLSCREEN: u32 = 0x1;
const WINDOW_OPENGL: u32 = 0x2;
const WINDOW_SHOWN: u32 = 0x4;
const WINDOW_RESIZABLE: u32 = 0x20;
const GL_ALPHA_SIZE: c_int = 3;
const GL_DOUBLEBUFFER: c_int = 5;
const GL_CONTEXT_MAJOR: c_int = 17;
const GL_CONTEXT_MINOR: c_int = 18;
const GL_CONTEXT_PROFILE: c_int = 21;
const GL_PROFILE_ES: c_int = 4;

/// The kinds of event, and the window's own.
mod kind {
    pub const QUIT: u32 = 0x100;
    pub const APP_TERMINATING: u32 = 0x101;
    pub const APP_ENTERS_BACKGROUND: u32 = 0x103;
    pub const APP_IN_BACKGROUND: u32 = 0x104;
    pub const APP_IN_FOREGROUND: u32 = 0x106;
    pub const WINDOW: u32 = 0x200;
    pub const KEY_DOWN: u32 = 0x300;
    pub const KEY_UP: u32 = 0x301;
    pub const TEXT_INPUT: u32 = 0x303;
    pub const MOUSE_MOTION: u32 = 0x400;
    pub const MOUSE_DOWN: u32 = 0x401;
    pub const MOUSE_UP: u32 = 0x402;
    pub const MOUSE_WHEEL: u32 = 0x403;

    pub const SHOWN: u8 = 1;
    pub const HIDDEN: u8 = 2;
    pub const MINIMIZED: u8 = 7;
    pub const MAXIMIZED: u8 = 8;
    pub const RESTORED: u8 = 9;
    pub const LEAVE: u8 = 11;
    pub const FOCUS_GAINED: u8 = 12;
    pub const FOCUS_LOST: u8 = 13;
}

/// `SDL_Event`: 56 bytes, read by offset ([`Seen::read`]).
#[repr(C, align(8))]
struct RawEvent([u8; 64]);

#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Rect {
    x: c_int,
    y: c_int,
    w: c_int,
    h: c_int,
}

/// What the loop does with an event.
#[derive(Debug, Clone, PartialEq)]
enum Seen {
    Quit,
    Background,
    Foreground,
    Focus(bool),
    PointerGone,
    Key {
        down: bool,
        repeat: bool,
        scancode: i32,
        modifiers: u16,
    },
    Text(String),
    Pointer(f32, f32),
    Button {
        down: bool,
        button: u8,
        x: f32,
        y: f32,
    },
    Wheel(f32, f32),
    Nothing,
}

impl Seen {
    fn read(e: &RawEvent) -> Self {
        let b = &e.0;
        let word = |at: usize| u32::from_ne_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
        let int = |at: usize| word(at) as i32;
        match word(0) {
            kind::QUIT | kind::APP_TERMINATING => Self::Quit,
            kind::APP_ENTERS_BACKGROUND | kind::APP_IN_BACKGROUND => Self::Background,
            kind::APP_IN_FOREGROUND => Self::Foreground,
            kind::WINDOW => match b[12] {
                kind::HIDDEN | kind::MINIMIZED => Self::Background,
                kind::SHOWN | kind::MAXIMIZED | kind::RESTORED => Self::Foreground,
                kind::FOCUS_GAINED => Self::Focus(true),
                kind::FOCUS_LOST => Self::Focus(false),
                kind::LEAVE => Self::PointerGone,
                _ => Self::Nothing,
            },
            // LG's keyboard and text events name the device first, as the mouse's do: all that
            // follows is four bytes further than in SDL's own headers.
            k @ (kind::KEY_DOWN | kind::KEY_UP) => Self::Key {
                down: k == kind::KEY_DOWN,
                repeat: b[17] != 0,
                scancode: int(20),
                modifiers: u16::from_ne_bytes([b[28], b[29]]),
            },
            kind::TEXT_INPUT => {
                let text = &b[16..48];
                let end = text.iter().position(|c| *c == 0).unwrap_or(text.len());
                Self::Text(String::from_utf8_lossy(&text[..end]).into_owned())
            }
            kind::MOUSE_MOTION => Self::Pointer(int(20) as f32, int(24) as f32),
            k @ (kind::MOUSE_DOWN | kind::MOUSE_UP) => Self::Button {
                down: k == kind::MOUSE_DOWN,
                button: b[16],
                x: int(20) as f32,
                y: int(24) as f32,
            },
            kind::MOUSE_WHEEL => Self::Wheel(int(16) as f32, int(20) as f32),
            _ => Self::Nothing,
        }
    }
}

macro_rules! sdl {
    ($($field:ident: $symbol:literal fn($($arg:ty),*) $(-> $ret:ty)?;)*
     @optional $($ofield:ident: $osymbol:literal fn($($oarg:ty),*) $(-> $oret:ty)?;)*) => {
        /// The entry points used, and the library that has them.
        struct Sdl {
            $($field: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            $($ofield: Option<unsafe extern "C" fn($($oarg),*) $(-> $oret)?>,)*
            _lib: libloading::Library,
        }
        impl Sdl {
            fn load() -> Result<Self, String> {
                // SAFETY: the system's SDL2; every symbol has its header's signature.
                unsafe {
                    let lib = libloading::Library::new("libSDL2-2.0.so.0")
                        .map_err(|e| e.to_string())?;
                    Ok(Self {
                        $($field: *lib.get(concat!($symbol, "\0").as_bytes())
                            .map_err(|e| e.to_string())?,)*
                        $($ofield: lib.get(concat!($osymbol, "\0").as_bytes()).ok().map(|s| *s),)*
                        _lib: lib,
                    })
                }
            }
        }
    };
}

sdl! {
    set_hint: "SDL_SetHint" fn(*const c_char, *const c_char) -> c_int;
    init: "SDL_Init" fn(u32) -> c_int;
    quit: "SDL_Quit" fn();
    error: "SDL_GetError" fn() -> *const c_char;
    gl_attribute: "SDL_GL_SetAttribute" fn(c_int, c_int) -> c_int;
    create_window: "SDL_CreateWindow"
        fn(*const c_char, c_int, c_int, c_int, c_int, u32) -> *mut c_void;
    destroy_window: "SDL_DestroyWindow" fn(*mut c_void);
    create_context: "SDL_GL_CreateContext" fn(*mut c_void) -> *mut c_void;
    delete_context: "SDL_GL_DeleteContext" fn(*mut c_void);
    swap_interval: "SDL_GL_SetSwapInterval" fn(c_int) -> c_int;
    swap: "SDL_GL_SwapWindow" fn(*mut c_void);
    proc_address: "SDL_GL_GetProcAddress" fn(*const c_char) -> *mut c_void;
    drawable_size: "SDL_GL_GetDrawableSize" fn(*mut c_void, *mut c_int, *mut c_int);
    window_size: "SDL_GetWindowSize" fn(*mut c_void, *mut c_int, *mut c_int);
    poll: "SDL_PollEvent" fn(*mut RawEvent) -> c_int;
    start_text: "SDL_StartTextInput" fn();
    stop_text: "SDL_StopTextInput" fn();
    @optional
    create_exported: "SDL_webOSCreateExportedWindow" fn(c_int) -> *const c_char;
    set_exported: "SDL_webOSSetExportedWindow" fn(*const c_char, *const Rect, *const Rect) -> c_int;
    destroy_exported: "SDL_webOSDestroyExportedWindow" fn(*const c_char);
}

impl Sdl {
    fn failed(&self, what: &str) -> String {
        // SAFETY: SDL_GetError returns a NUL-terminated string of its own.
        let why = unsafe { CStr::from_ptr((self.error)()) }.to_string_lossy();
        format!("{what}: {why}")
    }

    fn hint(&self, name: &CStr, value: &CStr) {
        // SAFETY: both are NUL-terminated and copied.
        unsafe { (self.set_hint)(name.as_ptr(), value.as_ptr()) };
    }
}

// ---------------------------------------------------------------------------
// The video's place in the window

/// The exported window: the video plays in it, under the interface's own.
struct VideoWindow {
    sdl: Arc<Sdl>,
    id: CString,
    placed: Option<(Rect, Rect)>,
}
// SAFETY: SDL's own calls are made on the interface thread alone (`place` is called while a frame
// is built); the mutex around it is for the borrow checker.
unsafe impl Send for VideoWindow {}

static VIDEO: Mutex<Option<VideoWindow>> = Mutex::new(None);
static HAS_VIDEO: AtomicBool = AtomicBool::new(false);
static AWAY: AtomicBool = AtomicBool::new(false);

/// The app is off the screen (another app, Home): nothing is drawn, the film is held.
pub fn away() -> bool {
    AWAY.load(Ordering::Relaxed)
}

/// Whether the television's video layer is there (not on a computer).
pub fn has_video_window() -> bool {
    HAS_VIDEO.load(Ordering::Relaxed)
}

/// The part of a `source` that shows, and where in a `screen`, for a picture placed at `at`
/// (left, top, width, height, possibly beyond the screen).
fn clipped(source: (u32, u32), at: [i32; 4], screen: (i32, i32)) -> Option<(Rect, Rect)> {
    let [x, y, w, h] = at;
    if w <= 0 || h <= 0 || source.0 == 0 || source.1 == 0 {
        return None;
    }
    let (left, top) = (x.max(0), y.max(0));
    let (right, bottom) = ((x + w).min(screen.0), (y + h).min(screen.1));
    if right <= left || bottom <= top {
        return None;
    }
    let along = |px: i32, of: i32, src: u32| {
        (f64::from(px) * f64::from(src) / f64::from(of)).round() as c_int
    };
    let from = Rect {
        x: along(left - x, w, source.0),
        y: along(top - y, h, source.1),
        w: along(right - left, w, source.0).max(1),
        h: along(bottom - top, h, source.1).max(1),
    };
    let to = Rect {
        x: left,
        y: top,
        w: right - left,
        h: bottom - top,
    };
    Some((from, to))
}

/// Puts a picture of `source` pixels at `at` on a `screen`. Interface thread only.
pub fn place(source: (u32, u32), at: [i32; 4], screen: (i32, i32)) {
    let mut video = VIDEO.lock().unwrap_or_else(|p| p.into_inner());
    let Some(video) = video.as_mut() else { return };
    let Some(rects) = clipped(source, at, screen) else {
        return;
    };
    if video.placed == Some(rects) {
        return;
    }
    if let Some(set) = video.sdl.set_exported {
        // SAFETY: the id is the exported window's; SDL reads both rectangles during the call.
        let ok = unsafe { set(video.id.as_ptr(), &rects.0, &rects.1) };
        log_line(&format!(
            "video window: {:?} of the picture at {:?}, ok={ok}",
            rects.0, rects.1
        ));
    }
    video.placed = Some(rects);
}

/// A new pipeline shows on the window: it has to be told its place again.
pub fn forget_place() {
    if let Some(v) = VIDEO.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        v.placed = None;
    }
}

fn open_video_window(sdl: &Arc<Sdl>) {
    let Some(create) = sdl.create_exported else {
        return;
    };
    // SAFETY: a plain call after the window exists; type 0 is video. The string is SDL's.
    let id = unsafe {
        let id = create(0);
        if id.is_null() {
            log_line("no window for the video");
            return;
        }
        CStr::from_ptr(id).to_owned()
    };
    log_line(&format!("video window {id:?}"));
    starfish::set_host(starfish::Host {
        app_id: std::env::var("APPID").unwrap_or_else(|_| APP_ID.into()),
        window_id: id.to_string_lossy().into_owned(),
    });
    *VIDEO.lock().unwrap_or_else(|p| p.into_inner()) = Some(VideoWindow {
        sdl: Arc::clone(sdl),
        id,
        placed: None,
    });
    HAS_VIDEO.store(true, Ordering::Relaxed);
}

/// The app's id in `webos/appinfo.json`.
const APP_ID: &str = "dev.veylo.tv";

/// One line on stderr, which the television's build writes to a file of its own.
fn log_line(text: &str) {
    eprintln!("veylo: webos: {text}");
}

// ---------------------------------------------------------------------------
// Keys

/// The key a scancode of the television's SDL stands for: the standard ones, and LG's own from 480.
fn key(scancode: i32) -> Option<egui::Key> {
    use egui::Key as K;
    const LETTERS: [K; 26] = [
        K::A,
        K::B,
        K::C,
        K::D,
        K::E,
        K::F,
        K::G,
        K::H,
        K::I,
        K::J,
        K::K,
        K::L,
        K::M,
        K::N,
        K::O,
        K::P,
        K::Q,
        K::R,
        K::S,
        K::T,
        K::U,
        K::V,
        K::W,
        K::X,
        K::Y,
        K::Z,
    ];
    const DIGITS: [K; 10] = [
        K::Num1,
        K::Num2,
        K::Num3,
        K::Num4,
        K::Num5,
        K::Num6,
        K::Num7,
        K::Num8,
        K::Num9,
        K::Num0,
    ];
    Some(match scancode {
        4..=29 => LETTERS[(scancode - 4) as usize],
        30..=39 => DIGITS[(scancode - 30) as usize],
        // Enter, the keypad's and Select: the remote's OK, which LG also has codes of its own for.
        40 | 88 | 119 | 388 | 389 => K::Enter,
        41 => K::Escape,
        42 => K::Backspace,
        43 => K::Tab,
        44 => K::Space,
        74 => K::Home,
        75 => K::PageUp,
        76 => K::Delete,
        77 => K::End,
        78 => K::PageDown,
        79 => K::ArrowRight,
        80 => K::ArrowLeft,
        81 => K::ArrowDown,
        82 => K::ArrowUp,
        // The keyboard's menu key.
        101 | 118 => K::Menu,
        // Next, previous; stop; play and pause, with the remote's own two.
        258 => K::MediaTrackNext,
        259 => K::MediaTrackPrevious,
        260 | 120 => K::MediaStop,
        261 | 450 | 72 => K::MediaPlayPause,
        // Fast forward and rewind move as the arrows do.
        286 | 451 => K::ArrowRight,
        285 | 452 => K::ArrowLeft,
        // The remote's channel rocker and Back; the browser's Back key.
        480 => K::PageUp,
        481 => K::PageDown,
        482 | 270 => K::BrowserBack,
        // The yellow and blue keys open the menu a held OK does.
        488 | 489 => K::Menu,
        _ => return None,
    })
}

fn modifiers(bits: u16) -> egui::Modifiers {
    let ctrl = bits & 0x00c0 != 0;
    egui::Modifiers {
        alt: bits & 0x0300 != 0,
        ctrl,
        shift: bits & 0x0003 != 0,
        mac_cmd: false,
        command: ctrl,
    }
}

// ---------------------------------------------------------------------------
// When to draw

/// When the next frame is due, told from any thread.
#[derive(Default)]
struct Due {
    at: Mutex<Option<Instant>>,
    changed: Condvar,
}

impl Due {
    fn after(&self, delay: Duration) {
        let Some(at) = Instant::now().checked_add(delay) else {
            return;
        };
        let mut due = self.at.lock().unwrap_or_else(|p| p.into_inner());
        if due.is_none_or(|d| at < d) {
            *due = Some(at);
            self.changed.notify_one();
        }
    }

    /// Whether a frame is due; it is taken then, and what asks from now on is for the next one.
    fn take(&self) -> bool {
        let mut due = self.at.lock().unwrap_or_else(|p| p.into_inner());
        let now = due.is_some_and(|d| d <= Instant::now());
        if now {
            *due = None;
        }
        now
    }

    /// Waits for the next frame's time, at most `limit` (events are only seen by asking).
    fn wait(&self, limit: Duration) {
        let due = self.at.lock().unwrap_or_else(|p| p.into_inner());
        let left = due.map_or(limit, |d| {
            d.saturating_duration_since(Instant::now()).min(limit)
        });
        if !left.is_zero() {
            let _ = self.changed.wait_timeout(due, left);
        }
    }
}

/// How often events are looked for while nothing is drawn.
const EVENTS_EVERY: Duration = Duration::from_millis(8);
const EVENTS_EVERY_AWAY: Duration = Duration::from_millis(100);

// ---------------------------------------------------------------------------
// The loop

/// Where the app keeps what must survive: its own folder can be replaced by an update.
pub fn prepare() {
    // The set's own name service was seen stuck for minutes after a restart.
    veylo_http::ask_the_router_too();
    if !cfg!(target_abi = "eabi") {
        return;
    }
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let dirs = (home.clone(), std::env::current_exe().ok());
    let writable = |dir: &Path| {
        std::fs::create_dir_all(dir).is_ok() && {
            let probe = dir.join(".veylo-write");
            let ok = std::fs::write(&probe, b"").is_ok();
            let _ = std::fs::remove_file(probe);
            ok
        }
    };
    let app = dirs.1.as_deref().and_then(Path::parent);
    let own = app.map(|a| a.join("data"));
    let folders: Vec<PathBuf> = [
        home.map(|h| h.join(".veylo")),
        Some("/media/developer/temp/.veylo".into()),
        own.clone(),
    ]
    .into_iter()
    .flatten()
    .collect();
    // (When its library was written last, where there is one.)
    let used = |dir: &Path| {
        let store = std::fs::metadata(dir.join("veylo-dx/core.sqlite3")).ok()?;
        store.modified().ok()
    };
    let Some(mut data) = data_folder(&folders, writable, used) else {
        return;
    };
    if own.as_ref() == Some(&data) && used(&data).is_some() {
        // An update takes this one away: what is in it moves, where that is possible.
        let better = folders.iter().find(|d| **d != data && writable(d));
        if let Some(better) = better {
            if std::fs::rename(data.join("veylo-dx"), better.join("veylo-dx")).is_ok() {
                data = better.clone();
            }
        }
    }
    log_to(&data.join("veylo.log"));
    log_line(&format!("Veylo {}", env!("CARGO_PKG_VERSION")));
    log_line(&format!(
        "data in {}, home and program {dirs:?}",
        data.display()
    ));
    if std::env::var_os("VEYLO_DX_DATA").is_none() {
        std::env::set_var("VEYLO_DX_DATA", data.join("veylo-dx"));
    }
    let cache = data.join("cache");
    if std::fs::create_dir_all(&cache).is_ok() {
        // `tempfile` and everything that asks for a temporary folder.
        std::env::set_var("TMPDIR", &cache);
        veylo_player::io::set_cache_root(cache);
    }
}

/// Where Veylo keeps its things: where they are already (the folder `used` last), else the first one
/// that can be written to. A set's rights change with its firmware, and the library must not.
fn data_folder(
    folders: &[PathBuf],
    writable: impl Fn(&Path) -> bool,
    used: impl Fn(&Path) -> Option<std::time::SystemTime>,
) -> Option<PathBuf> {
    let with_data = folders.iter().filter(|d| used(d).is_some() && writable(d));
    let newest = with_data.max_by_key(|d| used(d));
    newest
        .or_else(|| folders.iter().find(|d| writable(d)))
        .cloned()
}

/// webOS gives an app no terminal: what it prints goes to a file, the last run's kept beside it.
fn log_to(path: &std::path::Path) {
    let _ = std::fs::rename(path, path.with_extension("old.log"));
    let Ok(c_path) = CString::new(path.as_os_str().as_encoded_bytes()) else {
        return;
    };
    // SAFETY: plain file calls on a path of our own; 1 and 2 are replaced in one step each.
    unsafe {
        let fd = libc::open(
            c_path.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
            // The group is the television's developer login, which reads it over ssh.
            0o640,
        );
        if fd >= 0 {
            libc::dup2(fd, 1);
            libc::dup2(fd, 2);
            libc::close(fd);
        }
    }
    log::set_max_level(if cfg!(feature = "webos-dev") {
        log::LevelFilter::Trace
    } else {
        log::LevelFilter::Info
    });
    let _ = log::set_logger(&Stderr);
}

/// When the log began: its lines carry the seconds since.
static STARTED: OnceLock<Instant> = OnceLock::new();

/// The player's own notes, redacted, beside the app's.
struct Stderr;
impl log::Log for Stderr {
    fn enabled(&self, m: &log::Metadata<'_>) -> bool {
        let most = if cfg!(feature = "webos-dev") {
            log::Level::Trace
        } else {
            log::Level::Info
        };
        let own = m.target().starts_with("veylo_player::hwdec::starfish")
            || m.target().starts_with("veylo_player::io");
        (m.level() <= log::Level::Info || (own && m.level() <= most))
            && m.target().starts_with("veylo_player")
    }
    fn log(&self, record: &log::Record<'_>) {
        if self.enabled(record.metadata()) {
            let text = record.args().to_string();
            eprintln!(
                "{:9.3} player: {}",
                STARTED.get_or_init(Instant::now).elapsed().as_secs_f64(),
                crate::backend::redact_diagnostic(&text)
            );
        }
    }
    fn flush(&self) {}
}

/// The window, its GL context and what closes them again.
struct Window {
    sdl: Arc<Sdl>,
    window: *mut c_void,
    context: *mut c_void,
}

impl Drop for Window {
    fn drop(&mut self) {
        let video = VIDEO.lock().unwrap_or_else(|p| p.into_inner()).take();
        HAS_VIDEO.store(false, Ordering::Relaxed);
        // SAFETY: each was made by SDL and goes once, in the reverse order.
        unsafe {
            if let (Some(v), Some(destroy)) = (video, self.sdl.destroy_exported) {
                destroy(v.id.as_ptr());
            }
            if !self.context.is_null() {
                (self.sdl.delete_context)(self.context);
            }
            if !self.window.is_null() {
                (self.sdl.destroy_window)(self.window);
            }
            (self.sdl.quit)();
        }
    }
}

impl Window {
    fn open() -> Result<Self, String> {
        let sdl = Arc::new(Sdl::load()?);
        // Back and Exit reach the app instead of closing it; the pointer hides when it rests.
        sdl.hint(c"SDL_WEBOS_ACCESS_POLICY_KEYS_BACK", c"true");
        sdl.hint(c"SDL_WEBOS_CURSOR_SLEEP_TIME", c"4000");
        // The pointer must not also arrive as a finger.
        sdl.hint(c"SDL_TOUCH_MOUSE_EVENTS", c"0");
        // SAFETY: SDL's documented start; checked.
        if unsafe { (sdl.init)(INIT_VIDEO) } != 0 {
            return Err(sdl.failed("SDL_Init"));
        }
        let mut this = Self {
            sdl,
            window: std::ptr::null_mut(),
            context: std::ptr::null_mut(),
        };
        let mut why = String::new();
        // OpenGL ES 3 where there is one: the player's picture shaders are better there.
        for (major, minor) in [(3, 1), (3, 0), (2, 0)] {
            match this.try_open(major, minor) {
                Ok(()) => return Ok(this),
                Err(e) => why = e,
            }
        }
        Err(why)
    }

    fn try_open(&mut self, major: c_int, minor: c_int) -> Result<(), String> {
        let sdl = Arc::clone(&self.sdl);
        let on_tv = sdl.create_exported.is_some();
        let shape = if on_tv {
            WINDOW_FULLSCREEN
        } else {
            WINDOW_RESIZABLE
        };
        // SAFETY: SDL calls on the thread that initialised it; results are checked and owned here.
        unsafe {
            for channel in 0..=GL_ALPHA_SIZE {
                (sdl.gl_attribute)(channel, 8);
            }
            (sdl.gl_attribute)(GL_DOUBLEBUFFER, 1);
            (sdl.gl_attribute)(GL_CONTEXT_PROFILE, GL_PROFILE_ES);
            (sdl.gl_attribute)(GL_CONTEXT_MAJOR, major);
            (sdl.gl_attribute)(GL_CONTEXT_MINOR, minor);
            let window = (sdl.create_window)(
                c"Veylo".as_ptr(),
                0,
                0,
                1920,
                1080,
                WINDOW_OPENGL | WINDOW_SHOWN | shape,
            );
            if window.is_null() {
                return Err(sdl.failed("SDL_CreateWindow"));
            }
            let context = (sdl.create_context)(window);
            if context.is_null() {
                let why = sdl.failed("SDL_GL_CreateContext");
                (sdl.destroy_window)(window);
                return Err(why);
            }
            (sdl.swap_interval)(1);
            self.window = window;
            self.context = context;
        }
        Ok(())
    }

    /// The size to draw at, and the one the pointer is told in.
    fn size(&self) -> ([u32; 2], [u32; 2]) {
        let (mut w, mut h, mut lw, mut lh) = (0, 0, 0, 0);
        // SAFETY: the window is open; SDL writes four integers.
        unsafe {
            (self.sdl.drawable_size)(self.window, &mut w, &mut h);
            (self.sdl.window_size)(self.window, &mut lw, &mut lh);
        }
        let px = |v: c_int| v.max(1) as u32;
        ([px(w), px(h)], [px(lw), px(lh)])
    }
}

/// What egui is told of the next frame.
#[derive(Default)]
struct Input {
    events: Vec<egui::Event>,
    modifiers: egui::Modifiers,
    pointer: egui::Pos2,
    /// The remote's keys are in hand: its pointer rests until it goes [`WAKES`] from here.
    resting: Option<egui::Pos2>,
    /// The press under way is the lit control's, not the pointer's.
    ok: bool,
    unknown: std::collections::BTreeSet<i32>,
}

/// LG's own: its pointer came up, and went away.
const POINTER_UP: i32 = 484;
const POINTER_AWAY: i32 = 485;
/// How far (1080p pixels) the hand moves the pointer by just pressing keys.
const WAKES: f32 = 40.;

impl Input {
    /// One event's part for egui; `scale` turns the window's units into points.
    fn take(&mut self, seen: &Seen, scale: f32) {
        use egui::Event as E;
        match seen {
            Seen::Key {
                down,
                repeat,
                scancode,
                modifiers: bits,
            } => {
                let held = modifiers(*bits);
                if held != self.modifiers {
                    self.modifiers = held;
                    self.events.push(E::ModifiersChanged(held));
                }
                match *scancode {
                    POINTER_UP => {
                        self.resting = None;
                        return;
                    }
                    POINTER_AWAY => {
                        self.resting = Some(self.pointer);
                        self.events.push(E::PointerGone);
                        return;
                    }
                    _ => {}
                }
                let Some(key) = key(*scancode) else {
                    if *down && self.unknown.insert(*scancode) {
                        log_line(&format!(
                            "a key without a meaning here: scancode {scancode}"
                        ));
                    }
                    return;
                };
                if *down && self.resting.is_none() {
                    // The keys are in hand: nothing under the pointer is lit any more.
                    self.resting = Some(self.pointer);
                    self.events.push(E::PointerGone);
                }
                self.events.push(E::Key {
                    key,
                    physical_key: None,
                    pressed: *down,
                    repeat: *repeat,
                    modifiers: self.modifiers,
                });
            }
            Seen::Text(text) => {
                // Keys that also type a control character (Enter, Backspace) came as keys.
                let typed: String = text.chars().filter(|c| !c.is_control()).collect();
                if !typed.is_empty() {
                    self.events.push(E::Text(typed));
                }
            }
            Seen::Pointer(x, y) => {
                let to = egui::pos2(x * scale, y * scale);
                if self
                    .resting
                    .is_some_and(|at| at.distance(to) < WAKES * scale)
                {
                    return;
                }
                self.resting = None;
                self.pointer = to;
                self.events.push(E::PointerMoved(to));
            }
            // OK clicks as long as the pointer shows, wherever it was left: after a key it is
            // meant for what the keys lit.
            Seen::Button {
                down, button: 1, ..
            } if self.ok || (*down && self.resting.is_some()) => {
                self.ok = *down;
                self.events.push(E::Key {
                    key: egui::Key::Enter,
                    physical_key: None,
                    pressed: *down,
                    repeat: false,
                    modifiers: self.modifiers,
                });
            }
            Seen::Button { down, button, x, y } => {
                let button = match button {
                    2 => egui::PointerButton::Middle,
                    3 => egui::PointerButton::Secondary,
                    _ => egui::PointerButton::Primary,
                };
                self.pointer = egui::pos2(x * scale, y * scale);
                self.events.push(E::PointerButton {
                    pos: self.pointer,
                    button,
                    pressed: *down,
                    modifiers: self.modifiers,
                });
            }
            // The pages move by the keys, a row at a time: a notch is an arrow.
            Seen::Wheel(_, y) => {
                let key = if *y > 0. {
                    egui::Key::ArrowUp
                } else {
                    egui::Key::ArrowDown
                };
                for _ in 0..(y.abs().ceil() as usize).min(3) {
                    for pressed in [true, false] {
                        self.events.push(E::Key {
                            key,
                            physical_key: None,
                            pressed,
                            repeat: false,
                            modifiers: self.modifiers,
                        });
                    }
                }
                if self.resting.is_none() {
                    self.resting = Some(self.pointer);
                }
            }
            Seen::PointerGone => self.events.push(E::PointerGone),
            Seen::Focus(on) => self.events.push(E::WindowFocused(*on)),
            Seen::Quit | Seen::Background | Seen::Foreground | Seen::Nothing => {}
        }
    }
}

/// Opens the window and runs the app until it is left. An error means no window.
pub fn run(
    create: impl FnOnce(&eframe::CreationContext<'_>) -> Box<dyn eframe::App>,
) -> Result<(), String> {
    let window = Window::open()?;
    let sdl = Arc::clone(&window.sdl);
    // SAFETY: the context is current on this thread and outlives `gl` and all that hold it.
    let gl = Arc::new(unsafe {
        glow::Context::from_loader_function(|name| {
            CString::new(name).map_or(std::ptr::null(), |n| (sdl.proc_address)(n.as_ptr()).cast())
        })
    });
    // SAFETY: plain queries on the current context.
    let (version, renderer) = unsafe {
        (
            gl.get_parameter_string(glow::VERSION),
            gl.get_parameter_string(glow::RENDERER),
        )
    };
    let (size, logical) = window.size();
    log_line(&format!(
        "window {size:?} ({logical:?}), {version} on {renderer}"
    ));
    open_video_window(&sdl);
    set::ask();
    let mut painter =
        egui_glow::Painter::new(Arc::clone(&gl), "", None, false).map_err(|e| e.to_string())?;

    let ctx = egui::Context::default();
    ctx.add_font_provider(Arc::new(
        egui_system_font_provider::SystemFontProvider::new(),
    ));
    static DUE: OnceLock<Arc<Due>> = OnceLock::new();
    let due = Arc::clone(DUE.get_or_init(Default::default));
    let asked = Arc::clone(&due);
    ctx.set_request_repaint_callback(move |info| asked.after(info.delay));
    let mut cc = eframe::CreationContext::_new_kittest(ctx.clone());
    cc.gl = Some(Arc::clone(&gl));
    crate::gpu::on_gl(&ctx);
    let mut app = create(&cc);
    let mut frame = eframe::Frame::_new_kittest();

    let began = Instant::now();
    let mut input = Input::default();
    let mut typing = false;
    let mut focused = true;
    let mut first = true;
    due.after(Duration::ZERO);
    // One frame after the other, until Veylo is closed.
    let mut run = || 'app: loop {
        let (size, logical) = window.size();
        let mut leaving = false;
        let mut raw_event = RawEvent([0; 64]);
        // SAFETY: SDL fills in at most 56 of the 64 bytes.
        while unsafe { (sdl.poll)(&mut raw_event) } != 0 {
            let seen = Seen::read(&raw_event);
            #[cfg(feature = "webos-dev")]
            if matches!(
                seen,
                Seen::Key { .. } | Seen::Button { .. } | Seen::Wheel(..)
            ) {
                log_line(&format!("remote: {seen:?}"));
            }
            match seen {
                Seen::Quit => break 'app,
                Seen::Background if !away() => {
                    log_line("off the screen");
                    AWAY.store(true, Ordering::Relaxed);
                    leaving = true;
                }
                Seen::Foreground if away() => {
                    log_line("back on the screen");
                    AWAY.store(false, Ordering::Relaxed);
                    due.after(Duration::ZERO);
                }
                Seen::Focus(on) => focused = on,
                _ => {}
            }
            let ppp = ctx.pixels_per_point();
            input.take(&seen, size[0] as f32 / logical[0] as f32 / ppp);
            if !input.events.is_empty() {
                due.after(Duration::ZERO);
            }
        }
        #[cfg(feature = "webos-dev")]
        if dev::commands(&mut input, &ctx) {
            due.after(Duration::ZERO);
        }
        if away() && !leaving {
            input.events.clear();
            // Whatever is due: nothing is drawn. (Coming back is an event.)
            std::thread::sleep(EVENTS_EVERY_AWAY);
            continue;
        }
        if !leaving && !due.take() {
            due.wait(EVENTS_EVERY);
            continue;
        }
        let zoom = ctx.zoom_factor();
        let points = egui::vec2(size[0] as f32, size[1] as f32) / zoom;
        let mut raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, points)),
            max_texture_side: Some(painter.max_texture_side()),
            time: Some(began.elapsed().as_secs_f64()),
            events: std::mem::take(&mut input.events),
            focused,
            ..Default::default()
        };
        let viewport = raw.viewports.entry(egui::ViewportId::ROOT).or_default();
        viewport.native_pixels_per_point = Some(1.0);
        viewport.fullscreen = Some(true);
        viewport.focused = Some(focused);
        viewport.inner_rect = raw.screen_rect;
        app.raw_input_hook(&ctx, &mut raw);
        let mut out = ctx.run_ui(raw, |ui| {
            app.logic(ui.ctx(), &mut frame);
            app.ui(ui, &mut frame);
        });
        app.output_hook(&ctx, &mut out);
        let mut close = false;
        for view in out.viewport_output.values() {
            close |= view.commands.contains(&egui::ViewportCommand::Close);
            due.after(view.repaint_delay);
        }
        // The television's keyboard comes up for a text field and goes with it.
        let wants_text = out.platform_output.ime.is_some();
        if wants_text != typing {
            typing = wants_text;
            // SAFETY: plain calls on the interface thread.
            unsafe {
                if wants_text {
                    (sdl.start_text)();
                } else {
                    (sdl.stop_text)();
                }
            }
        }
        let shapes = ctx.tessellate(out.shapes, out.pixels_per_point);
        painter.clear(size, app.clear_color(&ctx.global_style().visuals));
        painter.paint_and_update_textures(
            size,
            out.pixels_per_point,
            &shapes,
            &mut out.textures_delta,
        );
        #[cfg(feature = "webos-dev")]
        dev::screenshot(&painter, size);
        if leaving {
            // Nobody sees this frame, and a hidden window's swap may never come back.
            starfish::release_for_background();
        } else {
            // SAFETY: the window and its context are this thread's.
            unsafe { (sdl.swap)(window.window) };
        }
        if std::mem::take(&mut first) {
            log_line(&format!(
                "first frame after {} ms",
                began.elapsed().as_millis()
            ));
        }
        if close {
            break;
        }
    };
    use std::panic::{catch_unwind, AssertUnwindSafe};
    let fell_over = catch_unwind(AssertUnwindSafe(&mut run)).is_err();
    log_line(if fell_over { "closing after a panic" } else { "closing" });
    // A film's pipeline is ended here and now, not half way by the end of the program.
    let _ = catch_unwind(starfish::release_for_background);
    if fell_over {
        // What is queued is written; the app itself is asked nothing any more.
        let _ = catch_unwind(|| crate::backend::save_before_the_end(Duration::from_secs(2)));
    } else {
        app.on_exit(Some(&gl));
    }
    log_line("closed");
    leave(i32::from(fell_over))
}

/// The end of the program, once all is saved: the system takes the rest back. The way out through
/// `main` takes the television's own libraries apart while threads of theirs still run (the screen
/// saver's questions come on one); what crashes then hangs on to the television's crash collector,
/// the app counts as open until the set restarts and neither starts nor updates (seen on an LG CX).
pub fn leave(status: i32) -> ! {
    // SAFETY: a plain system call.
    unsafe { libc::_exit(status) }
}

/// Test builds: `cmd` in [`DIR`](dev::DIR), one command a line, taken and removed.
///
/// `key <scancode>` presses a key, `at <x> <y>` moves the pointer there, `click` presses it,
/// `text <words>` types, `shot <name>` writes the interface (not the video) as `<name>.png`,
/// `open <file or address>` plays it.
#[cfg(feature = "webos-dev")]
mod dev {
    use super::*;

    pub const DIR: &str = "/media/developer/temp/veylo-dev";
    static SHOT: Mutex<Option<String>> = Mutex::new(None);
    static OPEN: Mutex<Option<String>> = Mutex::new(None);

    /// Whether anything came.
    pub fn commands(input: &mut Input, ctx: &egui::Context) -> bool {
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
        if last.is_some_and(|t| t.elapsed() < Duration::from_millis(50)) {
            return false;
        }
        *last = Some(Instant::now());
        let path = std::path::Path::new(DIR).join("cmd");
        let Ok(text) = std::fs::read_to_string(&path) else {
            return false;
        };
        let _ = std::fs::remove_file(&path);
        let ppp = ctx.pixels_per_point();
        for line in text.lines() {
            let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
            match word {
                "key" => {
                    for down in [true, false] {
                        let scancode = rest.trim().parse().unwrap_or(0);
                        input.take(
                            &Seen::Key {
                                down,
                                repeat: false,
                                scancode,
                                modifiers: 0,
                            },
                            1.0,
                        );
                    }
                }
                "at" => {
                    let mut n = rest.split(' ').filter_map(|v| v.parse::<f32>().ok());
                    if let (Some(x), Some(y)) = (n.next(), n.next()) {
                        input.take(&Seen::Pointer(x, y), 1.0 / ppp);
                    }
                }
                "click" => {
                    let at = input.pointer;
                    for down in [true, false] {
                        let (x, y) = (at.x, at.y);
                        input.take(
                            &Seen::Button {
                                down,
                                button: 1,
                                x,
                                y,
                            },
                            1.0,
                        );
                    }
                }
                "text" => input.take(&Seen::Text(rest.into()), 1.0),
                "shot" => *SHOT.lock().unwrap_or_else(|p| p.into_inner()) = Some(rest.into()),
                "open" => *OPEN.lock().unwrap_or_else(|p| p.into_inner()) = Some(rest.into()),
                "set" => {
                    let (k, v) = rest.split_once(' ').unwrap_or((rest, ""));
                    std::env::set_var(k, v);
                }
                _ => log_line("an unknown command"),
            }
        }
        true
    }

    /// The stream to play, once.
    pub fn take_open() -> Option<String> {
        OPEN.lock().unwrap_or_else(|p| p.into_inner()).take()
    }

    pub fn screenshot(painter: &egui_glow::Painter, size: [u32; 2]) {
        let Some(name) = SHOT.lock().unwrap_or_else(|p| p.into_inner()).take() else {
            return;
        };
        let picture = painter.read_screen_rgba(size);
        let bytes: Vec<u8> = picture.pixels().iter().flat_map(|c| c.to_array()).collect();
        let path = std::path::Path::new(DIR).join(format!("{name}.png"));
        std::thread::spawn(move || {
            let saved = image::save_buffer(
                &path,
                &bytes,
                size[0],
                size[1],
                image::ExtendedColorType::Rgba8,
            );
            log_line(&format!("shot {saved:?}"));
        });
    }
}
#[cfg(feature = "webos-dev")]
pub use dev::take_open;

#[cfg(test)]
mod tests {
    use super::*;

    fn event(kind: u32, fill: impl FnOnce(&mut [u8; 64])) -> Seen {
        let mut e = RawEvent([0; 64]);
        e.0[..4].copy_from_slice(&kind.to_ne_bytes());
        fill(&mut e.0);
        Seen::read(&e)
    }

    #[test]
    fn events_are_read_where_sdl_puts_them() {
        let pressed = event(kind::KEY_DOWN, |b| {
            b[16] = 1;
            b[17] = 1;
            // What SDL leaves between them is not cleared.
            b[18..20].copy_from_slice(&[0xe6, 0xff]);
            b[20..24].copy_from_slice(&482i32.to_ne_bytes());
            b[28] = 1;
        });
        assert_eq!(
            pressed,
            Seen::Key {
                down: true,
                repeat: true,
                scancode: 482,
                modifiers: 1
            }
        );
        let moved = event(kind::MOUSE_MOTION, |b| {
            b[20..24].copy_from_slice(&960i32.to_ne_bytes());
            b[24..28].copy_from_slice(&540i32.to_ne_bytes());
        });
        assert_eq!(moved, Seen::Pointer(960., 540.));
        let typed = event(kind::TEXT_INPUT, |b| {
            b[16..19].copy_from_slice(
                "è".as_bytes()
                    .iter()
                    .chain(&[0])
                    .copied()
                    .collect::<Vec<_>>()
                    .as_slice(),
            )
        });
        assert_eq!(typed, Seen::Text("è".into()));
        assert_eq!(
            event(kind::WINDOW, |b| b[12] = kind::HIDDEN),
            Seen::Background
        );
        assert_eq!(
            event(kind::WINDOW, |b| b[12] = kind::SHOWN),
            Seen::Foreground
        );
        assert_eq!(event(kind::QUIT, |_| {}), Seen::Quit);
    }

    /// Regression: OK clicked where the pointer had been left, not on what the arrows lit, and
    /// the hand's tremble brought the player's controls back after every Back.
    #[test]
    fn ok_is_for_what_the_keys_lit_until_the_pointer_is_moved() {
        let press = |scancode| Seen::Key {
            down: true,
            repeat: false,
            scancode,
            modifiers: 0,
        };
        let click = |down| Seen::Button {
            down,
            button: 1,
            x: 505.,
            y: 500.,
        };
        let mut input = Input::default();
        let mut said = |seen: &[Seen]| {
            seen.iter().for_each(|s| input.take(s, 1.));
            std::mem::take(&mut input.events)
        };
        let enter = |e: &egui::Event| {
            matches!(
                e,
                egui::Event::Key {
                    key: egui::Key::Enter,
                    ..
                }
            )
        };
        let clicked = |e: &egui::Event| matches!(e, egui::Event::PointerButton { .. });
        said(&[Seen::Pointer(500., 500.), press(81)]);
        let ok = said(&[Seen::Pointer(505., 500.), click(true), click(false)]);
        assert!(ok.len() == 2 && ok.iter().all(enter), "{ok:?}");
        let aimed = said(&[Seen::Pointer(600., 500.), click(true), click(false)]);
        assert!(aimed.len() == 3 && aimed[1..].iter().all(clicked));
        // The pointer going away takes what it lit with it; called back, it clicks again.
        let gone = said(&[press(POINTER_AWAY)]);
        assert_eq!(gone, [egui::Event::PointerGone]);
        let back = said(&[press(POINTER_UP), click(true), click(false)]);
        assert!(back.len() == 2 && back.iter().all(clicked));
        // The wheel goes up and down as the arrows do, and OK then is for what it lit.
        let turned = said(&[Seen::Wheel(0., -1.), click(true), click(false)]);
        assert!(matches!(
            turned[0],
            egui::Event::Key {
                key: egui::Key::ArrowDown,
                pressed: true,
                ..
            }
        ));
        assert!(turned.len() == 4 && turned[2..].iter().all(enter));
        assert_eq!(said(&[Seen::Wheel(0., 0.)]), []);
    }

    #[test]
    fn the_remote_speaks_the_apps_keys() {
        assert_eq!(key(482), Some(egui::Key::BrowserBack));
        assert_eq!(key(480), Some(egui::Key::PageUp));
        assert_eq!(key(82), Some(egui::Key::ArrowUp));
        assert_eq!(key(40), Some(egui::Key::Enter));
        assert_eq!(key(450), Some(egui::Key::MediaPlayPause));
        assert_eq!(key(72), Some(egui::Key::MediaPlayPause));
        assert_eq!(key(451), Some(egui::Key::ArrowRight));
        assert_eq!(key(29), Some(egui::Key::Z));
        assert_eq!(key(39), Some(egui::Key::Num0));
        assert_eq!(key(483), None);
    }

    #[test]
    fn the_library_is_looked_for_where_it_is() {
        let folders: Vec<PathBuf> = ["home", "temp", "app"].map(PathBuf::from).into();
        let at = |secs: u64| std::time::UNIX_EPOCH + Duration::from_secs(secs);
        let none = |_: &Path| None;
        // A new set: the first that can be written, the app's own folder last.
        let all = |_: &Path| true;
        assert_eq!(data_folder(&folders, all, none), Some("home".into()));
        let not_home = |d: &Path| d != Path::new("home");
        assert_eq!(data_folder(&folders, not_home, none), Some("temp".into()));
        assert_eq!(data_folder(&folders, |_| false, none), None);
        // The library is in the last one, and the first can be written to since the new firmware.
        let in_app = |d: &Path| (d == Path::new("app")).then(|| at(5));
        assert_eq!(data_folder(&folders, all, in_app), Some("app".into()));
        // In two: the one used last.
        let in_two = |d: &Path| match d.to_str() {
            Some("temp") => Some(at(9)),
            Some("app") => Some(at(5)),
            _ => None,
        };
        assert_eq!(data_folder(&folders, all, in_two), Some("temp".into()));
    }

    #[test]
    fn a_picture_beyond_the_screen_is_cut_at_its_edge() {
        let screen = (1920, 1080);
        // A 2.4:1 film, letterboxed: all of it, between the bars.
        let (from, to) = clipped((3840, 1600), [0, 140, 1920, 800], screen).unwrap();
        assert_eq!(
            from,
            Rect {
                x: 0,
                y: 0,
                w: 3840,
                h: 1600
            }
        );
        assert_eq!(
            to,
            Rect {
                x: 0,
                y: 140,
                w: 1920,
                h: 800
            }
        );
        // Filled: the sides are beyond the screen.
        let (from, to) = clipped((3840, 1600), [-336, 0, 2592, 1080], screen).unwrap();
        assert_eq!(
            to,
            Rect {
                x: 0,
                y: 0,
                w: 1920,
                h: 1080
            }
        );
        assert_eq!((from.x, from.y, from.w, from.h), (498, 0, 2844, 1600));
        assert_eq!(clipped((0, 0), [0, 0, 1920, 1080], screen), None);
        assert_eq!(clipped((1920, 1080), [2000, 0, 100, 100], screen), None);
    }

    #[test]
    fn a_frame_is_due_once() {
        let due = Due::default();
        assert!(!due.take());
        due.after(Duration::from_secs(60));
        assert!(!due.take());
        due.after(Duration::ZERO);
        assert!(due.take());
        assert!(!due.take(), "taken");
    }
}
