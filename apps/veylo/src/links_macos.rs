//! `stremio://` and `veylo://` links on macOS. The system does not start a program with the link,
//! it sends one that runs the "get URL" Apple event, also right after starting it for that.
//! Neither eframe nor winit takes it, and winit leaves the application's delegate to whoever
//! wants one: an object of our own is made its receiver while the application finishes launching,
//! which is before the first event is given out.
//!
//! Objective-C goes through the runtime by hand, as in the player's video layer.
use std::ffi::{c_char, c_void, CStr};
use std::sync::OnceLock;

type Id = *mut c_void;
type Sel = *mut c_void;

#[link(name = "objc")]
extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
    fn class_addMethod(
        class: Id,
        name: Sel,
        body: unsafe extern "C" fn(),
        types: *const c_char,
    ) -> i8;
    fn objc_registerClassPair(class: Id);
}
#[allow(non_upper_case_globals)]
#[link(name = "AppKit", kind = "framework")]
extern "C" {
    static NSApplicationWillFinishLaunchingNotification: Id;
}

/// Send `$sel` to `$obj`: `objc_msgSend` cast to the method's C signature.
macro_rules! msg {
    ($ret:ty, $obj:expr, $sel:literal $(, $ty:ty : $arg:expr)*) => {{
        let send: unsafe extern "C" fn(Id, Sel $(, $ty)*) -> $ret =
            std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        send($obj, sel_registerName($sel.as_ptr()) $(, $arg)*)
    }};
}
/// `kInternetEventClass` and `kAEGetURL`, and `keyDirectObject`: what the event carries.
const GET_URL: u32 = u32::from_be_bytes(*b"GURL");
const DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

/// The window a link wakes.
static WAKE: OnceLock<egui::Context> = OnceLock::new();
pub fn wakes(ctx: &egui::Context) {
    let _ = WAKE.set(ctx.clone());
}

/// Has the links that come from now on kept as the launch link. Before the window's event loop is
/// made.
pub fn listen() {
    // SAFETY: plain runtime calls on the main thread; the class is registered once and its one
    // object lives as long as the process (the notification centre keeps no reference to it).
    unsafe {
        let class = objc_allocateClassPair(
            objc_getClass(c"NSObject".as_ptr()),
            c"VeyloLinks".as_ptr(),
            0,
        );
        if class.is_null() {
            return;
        }
        let launching: unsafe extern "C" fn(Id, Sel, Id) = launching;
        let opened: unsafe extern "C" fn(Id, Sel, Id, Id) = opened;
        type Body = unsafe extern "C" fn();
        let add = |name: &CStr, body: Body, types: &CStr| {
            class_addMethod(class, sel_registerName(name.as_ptr()), body, types.as_ptr())
        };
        add(
            c"launching:",
            std::mem::transmute::<unsafe extern "C" fn(Id, Sel, Id), Body>(launching),
            c"v@:@",
        );
        add(
            c"opened:reply:",
            std::mem::transmute::<unsafe extern "C" fn(Id, Sel, Id, Id), Body>(opened),
            c"v@:@@",
        );
        objc_registerClassPair(class);
        let ours = msg!(Id, msg!(Id, class, c"alloc"), c"init");
        let centre = msg!(
            Id,
            objc_getClass(c"NSNotificationCenter".as_ptr()),
            c"defaultCenter"
        );
        msg!(
            (), centre, c"addObserver:selector:name:object:",
            Id: ours,
            Sel: sel_registerName(c"launching:".as_ptr()),
            Id: NSApplicationWillFinishLaunchingNotification,
            Id: std::ptr::null_mut()
        );
    }
}
unsafe extern "C" fn launching(this: Id, _: Sel, _: Id) {
    let events = msg!(
        Id,
        objc_getClass(c"NSAppleEventManager".as_ptr()),
        c"sharedAppleEventManager"
    );
    msg!(
        (), events, c"setEventHandler:andSelector:forEventClass:andEventID:",
        Id: this,
        Sel: sel_registerName(c"opened:reply:".as_ptr()),
        u32: GET_URL,
        u32: GET_URL
    );
}
unsafe extern "C" fn opened(_: Id, _: Sel, event: Id, _: Id) {
    // (A message to nil answers nil.)
    let what = msg!(Id, event, c"paramDescriptorForKeyword:", u32: DIRECT_OBJECT);
    let text = msg!(Id, what, c"stringValue");
    let text = msg!(*const c_char, text, c"UTF8String");
    if text.is_null() {
        return;
    }
    let link = CStr::from_ptr(text).to_string_lossy();
    if let Some(link) = crate::addons::parse_deep_link(&link) {
        crate::keep_launch_link(link);
        if crate::profile_enabled() {
            // (For `tools/ci/links-macos.sh`. Never the link itself: it can hold a key.)
            eprintln!("Veylo profile: the system handed a link over");
        }
        if let Some(ctx) = WAKE.get() {
            ctx.request_repaint();
        }
    }
}
