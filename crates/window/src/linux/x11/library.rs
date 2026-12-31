//! The functions of X's own libraries that are used here, opened at run time, and what goes through them.

use std::ffi::{c_char, c_int, c_long, c_short, c_uchar, c_uint, c_ulong, c_ushort, c_void};
use std::sync::OnceLock;

use veylo_base::library::Library;

pub type Handle = *mut c_void;
pub type Id = c_ulong;

macro_rules! library {
    ($(#[$doc:meta])* $api:ident $file:literal {
        $($field:ident: $name:literal fn($($of:ty),* $(; $dots:tt)?) $(-> $out:ty)?;)*
    }) => {
        $(#[$doc])*
        pub struct $api { $(pub $field: unsafe extern "C" fn($($of,)* $($dots)?) $(-> $out)?,)* }
        impl $api {
            /// The library, if it is here.
            pub fn get() -> Result<&'static Self, String> {
                static API: OnceLock<Result<$api, String>> = OnceLock::new();
                let load = || {
                    // SAFETY: a library of the system; each function is taken for what its header says it is.
                    unsafe {
                        let library = Library::open($file)?;
                        Ok(Self { $($field: library.get($name)?,)* })
                    }
                };
                API.get_or_init(load).as_ref().map_err(String::clone)
            }
        }
    };
}
library! {
    /// `<X11/Xlib.h>`, `<X11/XKBlib.h>`, `<X11/Xutil.h>`
    Xlib "libX11.so.6" {
        init_threads: "XInitThreads" fn() -> c_int;
        on_error: "XSetErrorHandler" fn(extern "C" fn(Handle, *const c_void) -> c_int) -> Handle;
        open: "XOpenDisplay" fn(*const c_char) -> Handle;
        close: "XCloseDisplay" fn(Handle) -> c_int;
        file: "XConnectionNumber" fn(Handle) -> c_int;
        root: "XDefaultRootWindow" fn(Handle) -> Id;
        screen: "XDefaultScreen" fn(Handle) -> c_int;
        flush: "XFlush" fn(Handle) -> c_int;
        pending: "XPending" fn(Handle) -> c_int;
        next: "XNextEvent" fn(Handle, *mut Event) -> c_int;
        next_of: "XCheckTypedWindowEvent" fn(Handle, Id, c_int, *mut Event) -> c_int;
        send: "XSendEvent" fn(Handle, Id, c_int, c_long, *mut Event) -> c_int;
        cookie: "XGetEventData" fn(Handle, *mut Event) -> c_int;
        cookie_end: "XFreeEventData" fn(Handle, *mut Event);
        filter: "XFilterEvent" fn(*mut Event, Id) -> c_int;
        atom: "XInternAtom" fn(Handle, *const c_char, c_int) -> Id;
        extension: "XQueryExtension" fn(Handle, *const c_char, *mut c_int, *mut c_int, *mut c_int) -> c_int;
        visuals: "XGetVisualInfo" fn(Handle, c_long, *const Visual, *mut c_int) -> *mut Visual;
        colormap: "XCreateColormap" fn(Handle, Id, Handle, c_int) -> Id;
        window: "XCreateWindow" fn(
            Handle, Id, c_int, c_int, c_uint, c_uint, c_uint, c_int, c_uint, Handle, c_ulong, *mut Wishes
        ) -> Id;
        window_end: "XDestroyWindow" fn(Handle, Id) -> c_int;
        map: "XMapWindow" fn(Handle, Id) -> c_int;
        move_to: "XTranslateCoordinates" fn(
            Handle, Id, Id, c_int, c_int, *mut c_int, *mut c_int, *mut Id
        ) -> c_int;
        select: "XSelectInput" fn(Handle, Id, c_long) -> c_int;
        set: "XChangeProperty" fn(Handle, Id, Id, Id, c_int, c_int, *const c_uchar, c_int) -> c_int;
        read: "XGetWindowProperty" fn(
            Handle, Id, Id, c_long, c_long, c_int, Id,
            *mut Id, *mut c_int, *mut c_ulong, *mut c_ulong, *mut *mut c_uchar
        ) -> c_int;
        unset: "XDeleteProperty" fn(Handle, Id, Id) -> c_int;
        free: "XFree" fn(Handle) -> c_int;
        resources: "XResourceManagerString" fn(Handle) -> *const c_char;
        own: "XSetSelectionOwner" fn(Handle, Id, Id, c_ulong) -> c_int;
        owner: "XGetSelectionOwner" fn(Handle, Id) -> Id;
        convert: "XConvertSelection" fn(Handle, Id, Id, Id, Id, c_ulong) -> c_int;
        shape: "XDefineCursor" fn(Handle, Id, Id) -> c_int;
        shape_of_font: "XCreateFontCursor" fn(Handle, c_uint) -> Id;
        bitmap: "XCreateBitmapFromData" fn(Handle, Id, *const c_char, c_uint, c_uint) -> Id;
        bitmap_end: "XFreePixmap" fn(Handle, Id) -> c_int;
        shape_of_bitmap: "XCreatePixmapCursor" fn(
            Handle, Id, Id, *const Paint, *const Paint, c_uint, c_uint
        ) -> Id;
        set_modifiers: "XSetLocaleModifiers" fn(*const c_char) -> *const c_char;
        words: "XOpenIM" fn(Handle, Handle, Handle, Handle) -> Handle;
        words_end: "XCloseIM" fn(Handle) -> c_int;
        words_set: "XSetIMValues" fn(Handle; ...) -> *const c_char;
        words_get: "XGetIMValues" fn(Handle; ...) -> *const c_char;
        draft: "XCreateIC" fn(Handle; ...) -> Handle;
        draft_end: "XDestroyIC" fn(Handle);
        draft_set: "XSetICValues" fn(Handle; ...) -> *const c_char;
        draft_get: "XGetICValues" fn(Handle; ...) -> *const c_char;
        draft_focus: "XSetICFocus" fn(Handle);
        draft_leave: "XUnsetICFocus" fn(Handle);
        draft_reset: "Xutf8ResetIC" fn(Handle) -> *mut c_char;
        list: "XVaCreateNestedList" fn(c_int; ...) -> Handle;
        text: "Xutf8LookupString" fn(
            Handle, *mut KeyEvent, *mut c_char, c_int, *mut c_ulong, *mut c_int
        ) -> c_int;
        plain_text: "XLookupString" fn(
            *mut KeyEvent, *mut c_char, c_int, *mut c_ulong, Handle
        ) -> c_int;
        hold_quietly: "XkbSetDetectableAutoRepeat" fn(Handle, c_int, *mut c_int) -> c_int;
        keys: "XkbQueryExtension" fn(
            Handle, *mut c_int, *mut c_int, *mut c_int, *mut c_int, *mut c_int
        ) -> c_int;
        keys_select: "XkbSelectEventDetails" fn(Handle, c_uint, c_uint, c_ulong, c_ulong) -> c_int;
        keys_state: "XkbGetState" fn(Handle, c_uint, *mut KeysState) -> c_int;
        keys_changed: "XRefreshKeyboardMapping" fn(*mut Event) -> c_int;
    }
}
library! {
    /// `<X11/extensions/XInput2.h>`
    Hands "libXi.so.6" {
        version: "XIQueryVersion" fn(Handle, *mut c_int, *mut c_int) -> c_int;
        select: "XISelectEvents" fn(Handle, Id, *mut Mask, c_int) -> c_int;
        devices: "XIQueryDevice" fn(Handle, c_int, *mut c_int) -> *mut Device;
        devices_end: "XIFreeDeviceInfo" fn(*mut Device);
    }
}
library! {
    /// `<X11/Xcursor/Xcursor.h>`
    Shapes "libXcursor.so.1" {
        load: "XcursorLibraryLoadCursor" fn(Handle, *const c_char) -> Id;
    }
}
library! {
    /// `<X11/extensions/Xrandr.h>`
    Screens "libXrandr.so.2" {
        version: "XRRQueryVersion" fn(Handle, *mut c_int, *mut c_int) -> c_int;
        all: "XRRGetScreenResourcesCurrent" fn(Handle, Id) -> *mut AllScreens;
        all_end: "XRRFreeScreenResources" fn(*mut AllScreens);
        one: "XRRGetCrtcInfo" fn(Handle, *mut AllScreens, Id) -> *mut Screen;
        one_end: "XRRFreeCrtcInfo" fn(*mut Screen);
        output: "XRRGetOutputInfo" fn(Handle, *mut AllScreens, Id) -> *mut Output;
        output_end: "XRRFreeOutputInfo" fn(*mut Output);
    }
}

