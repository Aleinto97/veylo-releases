//! EGL: where OpenGL meets a window, on Linux and Android.

use std::cell::Cell;
use std::ffi::{c_char, c_int, c_uint, c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use veylo_base::library::Library;

type Handle = *mut c_void;
/// The functions of `<EGL/egl.h>` that are used here.
struct Api {
    find: unsafe extern "C" fn(*const c_char) -> *const c_void,
    display: unsafe extern "C" fn(Handle) -> Handle,
    begin: unsafe extern "C" fn(Handle, *mut c_int, *mut c_int) -> c_uint,
    end: unsafe extern "C" fn(Handle) -> c_uint,
    bind: unsafe extern "C" fn(c_uint) -> c_uint,
    choose: unsafe extern "C" fn(Handle, *const c_int, *mut Handle, c_int, *mut c_int) -> c_uint,
    of_config: unsafe extern "C" fn(Handle, Handle, c_int, *mut c_int) -> c_uint,
    new_context: unsafe extern "C" fn(Handle, Handle, Handle, *const c_int) -> Handle,
    drop_context: unsafe extern "C" fn(Handle, Handle) -> c_uint,
    new_surface: unsafe extern "C" fn(Handle, Handle, Handle, *const c_int) -> Handle,
    drop_surface: unsafe extern "C" fn(Handle, Handle) -> c_uint,
    make_current: unsafe extern "C" fn(Handle, Handle, Handle, Handle) -> c_uint,
    swap: unsafe extern "C" fn(Handle, Handle) -> c_uint,
    interval: unsafe extern "C" fn(Handle, c_int) -> c_uint,
    error: unsafe extern "C" fn() -> c_int,
    text: unsafe extern "C" fn(Handle, c_int) -> *const c_char,
}
/// `eglGetPlatformDisplay`, which not everybody has.
type OfPlatform = unsafe extern "C" fn(c_uint, Handle, *const c_void) -> Handle;

/// Numbers of `egl.xml` that are used here.
#[rustfmt::skip]
mod is {
    use std::ffi::{c_int, c_uint};

    pub const OPENGL: c_uint = 0x30a2;
    pub const OPENGL_ES: c_uint = 0x30a0;
    pub const NONE: c_int = 0x3038;
    pub const EXTENSIONS: c_int = 0x3055;
    pub const RED: c_int = 0x3024;
    pub const GREEN: c_int = 0x3023;
    pub const BLUE: c_int = 0x3022;
    pub const ALPHA: c_int = 0x3021;
    pub const DEPTH: c_int = 0x3025;
    pub const STENCIL: c_int = 0x3026;
    pub const SAMPLES: c_int = 0x3031;
    pub const VISUAL: c_int = 0x302e;
    pub const CAVEAT: c_int = 0x3027;
    pub const SLOW: c_int = 0x3050;
    pub const SURFACE_TYPE: c_int = 0x3033;
    pub const WINDOW: c_int = 4;
    pub const RENDERABLE: c_int = 0x3040;
    pub const CAN_OPENGL: c_int = 8;
    pub const CAN_ES3: c_int = 0x40;
    pub const MAJOR: c_int = 0x3098;
    pub const MINOR: c_int = 0x30fb;
    pub const PROFILE: c_int = 0x30fd;
    pub const CORE: c_int = 1;
}
/// The numbers of the platforms.
pub const X11: u32 = 0x31d5;
pub const WAYLAND: u32 = 0x31d8;

impl Api {
    fn get() -> Result<&'static Self, String> {
        static API: OnceLock<Result<Api, String>> = OnceLock::new();
        API.get_or_init(Self::load).as_ref().map_err(String::clone)
    }
    fn load() -> Result<Self, String> {
        let name = match cfg!(target_os = "android") {
            true => "libEGL.so",
            false => "libEGL.so.1",
        };
        // SAFETY: a library of the system; each function is taken for what `<EGL/egl.h>` says it is.
        unsafe {
            let library = Library::open(name)?;
            Ok(Self {
                find: library.get("eglGetProcAddress")?,
                display: library.get("eglGetDisplay")?,
                begin: library.get("eglInitialize")?,
                end: library.get("eglTerminate")?,
                bind: library.get("eglBindAPI")?,
                choose: library.get("eglChooseConfig")?,
                of_config: library.get("eglGetConfigAttrib")?,
                new_context: library.get("eglCreateContext")?,
                drop_context: library.get("eglDestroyContext")?,
                new_surface: library.get("eglCreateWindowSurface")?,
                drop_surface: library.get("eglDestroySurface")?,
                make_current: library.get("eglMakeCurrent")?,
                swap: library.get("eglSwapBuffers")?,
                interval: library.get("eglSwapInterval")?,
                error: library.get("eglGetError")?,
                text: library.get("eglQueryString")?,
            })
        }
    }
    /// What went wrong last.
    fn failed(&self, doing: &str) -> String {
        // SAFETY: a plain question.
        let code = unsafe { (self.error)() };
        let known = [
            "not initialized",
            "access denied",
            "no memory",
            "no such attribute",
            "no such config",
            "no such context",
            "no such surface",
            "no such display",
            "nothing fits",
            "no such pixmap",
            "no such window",
            "a wrong parameter",
            "a wrong surface",
            "the context is lost",
        ];
        let which = usize::try_from(code - 0x3001).ok();
        match which.and_then(|which| known.get(which)) {
            Some(why) => format!("{doing}: {why}"),
            None => format!("{doing}: error {code:#x}"),
        }
    }
    /// What it can besides. Of no display at all: of itself.
    fn can(&self, display: Handle, what: &str) -> bool {
        // SAFETY: a text of its own that stays, or none.
        let all = unsafe {
            let all = (self.text)(display, is::EXTENSIONS);
            match all.is_null() {
                true => {
                    // (Older ones say an error to this, which is nobody's.)
                    (self.error)();
                    return false;
                }
                false => CStr::from_ptr(all).to_string_lossy(),
            }
        };
        all.split_ascii_whitespace().any(|known| known == what)
    }
    /// The display of `platform` (none: of the system itself) that is `native`.
    fn open(&self, platform: Option<u32>, native: Handle) -> Result<Handle, String> {
        let newer = |name: &CStr| {
            // SAFETY: a function of this name has this signature, or there is none.
            unsafe {
                let found = (self.find)(name.as_ptr());
                std::mem::transmute::<*const c_void, Option<OfPlatform>>(found)
            }
        };
        let mut display: Handle = null_mut();
        if let Some(platform) = platform {
            let names = [c"eglGetPlatformDisplay", c"eglGetPlatformDisplayEXT"];
            let has_newer = self.can(null_mut(), "EGL_EXT_platform_base");
            for of_platform in names.into_iter().filter(|_| has_newer).filter_map(newer) {
                if display.is_null() {
                    // SAFETY: the native display of this platform, and no wishes. (Both ask for a list that ends at
                    // its first entry, however wide that is.)
                    display = unsafe { of_platform(platform, native, null()) };
                }
            }
        }
        if display.is_null() {
            // (It finds out by itself what kind that is.)
            // SAFETY: as above.
            display = unsafe { (self.display)(native) };
        }
        let (mut major, mut minor) = (0, 0);
        // SAFETY: a display, or none, which it says.
        match !display.is_null() && unsafe { (self.begin)(display, &mut major, &mut minor) } != 0 {
            true => Ok(display),
            false => Err(self.failed("no display for OpenGL")),
        }
    }
}

