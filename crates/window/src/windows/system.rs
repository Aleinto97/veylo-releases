//! What Windows itself offers for windows (`<winuser.h>`, `<imm.h>`, `<shellapi.h>` and what belongs to them).

use std::ffi::c_void;

pub type Handle = *mut c_void;
pub type Hear = unsafe extern "system" fn(Handle, u32, usize, isize) -> isize;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}
impl Rect {
    pub fn size(&self) -> [i32; 2] {
        [self.right - self.left, self.bottom - self.top]
    }
}
/// `WNDCLASSEXW`
#[repr(C)]
pub struct Class {
    pub long: u32,
    pub style: u32,
    pub hear: Hear,
    pub more: i32,
    pub more_each: i32,
    pub program: Handle,
    pub icon: Handle,
    pub cursor: Handle,
    pub ground: Handle,
    pub menu: *const u16,
    pub name: *const u16,
    pub small_icon: Handle,
}
/// `CREATESTRUCTW`, of which only its beginning is looked at.
#[repr(C)]
pub struct Made {
    pub with: *mut c_void,
}
/// `MSG`
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Message {
    pub window: Handle,
    pub what: u32,
    pub first: usize,
    pub second: isize,
    pub time: u32,
    pub at: Point,
}
/// `MINMAXINFO`
#[repr(C)]
pub struct Limits {
    pub nothing: Point,
    pub most: Point,
    pub at: Point,
    pub least_track: Point,
    pub most_track: Point,
}
/// `MONITORINFO`
#[repr(C)]
#[derive(Default)]
pub struct Monitor {
    pub long: u32,
    pub all: Rect,
    /// Without the bar of the programs.
    pub free: Rect,
    pub how: u32,
}
/// `WINDOWPLACEMENT`
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Placement {
    pub long: u32,
    pub how: u32,
    pub show: u32,
    pub least: Point,
    pub most: Point,
    pub at: Rect,
}
/// `TRACKMOUSEEVENT`
#[repr(C)]
pub struct Track {
    pub long: u32,
    pub how: u32,
    pub window: Handle,
    pub time: u32,
}
/// `FLASHWINFO`
#[repr(C)]
pub struct Flash {
    pub long: u32,
    pub window: Handle,
    pub how: u32,
    pub times: u32,
    pub each: u32,
}
/// `POINTER_INFO`
#[repr(C)]
pub struct Pointer {
    pub kind: u32,
    pub id: u32,
    pub frame: u32,
    pub how: u32,
    pub device: Handle,
    pub window: Handle,
    pub at: Point,
    pub at_fine: Point,
    pub at_raw: Point,
    pub at_fine_raw: Point,
    pub time: u32,
    pub many: u32,
    pub data: i32,
    pub keys: u32,
    pub count: u64,
    pub change: u32,
}
/// `COMPOSITIONFORM`
#[repr(C)]
pub struct Draft {
    pub how: u32,
    pub at: Point,
    pub area: Rect,
}
/// `CANDIDATEFORM`
#[repr(C)]
pub struct Choices {
    pub index: u32,
    pub how: u32,
    pub at: Point,
    pub area: Rect,
}

