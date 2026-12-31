//! What the Mac itself offers for windows (AppKit, QuartzCore, CoreFoundation).

use std::ffi::c_void;

use veylo_base::msg;
use veylo_base::objc::{class, text, Id};

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Size {
    pub wide: f64,
    pub high: f64,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub at: Point,
    pub size: Size,
}
/// `NSRange`
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Range {
    pub from: usize,
    pub long: usize,
}
/// `NSNotFound`
pub const NOWHERE: usize = isize::MAX as usize;

/// `CFRunLoopObserverContext`, `CFRunLoopTimerContext`
#[repr(C)]
pub struct With {
    pub version: isize,
    pub info: *const c_void,
    pub more: [*const c_void; 3],
}
pub type Observed = unsafe extern "C" fn(Id, usize, *const c_void);
pub type Rung = unsafe extern "C" fn(Id, *const c_void);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFRunLoopCommonModes: Id;
    fn CFRunLoopGetMain() -> Id;
    fn CFRunLoopWakeUp(run: Id);
    fn CFRunLoopAddObserver(run: Id, observer: Id, mode: Id);
    fn CFRunLoopRemoveObserver(run: Id, observer: Id, mode: Id);
    fn CFRunLoopObserverCreate(
        allocator: Id,
        when: usize,
        again: u8,
        order: isize,
        call: Observed,
        with: *const With,
    ) -> Id;
    fn CFRunLoopAddTimer(run: Id, timer: Id, mode: Id);
    fn CFRunLoopRemoveTimer(run: Id, timer: Id, mode: Id);
    fn CFRunLoopTimerCreate(
        allocator: Id,
        first: f64,
        every: f64,
        flags: usize,
        order: isize,
        call: Rung,
        with: *const With,
    ) -> Id;
    fn CFRunLoopTimerSetNextFireDate(timer: Id, at: f64);
    fn CFAbsoluteTimeGetCurrent() -> f64;
}
#[link(name = "AppKit", kind = "framework")]
unsafe extern "C" {
    pub static NSApp: Id;
    pub static NSDefaultRunLoopMode: Id;
    pub static NSPasteboardTypeString: Id;
    pub static NSPasteboardTypeFileURL: Id;
}
#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {}

/// Has the main thread look whether there is something to do. From any thread.
pub fn wake() {
    // SAFETY: plain calls, which may be made from any thread.
    unsafe { CFRunLoopWakeUp(CFRunLoopGetMain()) };
}

/// Something that is called again and again by the main thread: before it goes to sleep, and at a time that is set.
/// Also while the system keeps it: when somebody drags the window's edge, or has a menu open.
pub struct Turns {
    observer: Id,
    timer: Id,
}
impl Turns {
    /// # Safety
    /// `info` is what both take, and stays for as long as this.
    pub unsafe fn new(observed: Observed, rung: Rung, info: *const c_void) -> Self {
        /// `kCFRunLoopBeforeWaiting`
        const BEFORE_SLEEP: usize = 1 << 5;
        /// (In a time when nobody waits any more.)
        const NEVER: f64 = 1e11;
        let with = With {
            version: 0,
            info,
            more: [std::ptr::null(); 3],
        };
        let none = std::ptr::null_mut();
        // SAFETY: a structure that is copied; both are ours, for as long as the program.
        unsafe {
            let observer = CFRunLoopObserverCreate(none, BEFORE_SLEEP, 1, 0, observed, &with);
            let timer = CFRunLoopTimerCreate(none, NEVER, NEVER, 0, 0, rung, &with);
            CFRunLoopAddObserver(CFRunLoopGetMain(), observer, kCFRunLoopCommonModes);
            CFRunLoopAddTimer(CFRunLoopGetMain(), timer, kCFRunLoopCommonModes);
            Self { observer, timer }
        }
    }
    /// The next turn is in so many seconds, at the latest.
    pub fn within(&self, seconds: f64) {
        // SAFETY: a timer that is there.
        unsafe { CFRunLoopTimerSetNextFireDate(self.timer, CFAbsoluteTimeGetCurrent() + seconds) };
    }
}
impl Turns {
    /// Nobody is called any more.
    pub fn end(&self) {
        // SAFETY: both were made and added here, and are not given back.
        unsafe {
            CFRunLoopRemoveObserver(CFRunLoopGetMain(), self.observer, kCFRunLoopCommonModes);
            CFRunLoopRemoveTimer(CFRunLoopGetMain(), self.timer, kCFRunLoopCommonModes);
        }
    }
}

/// A function of any kind, as the runtime takes it.
macro_rules! body {
    ($function:expr, fn($($kind:ty),*) $(-> $answer:ty)?) => {
        ::std::mem::transmute::<unsafe extern "C" fn($($kind),*) $(-> $answer)?, Body>($function)
    };
}
pub(super) use body;

/// The menu every program has, whose words are the app's: hide it, hide the others, show all, quit.
///
/// # Safety
/// On the main thread, in a pool.
pub unsafe fn menu(app: Id, title: &str, words: &[String; 4]) {
    /// `NSEventModifierFlagOption`, `NSEventModifierFlagCommand`
    const OPTION: usize = 1 << 19;
    const COMMAND: usize = 1 << 20;
    // SAFETY: the caller's; each thing knows its messages.
    unsafe {
        let make = |name| {
            let made = msg!(Id, msg!(Id, class(name), c"alloc"), c"init");
            msg!(Id, made, c"autorelease")
        };
        let (bar, item, menu) = (make(c"NSMenu"), make(c"NSMenuItem"), make(c"NSMenu"));
        let add = |words: &str, what: &std::ffi::CStr, key: &str, held: usize| {
            let item = msg!(Id, class(c"NSMenuItem"), c"alloc");
            let item = msg!(
                Id, item, c"initWithTitle:action:keyEquivalent:",
                Id: text(words), Id: veylo_base::objc::sel(what), Id: text(key),
            );
            msg!((), item, c"setKeyEquivalentModifierMask:", usize: held);
            msg!((), menu, c"addItem:", Id: item);
            msg!((), item, c"release");
        };
        let line =
            || msg!((), menu, c"addItem:", Id: msg!(Id, class(c"NSMenuItem"), c"separatorItem"));
        let [hide, others, all, quit] = words;
        add(hide, c"hide:", "h", COMMAND);
        add(others, c"hideOtherApplications:", "h", COMMAND | OPTION);
        add(all, c"unhideAllApplications:", "", COMMAND);
        line();
        add(quit, c"terminate:", "q", COMMAND);
        msg!((), menu, c"setTitle:", Id: text(title));
        msg!((), item, c"setSubmenu:", Id: menu);
        msg!((), bar, c"addItem:", Id: item);
        msg!((), app, c"setMainMenu:", Id: bar);
    }
}