/// The numbers of the events, and of what one asks for to get them.
#[rustfmt::skip]
pub mod kind {
    use std::ffi::{c_int, c_long};

    pub const KEY_PRESS: c_int = 2;
    pub const KEY_RELEASE: c_int = 3;
    pub const FOCUS_IN: c_int = 9;
    pub const FOCUS_OUT: c_int = 10;
    pub const EXPOSE: c_int = 12;
    pub const DESTROY: c_int = 17;
    pub const UNMAP: c_int = 18;
    pub const MAP: c_int = 19;
    pub const CONFIGURE: c_int = 22;
    pub const PROPERTY: c_int = 28;
    pub const SELECTION_CLEAR: c_int = 29;
    pub const SELECTION_REQUEST: c_int = 30;
    pub const SELECTION: c_int = 31;
    pub const CLIENT_MESSAGE: c_int = 33;
    pub const MAPPING: c_int = 34;
    pub const GENERIC: c_int = 35;

    pub const WANTS_KEYS: c_long = 1 | 1 << 1;
    pub const WANTS_EXPOSE: c_long = 1 << 15;
    pub const WANTS_STRUCTURE: c_long = 1 << 17;
    pub const WANTS_CHILDREN: c_long = 1 << 19 | 1 << 20;
    pub const WANTS_FOCUS: c_long = 1 << 21;
    pub const WANTS_PROPERTIES: c_long = 1 << 22;
}
/// `XEvent`.
#[derive(Clone, Copy)]
#[repr(C)]
pub union Event {
    pub kind: c_int,
    pub any: AnyEvent,
    pub key: KeyEvent,
    pub focus: FocusEvent,
    pub configure: ConfigureEvent,
    pub property: PropertyEvent,
    pub clear: SelectionClearEvent,
    pub request: SelectionRequestEvent,
    pub selection: SelectionEvent,
    pub message: MessageEvent,
    pub cookie: Cookie,
    pub keys: KeysStateEvent,
    room: [c_long; 24],
}
impl Event {
    pub fn new() -> Self {
        Self { room: [0; 24] }
    }
}
macro_rules! events {
    ($($(#[$doc:meta])* $name:ident { $($field:ident: $of:ty,)* })+) => { $(
        $(#[$doc])*
        #[derive(Clone, Copy)]
        #[repr(C)]
        pub struct $name {
            pub kind: c_int,
            pub serial: c_ulong,
            pub is_sent: c_int,
            pub display: Handle,
            $(pub $field: $of,)*
        }
    )+ };
}
events! {
    AnyEvent { window: Id, }
    KeyEvent {
        window: Id, root: Id, child: Id, time: c_ulong,
        x: c_int, y: c_int, root_x: c_int, root_y: c_int, state: c_uint, code: c_uint, same_screen: c_int,
    }
    FocusEvent { window: Id, mode: c_int, detail: c_int, }
    ConfigureEvent {
        event: Id, window: Id, x: c_int, y: c_int, wide: c_int, high: c_int, border: c_int, above: Id, is_free: c_int,
    }
    PropertyEvent { window: Id, atom: Id, time: c_ulong, state: c_int, }
    SelectionClearEvent { window: Id, selection: Id, time: c_ulong, }
    SelectionRequestEvent { owner: Id, requestor: Id, selection: Id, target: Id, property: Id, time: c_ulong, }
    SelectionEvent { requestor: Id, selection: Id, target: Id, property: Id, time: c_ulong, }
    MessageEvent { window: Id, what: Id, format: c_int, with: [c_long; 5], }
    /// `XGenericEventCookie`: an event that is fetched on its own.
    Cookie { extension: c_int, event: c_int, cookie: c_uint, data: Handle, }
    /// `XkbStateNotifyEvent`, as far as it is read.
    KeysStateEvent {
        time: c_ulong, which: c_int, device: c_int, changed: c_uint,
        group: c_int, base_group: c_int, latched_group: c_int, locked_group: c_int, held: c_uint,
    }
}
/// `XkbStateRec`.
#[derive(Default)]
#[repr(C)]
pub struct KeysState {
    pub group: c_uchar,
    pub locked_group: c_uchar,
    pub base_group: c_ushort,
    pub latched_group: c_ushort,
    pub held: c_uchar,
    pub rest: [c_uchar; 8],
    pub buttons: c_ushort,
}
/// `XVisualInfo`.
#[repr(C)]
pub struct Visual {
    pub visual: Handle,
    pub id: Id,
    pub screen: c_int,
    pub depth: c_int,
    pub class: c_int,
    pub red: c_ulong,
    pub green: c_ulong,
    pub blue: c_ulong,
    pub colormap: c_int,
    pub bits: c_int,
}
/// `XSetWindowAttributes`.
#[repr(C)]
pub struct Wishes {
    pub ground_map: Id,
    pub ground: c_ulong,
    pub border_map: Id,
    pub border: c_ulong,
    pub bit_gravity: c_int,
    pub gravity: c_int,
    pub backing: c_int,
    pub backing_planes: c_ulong,
    pub backing_pixel: c_ulong,
    pub save_under: c_int,
    pub events: c_long,
    pub not: c_long,
    pub is_free: c_int,
    pub colormap: Id,
    pub cursor: Id,
}
/// `XColor`.
#[repr(C)]
pub struct Paint {
    pub pixel: c_ulong,
    pub red: c_ushort,
    pub green: c_ushort,
    pub blue: c_ushort,
    pub flags: c_char,
    pub pad: c_char,
}
/// `XPoint`.
#[repr(C)]
pub struct Point {
    pub x: c_short,
    pub y: c_short,
}

/// `XIEventMask`.
#[repr(C)]
pub struct Mask {
    pub device: c_int,
    pub long: c_int,
    pub bits: *mut c_uchar,
}
/// `XIDeviceInfo`, and what it is made of.
#[repr(C)]
pub struct Device {
    pub id: c_int,
    pub name: *mut c_char,
    pub used_as: c_int,
    pub attached_to: c_int,
    pub is_on: c_int,
    pub count: c_int,
    pub classes: *const *const AnyClass,
}
#[repr(C)]
pub struct AnyClass {
    pub kind: c_int,
    pub source: c_int,
}
/// `XIValuatorClassInfo`.
#[repr(C)]
pub struct Axis {
    pub kind: c_int,
    pub source: c_int,
    pub number: c_int,
    pub label: Id,
    pub least: f64,
    pub most: f64,
    pub value: f64,
    pub resolution: c_int,
    pub mode: c_int,
}
/// `XIScrollClassInfo`.
#[repr(C)]
pub struct ScrollAxis {
    pub kind: c_int,
    pub source: c_int,
    pub number: c_int,
    /// 1: up and down. 2: across.
    pub way: c_int,
    /// So much of its value is one step of a wheel.
    pub step: f64,
    pub flags: c_int,
}
/// `XIDeviceEvent`. (Those of a pointer that comes or goes are the same as far as where it is.)
#[repr(C)]
pub struct HandEvent {
    pub kind: c_int,
    pub serial: c_ulong,
    pub is_sent: c_int,
    pub display: Handle,
    pub extension: c_int,
    pub event: c_int,
    pub time: c_ulong,
    pub device: c_int,
    pub source: c_int,
    pub detail: c_int,
    pub root: Id,
    pub window: Id,
    pub child: Id,
    pub root_x: f64,
    pub root_y: f64,
    pub x: f64,
    pub y: f64,
    pub flags: c_int,
    pub buttons: Buttons,
    pub axes: Axes,
}
/// `XIButtonState`: those that are held down.
#[repr(C)]
pub struct Buttons {
    pub long: c_int,
    pub mask: *const c_uchar,
}
/// `XIValuatorState`: which of its numbers a device tells, and these.
#[repr(C)]
pub struct Axes {
    pub long: c_int,
    pub mask: *const c_uchar,
    pub values: *const f64,
}

/// `XRRScreenResources`.
#[repr(C)]
pub struct AllScreens {
    pub time: c_ulong,
    pub config_time: c_ulong,
    pub count: c_int,
    pub screens: *const Id,
    pub output_count: c_int,
    pub outputs: *const Id,
    pub mode_count: c_int,
    pub modes: *const Mode,
}
/// `XRRModeInfo`.
#[repr(C)]
pub struct Mode {
    pub id: Id,
    pub wide: c_uint,
    pub high: c_uint,
    pub clock: c_ulong,
    pub h: [c_uint; 4],
    pub v: [c_uint; 3],
    pub name: *mut c_char,
    pub name_long: c_uint,
    pub flags: c_ulong,
}
/// `XRRCrtcInfo`.
#[repr(C)]
pub struct Screen {
    pub time: c_ulong,
    pub x: c_int,
    pub y: c_int,
    pub wide: c_uint,
    pub high: c_uint,
    pub mode: Id,
    pub rotation: c_ushort,
    pub output_count: c_int,
    pub outputs: *const Id,
    pub rotations: c_ushort,
    pub possible_count: c_int,
    pub possible: *const Id,
}
/// `XRROutputInfo`, as far as it is read.
#[repr(C)]
pub struct Output {
    pub time: c_ulong,
    pub screen: Id,
    pub name: *mut c_char,
    pub name_long: c_int,
    pub wide_mm: c_ulong,
    pub high_mm: c_ulong,
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;
    use std::mem::offset_of;

    /// As a C compiler lays them out by the headers of X.
    #[test]
    #[rustfmt::skip]
    fn structures_are_those_of_the_headers() {
        for (at, (ours, theirs)) in [
            (size_of::<Event>(), 192),
            (offset_of!(KeyEvent, window), 32),
            (offset_of!(KeyEvent, time), 56),
            (offset_of!(KeyEvent, x), 64),
            (offset_of!(KeyEvent, state), 80),
            (offset_of!(KeyEvent, code), 84),
            (size_of::<KeyEvent>(), 96),
            (offset_of!(FocusEvent, mode), 40),
            (offset_of!(FocusEvent, detail), 44),
            (offset_of!(ConfigureEvent, window), 40),
            (offset_of!(ConfigureEvent, x), 48),
            (offset_of!(ConfigureEvent, wide), 56),
            (offset_of!(ConfigureEvent, above), 72),
            (offset_of!(PropertyEvent, atom), 40),
            (offset_of!(PropertyEvent, state), 56),
            (offset_of!(SelectionClearEvent, selection), 40),
            (offset_of!(SelectionRequestEvent, requestor), 40),
            (offset_of!(SelectionRequestEvent, property), 64),
            (offset_of!(SelectionRequestEvent, time), 72),
            (offset_of!(SelectionEvent, requestor), 32),
            (offset_of!(SelectionEvent, property), 56),
            (offset_of!(MessageEvent, what), 40),
            (offset_of!(MessageEvent, format), 48),
            (offset_of!(MessageEvent, with), 56),
            (offset_of!(Cookie, extension), 32),
            (offset_of!(Cookie, event), 36),
            (offset_of!(Cookie, data), 48),
            (offset_of!(KeysStateEvent, which), 40),
            (offset_of!(KeysStateEvent, held), 68),
            (size_of::<KeysState>(), 18),
            (offset_of!(KeysState, held), 6),
            (size_of::<Visual>(), 64),
            (offset_of!(Visual, depth), 20),
            (offset_of!(Visual, class), 24),
            (size_of::<Wishes>(), 112),
            (offset_of!(Wishes, events), 72),
            (offset_of!(Wishes, colormap), 96),
            (size_of::<Paint>(), 16),
            (size_of::<Point>(), 4),
            (size_of::<Mask>(), 16),
            (offset_of!(Mask, bits), 8),
            (size_of::<Device>(), 40),
            (offset_of!(Device, count), 28),
            (offset_of!(Device, classes), 32),
            (size_of::<Axis>(), 56),
            (offset_of!(Axis, value), 40),
            (size_of::<ScrollAxis>(), 32),
            (offset_of!(ScrollAxis, way), 12),
            (offset_of!(ScrollAxis, step), 16),
            (offset_of!(HandEvent, event), 36),
            (offset_of!(HandEvent, time), 40),
            (offset_of!(HandEvent, source), 52),
            (offset_of!(HandEvent, detail), 56),
            (offset_of!(HandEvent, window), 72),
            (offset_of!(HandEvent, x), 104),
            (offset_of!(HandEvent, flags), 120),
            (offset_of!(HandEvent, buttons), 128),
            (offset_of!(HandEvent, axes), 144),
            (size_of::<AllScreens>(), 64),
            (offset_of!(AllScreens, modes), 56),
            (size_of::<Mode>(), 80),
            (offset_of!(Mode, clock), 16),
            (size_of::<Screen>(), 64),
            (offset_of!(Screen, mode), 24),
            (offset_of!(Screen, outputs), 40),
            (offset_of!(Output, wide_mm), 32),
        ].into_iter().enumerate() {
            assert_eq!(ours, theirs, "the {at}th");
        }
    }
}