/// What a window is told (`WM_...`).
pub mod told {
    pub const MADE_FIRST: u32 = 0x81;
    pub const DESTROYED: u32 = 0x02;
    pub const SIZE: u32 = 0x05;
    pub const FOCUS: u32 = 0x07;
    pub const FOCUS_GONE: u32 = 0x08;
    pub const PAINT: u32 = 0x0f;
    pub const CLOSE: u32 = 0x10;
    pub const LOGS_OUT: u32 = 0x16;
    pub const SETTING: u32 = 0x1a;
    pub const CURSOR: u32 = 0x20;
    pub const LIMITS: u32 = 0x24;
    pub const SCREENS: u32 = 0x7e;
    pub const LANGUAGE: u32 = 0x51;
    pub const KEY_DOWN: u32 = 0x100;
    pub const KEY_UP: u32 = 0x101;
    pub const CHARACTER: u32 = 0x102;
    pub const SYSTEM_KEY_DOWN: u32 = 0x104;
    pub const SYSTEM_KEY_UP: u32 = 0x105;
    pub const SYSTEM_CHARACTER: u32 = 0x106;
    pub const DRAFT_BEGINS: u32 = 0x10d;
    pub const DRAFT_ENDS: u32 = 0x10e;
    pub const DRAFT: u32 = 0x10f;
    pub const COMMAND: u32 = 0x112;
    pub const MOVE: u32 = 0x200;
    pub const LEFT_DOWN: u32 = 0x201;
    pub const LEFT_UP: u32 = 0x202;
    pub const LEFT_TWICE: u32 = 0x203;
    pub const RIGHT_DOWN: u32 = 0x204;
    pub const RIGHT_UP: u32 = 0x205;
    pub const RIGHT_TWICE: u32 = 0x206;
    pub const MIDDLE_DOWN: u32 = 0x207;
    pub const MIDDLE_UP: u32 = 0x208;
    pub const MIDDLE_TWICE: u32 = 0x209;
    pub const WHEEL: u32 = 0x20a;
    pub const OTHER_UP: u32 = 0x20c;
    pub const OTHER_TWICE: u32 = 0x20d;
    pub const WHEEL_ACROSS: u32 = 0x20e;
    pub const CAPTURE_GONE: u32 = 0x215;
    pub const SIZING_BEGINS: u32 = 0x231;
    pub const SIZING_ENDS: u32 = 0x232;
    pub const DROPPED: u32 = 0x233;
    pub const POINTER_MOVED: u32 = 0x245;
    pub const POINTER_DOWN: u32 = 0x246;
    pub const POINTER_UP: u32 = 0x247;
    pub const POINTER_LEFT: u32 = 0x24a;
    pub const POINTER_LOST: u32 = 0x24c;
    pub const DRAFT_SHOWN: u32 = 0x281;
    pub const LEFT: u32 = 0x2a3;
    pub const SCALE: u32 = 0x2e0;
    /// Our own: there are orders.
    pub const ORDERS: u32 = 0x8001;
}