/// A context of OpenGL, and the window it draws into.
pub struct Egl {
    api: &'static Api,
    display: Handle,
    config: Handle,
    context: Handle,
    surface: Cell<Handle>,
    visual: i32,
    has_alpha: bool,
}
/// The context is gone, or its window: nothing is drawn any more.
#[derive(Debug)]
pub struct Lost(pub String);

impl Egl {
    /// `is_clear`: what lies under the window is seen where nothing is drawn. `fits`: which pictures (by the number
    /// the system knows them by) the window can have, the better the higher.
    ///
    /// # Safety
    /// `native` is a display of that platform, and outlives this.
    pub unsafe fn open(
        platform: Option<u32>,
        native: *mut c_void,
        is_clear: bool,
        fits: &dyn Fn(i32) -> Option<u32>,
    ) -> Result<Self, String> {
        let api = Api::get()?;
        let display = api.open(platform, native)?;
        let mut why = String::new();
        // OpenGL as computers have it, or as small devices do.
        let kinds: &[(c_uint, c_int, [c_int; 7])] = &[
            (
                is::OPENGL,
                is::CAN_OPENGL,
                [is::MAJOR, 3, is::MINOR, 3, is::PROFILE, is::CORE, is::NONE],
            ),
            (
                is::OPENGL_ES,
                is::CAN_ES3,
                [is::MAJOR, 3, is::MINOR, 0, is::NONE, is::NONE, is::NONE],
            ),
        ];
        let kinds = &kinds[usize::from(cfg!(target_os = "android"))..];
        for (kind, can, wishes) in kinds {
            // SAFETY: a plain question.
            if unsafe { (api.bind)(*kind) } == 0 {
                why = api.failed("no such OpenGL");
                continue;
            }
            for (config, visual, has_alpha) in configs(api, display, *can, is_clear, fits) {
                // SAFETY: a config of this display, and wishes that end as they should.
                let context =
                    unsafe { (api.new_context)(display, config, null_mut(), wishes.as_ptr()) };
                if context.is_null() {
                    why = api.failed("no context for OpenGL");
                    continue;
                }
                return Ok(Self {
                    api,
                    display,
                    config,
                    context,
                    surface: Cell::new(null_mut()),
                    visual,
                    has_alpha,
                });
            }
        }
        // SAFETY: nobody else has it.
        unsafe { (api.end)(display) };
        Err(match why.is_empty() {
            true => "no picture of OpenGL's fits into a window here".to_owned(),
            false => why,
        })
    }
    /// The number the system knows the window's picture by.
    pub fn visual(&self) -> i32 {
        self.visual
    }
    /// Whether what is seen through it has to be said to be nothing.
    pub fn has_alpha(&self) -> bool {
        self.has_alpha
    }
    /// From now on it draws into this window. (Into another one before: that is let go of.)
    ///
    /// # Safety
    /// It is a window of the display, made for [`Self::visual`], and stays until [`Self::let_go`].
    pub unsafe fn draw_into(&self, window: *mut c_void) -> Result<(), String> {
        self.let_go();
        // SAFETY: the caller's.
        unsafe {
            let surface =
                (self.api.new_surface)(self.display, self.config, window, [is::NONE].as_ptr());
            if surface.is_null() {
                return Err(self.api.failed("OpenGL has no way into the window"));
            }
            if (self.api.make_current)(self.display, surface, surface, self.context) == 0 {
                let why = self.api.failed("OpenGL cannot draw into the window");
                (self.api.drop_surface)(self.display, surface);
                return Err(why);
            }
            self.surface.set(surface);
        }
        Ok(())
    }
    /// The window is another's again. The context stays, and is current if it can be without one.
    pub fn let_go(&self) {
        let surface = self.surface.replace(null_mut());
        if surface.is_null() {
            return;
        }
        // SAFETY: its own surface, which nothing draws into any more.
        unsafe {
            if (self.api.make_current)(self.display, null_mut(), null_mut(), self.context) == 0 {
                (self.api.error)();
                (self.api.make_current)(self.display, null_mut(), null_mut(), null_mut());
            }
            (self.api.drop_surface)(self.display, surface);
        }
    }
    /// Shows what was drawn.
    pub fn swap(&self) -> Result<(), Lost> {
        // SAFETY: its own surface, and none is an error it says.
        match unsafe { (self.api.swap)(self.display, self.surface.get()) } {
            0 => Err(Lost(self.api.failed("the picture is not shown"))),
            _ => Ok(()),
        }
    }
    /// So many pictures of the screen are waited for from one [`Self::swap`] to the next.
    pub fn wait_for(&self, pictures: i32) {
        // SAFETY: a plain call with a current context.
        unsafe { (self.api.interval)(self.display, pictures) };
    }
    /// A function of OpenGL's.
    pub fn find(&self, name: &CStr) -> *const c_void {
        // SAFETY: a name that ends as it should.
        unsafe { (self.api.find)(name.as_ptr()) }
    }
}
impl Drop for Egl {
    fn drop(&mut self) {
        self.let_go();
        // SAFETY: nothing of it is used any more.
        unsafe {
            (self.api.make_current)(self.display, null_mut(), null_mut(), null_mut());
            (self.api.drop_context)(self.display, self.context);
            (self.api.end)(self.display);
        }
    }
}