macro_rules! system {
    ($($library:literal { $($(#[$doc:meta])* $name:ident = $real:literal ($($of:ty),*) $(-> $out:ty)?;)* })*) => {
        $(#[link(name = $library)]
        unsafe extern "system" { $(
            $(#[$doc])*
            #[link_name = $real]
            pub fn $name($(_: $of),*) $(-> $out)?;
        )* })*
    };
}
system! {
    "user32" {
        register = "RegisterClassExW"(*const Class) -> u16;
        make = "CreateWindowExW"(u32, *const u16, *const u16, u32, i32, i32, i32, i32, Handle, Handle, Handle, *mut c_void) -> Handle;
        destroy = "DestroyWindow"(Handle) -> i32;
        hear_default = "DefWindowProcW"(Handle, u32, usize, isize) -> isize;
        next_message = "GetMessageW"(*mut Message, Handle, u32, u32) -> i32;
        translate = "TranslateMessage"(*const Message) -> i32;
        dispatch = "DispatchMessageW"(*const Message) -> isize;
        post = "PostMessageW"(Handle, u32, usize, isize) -> i32;
        post_end = "PostQuitMessage"(i32);
        /// (On 32 bits there is only the one without `Ptr`; Veylo is made for 64.)
        set_number = "SetWindowLongPtrW"(Handle, i32, isize) -> isize;
        number = "GetWindowLongPtrW"(Handle, i32) -> isize;
        show = "ShowWindow"(Handle, i32) -> i32;
        place = "SetWindowPos"(Handle, Handle, i32, i32, i32, i32, u32) -> i32;
        placement = "GetWindowPlacement"(Handle, *mut Placement) -> i32;
        set_placement = "SetWindowPlacement"(Handle, *const Placement) -> i32;
        inner = "GetClientRect"(Handle, *mut Rect) -> i32;
        outer = "GetWindowRect"(Handle, *mut Rect) -> i32;
        is_large = "IsZoomed"(Handle) -> i32;
        to_front = "SetForegroundWindow"(Handle) -> i32;
        front = "GetForegroundWindow"() -> Handle;
        press = "keybd_event"(u8, u8, u32, usize);
        flash = "FlashWindowEx"(*const Flash) -> i32;
        with_frame = "AdjustWindowRectEx"(*mut Rect, u32, i32, u32) -> i32;
        monitor_of = "MonitorFromWindow"(Handle, u32) -> Handle;
        monitor = "GetMonitorInfoW"(Handle, *mut Monitor) -> i32;
        capture = "SetCapture"(Handle) -> Handle;
        release = "ReleaseCapture"() -> i32;
        track = "TrackMouseEvent"(*mut Track) -> i32;
        cursor = "LoadCursorW"(Handle, *const u16) -> Handle;
        set_cursor = "SetCursor"(Handle) -> Handle;
        cursor_at = "GetCursorPos"(*mut Point) -> i32;
        window_at = "WindowFromPoint"(Point) -> Handle;
        to_inside = "ScreenToClient"(Handle, *mut Point) -> i32;
        image = "LoadImageW"(Handle, *const u16, u32, i32, i32, u32) -> Handle;
        metric = "GetSystemMetrics"(i32) -> i32;
        key_state = "GetKeyState"(i32) -> i16;
        keys = "GetKeyboardState"(*mut u8) -> i32;
        layout = "GetKeyboardLayout"(u32) -> Handle;
        key_of = "VkKeyScanExW"(u16, Handle) -> i16;
        map_key = "MapVirtualKeyW"(u32, u32) -> u32;
        write_key = "ToUnicode"(u32, u32, *const u8, *mut u16, i32, u32) -> i32;
        pointer = "GetPointerInfo"(u32, *mut Pointer) -> i32;
        open_clipboard = "OpenClipboard"(Handle) -> i32;
        close_clipboard = "CloseClipboard"() -> i32;
        empty_clipboard = "EmptyClipboard"() -> i32;
        put_clipboard = "SetClipboardData"(u32, Handle) -> Handle;
        get_clipboard = "GetClipboardData"(u32) -> Handle;
    }
    "gdi32" {
        stock = "GetStockObject"(i32) -> Handle;
    }
    "kernel32" {
        program = "GetModuleHandleW"(*const u16) -> Handle;
        event = "CreateEventW"(*const c_void, i32, i32, *const u16) -> Handle;
        set_event = "SetEvent"(Handle) -> i32;
        timer = "CreateWaitableTimerExW"(*const c_void, *const u16, u32, u32) -> Handle;
        set_timer = "SetWaitableTimer"(Handle, *const i64, i32, *const c_void, *const c_void, i32) -> i32;
        wait = "WaitForSingleObject"(Handle, u32) -> u32;
        wait_any = "WaitForMultipleObjects"(u32, *const Handle, i32, u32) -> u32;
        close = "CloseHandle"(Handle) -> i32;
        memory = "GlobalAlloc"(u32, usize) -> Handle;
        memory_free = "GlobalFree"(Handle) -> Handle;
        memory_lock = "GlobalLock"(Handle) -> *mut c_void;
        memory_unlock = "GlobalUnlock"(Handle) -> i32;
        memory_size = "GlobalSize"(Handle) -> usize;
    }
    "imm32" {
        words = "ImmGetContext"(Handle) -> Handle;
        words_done = "ImmReleaseContext"(Handle, Handle) -> i32;
        words_of = "ImmAssociateContextEx"(Handle, Handle, u32) -> i32;
        words_text = "ImmGetCompositionStringW"(Handle, u32, *mut c_void, u32) -> i32;
        words_place = "ImmSetCompositionWindow"(Handle, *const Draft) -> i32;
        words_choices = "ImmSetCandidateWindow"(Handle, *const Choices) -> i32;
        words_say = "ImmNotifyIME"(Handle, u32, u32, u32) -> i32;
    }
    "shell32" {
        take_files = "DragAcceptFiles"(Handle, i32);
        file = "DragQueryFileW"(Handle, u32, *mut u16, u32) -> u32;
        files_done = "DragFinish"(Handle);
    }
    "dwmapi" {
        set_look = "DwmSetWindowAttribute"(Handle, u32, *const c_void, u32) -> i32;
    }
    "ole32" {
        objects_begin = "CoInitializeEx"(*const c_void, u32) -> i32;
        objects_end = "CoUninitialize"();
        object = "CoCreateInstance"(*const veylo_base::com::Guid, Handle, u32, *const veylo_base::com::Guid, *mut *mut c_void) -> i32;
    }
    "advapi32" {
        setting = "RegGetValueW"(Handle, *const u16, *const u16, u32, *mut u32, *mut c_void, *mut u32) -> i32;
    }
}

/// A text as Windows wants it.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}
/// A number where the name of something would be.
pub fn numbered(number: u16) -> *const u16 {
    std::ptr::without_provenance(usize::from(number))
}
/// Something of the system's that can be waited for.
#[derive(Debug)]
pub struct Waited(Handle);
// SAFETY: a number that any thread may use.
unsafe impl Send for Waited {}
// SAFETY: as above.
unsafe impl Sync for Waited {}
impl Waited {
    /// # Safety
    /// It is ours to close, or nothing.
    pub unsafe fn new(handle: Handle) -> Option<Self> {
        (!handle.is_null()).then_some(Self(handle))
    }
    pub fn raw(&self) -> Handle {
        self.0
    }
    /// Whether it came within so many milliseconds.
    pub fn comes(&self, most: u32) -> bool {
        // SAFETY: it is open.
        unsafe { wait(self.0, most) == 0 }
    }
}
impl Drop for Waited {
    fn drop(&mut self) {
        // SAFETY: open, and ours.
        unsafe { close(self.0) };
    }
}
/// Something rung by one thread and waited for by another. Once it was heard it is silent again.
#[derive(Debug)]
pub struct Bell(Waited);
impl Bell {
    pub fn new() -> Result<Self, String> {
        // SAFETY: a plain call.
        let bell = unsafe { Waited::new(event(std::ptr::null(), 0, 0, std::ptr::null())) };
        bell.map(Self)
            .ok_or_else(|| std::io::Error::last_os_error().to_string())
    }
    pub fn ring(&self) {
        // SAFETY: it is open.
        unsafe { set_event(self.0.raw()) };
    }
    pub fn waited(&self) -> &Waited {
        &self.0
    }
}

/// How large a point is on a window's screen, which older ones of Windows 10 cannot tell.
#[derive(Clone, Copy)]
pub struct Scales {
    of_window: Option<unsafe extern "system" fn(Handle) -> u32>,
    of_system: Option<unsafe extern "system" fn() -> u32>,
    with_frame: Option<unsafe extern "system" fn(*mut Rect, u32, i32, u32, u32) -> i32>,
}
/// Dots to an inch where a point is a pixel.
pub const PLAIN: u32 = 96;
impl Scales {
    /// Has the system leave every window as it is painted, whatever the screen.
    pub fn begin() -> Self {
        // SAFETY: open already, and functions with these signatures.
        unsafe {
            let Ok(user) = veylo_base::library::Library::open("user32.dll") else {
                return Self {
                    of_window: None,
                    of_system: None,
                    with_frame: None,
                };
            };
            let aware: Result<unsafe extern "system" fn(isize) -> i32, _> =
                user.get("SetProcessDpiAwarenessContext");
            // (For each screen, second edition; the first one.)
            let is_done = aware.is_ok_and(|aware| [-4, -3].into_iter().any(|how| aware(how) != 0));
            if !is_done {
                if let Ok(aware) =
                    user.get::<unsafe extern "system" fn() -> i32>("SetProcessDPIAware")
                {
                    aware();
                }
            }
            Self {
                of_window: user.get("GetDpiForWindow").ok(),
                of_system: user.get("GetDpiForSystem").ok(),
                with_frame: user.get("AdjustWindowRectExForDpi").ok(),
            }
        }
    }
    pub fn system(self) -> u32 {
        // SAFETY: a plain call.
        self.of_system.map_or(PLAIN, |scale| unsafe { scale() })
    }
    pub fn window(self, window: Handle) -> u32 {
        // SAFETY: a plain call about a window.
        let scale = self.of_window.map(|scale| unsafe { scale(window) });
        scale.filter(|scale| *scale > 0).unwrap_or(self.system())
    }
    /// How large a window is whose inside is so large.
    pub fn outer(self, inside: [i32; 2], style: u32, more: u32, scale: u32) -> [i32; 2] {
        let mut rect = Rect {
            right: inside[0],
            bottom: inside[1],
            ..Rect::default()
        };
        // SAFETY: a place for it.
        unsafe {
            match self.with_frame {
                Some(frame) => frame(&mut rect, style, 0, more, scale),
                None => with_frame(&mut rect, style, 0, more),
            };
        }
        rect.size()
    }
}