/// The pictures a window can have, the best ones first, and whether one can be seen through them.
fn configs(
    api: &Api,
    display: Handle,
    can: c_int,
    is_clear: bool,
    fits: &dyn Fn(i32) -> Option<u32>,
) -> Vec<(Handle, i32, bool)> {
    let wishes = [
        is::SURFACE_TYPE,
        is::WINDOW,
        is::RENDERABLE,
        can,
        is::RED,
        8,
        is::GREEN,
        8,
        is::BLUE,
        8,
        is::NONE,
    ];
    let mut found = [null_mut(); 256];
    let mut many = 0;
    // SAFETY: as many places as it says, and wishes that end as they should.
    let is_told =
        unsafe { (api.choose)(display, wishes.as_ptr(), found.as_mut_ptr(), 256, &mut many) };
    let many = usize::try_from(many).unwrap_or(0) * usize::from(is_told != 0);
    let of = |config: Handle, what: c_int| {
        let mut value = 0;
        // SAFETY: a config of this display, and a place for a number.
        unsafe { (api.of_config)(display, config, what, &mut value) };
        value
    };
    let mut all: Vec<_> = (found[..many.min(256)].iter().enumerate())
        // (More than eight bits of a colour come first in the list, and are for nobody here.)
        .filter(|(_, config)| {
            [is::RED, is::GREEN, is::BLUE]
                .iter()
                .all(|what| of(**config, *what) == 8)
        })
        .filter_map(|(place, config)| {
            let visual = of(*config, is::VISUAL);
            let alpha = of(*config, is::ALPHA);
            let extra =
                of(*config, is::DEPTH) + of(*config, is::STENCIL) + of(*config, is::SAMPLES);
            let is_slow = of(*config, is::CAVEAT) == is::SLOW;
            let worth = fits(visual)?;
            let order = (
                is_slow,
                u32::MAX - worth,
                (alpha > 0) != is_clear,
                extra,
                place,
            );
            Some((order, (*config, visual, alpha > 0)))
        })
        .collect();
    all.sort_by_key(|(order, _)| *order);
    all.into_iter().map(|(_, config)| config).collect()
}
