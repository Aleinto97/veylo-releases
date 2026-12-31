//! What the player asks Windows itself, beside its graphics, its decoders and its sound.

use std::ffi::c_void;

/// `HWND`, `HANDLE` and their like.
pub type Handle = *mut c_void;

/// `RECT`
pub use veylo_base::graphics::Place;

/// `DISPLAYCONFIG_DEVICE_INFO_HEADER`
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Asked {
    pub what: i32,
    pub long: u32,
    pub adapter: [u32; 2],
    pub id: u32,
}
/// `DISPLAYCONFIG_SOURCE_DEVICE_NAME`
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ScreenName {
    pub asked: Asked,
    pub name: [u16; 32],
}
/// `DISPLAYCONFIG_SDR_WHITE_LEVEL`
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ScreenWhite {
    pub asked: Asked,
    pub level: u32,
}
/// `DISPLAYCONFIG_PATH_INFO`: from a picture of the desktop to a screen, each an adapter and a number on it, and more
/// that is of no use here.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Way {
    pub from_adapter: [u32; 2],
    pub from: u32,
    pub from_more: [u32; 2],
    pub to_adapter: [u32; 2],
    pub to: u32,
    pub to_more: [u32; 9],
    pub how: u32,
}
/// `DISPLAYCONFIG_MODE_INFO`, which nobody looks into.
#[repr(C, align(8))]
#[derive(Clone, Copy)]
pub struct Mode(pub [u8; 64]);

#[link(name = "user32")]
extern "system" {
    pub fn GetClientRect(window: Handle, place: *mut Place) -> i32;
    pub fn GetWindowRect(window: Handle, place: *mut Place) -> i32;
    pub fn IsWindow(window: Handle) -> i32;
    #[cfg(target_pointer_width = "64")]
    pub fn SetClassLongPtrW(window: Handle, which: i32, value: isize) -> usize;
    pub fn GetDisplayConfigBufferSizes(how: u32, ways: *mut u32, modes: *mut u32) -> i32;
    pub fn QueryDisplayConfig(
        how: u32,
        many_ways: *mut u32,
        ways: *mut Way,
        many_modes: *mut u32,
        modes: *mut Mode,
        topology: *mut c_void,
    ) -> i32;
    pub fn DisplayConfigGetDeviceInfo(what: *mut Asked) -> i32;
}
#[link(name = "gdi32")]
extern "system" {
    pub fn GetStockObject(which: i32) -> Handle;
}
#[link(name = "dwmapi")]
extern "system" {
    pub fn DwmGetWindowAttribute(window: Handle, which: u32, to: *mut c_void, long: u32) -> i32;
}
#[link(name = "kernel32")]
extern "system" {
    pub fn CloseHandle(handle: Handle) -> i32;
    pub fn WaitForSingleObjectEx(handle: Handle, milliseconds: u32, may_be_called: i32) -> u32;
    pub fn GetCurrentThread() -> Handle;
    pub fn SetThreadPriority(thread: Handle, how: i32) -> i32;
    pub fn GetDiskFreeSpaceExW(
        folder: *const u16,
        ours: *mut u64,
        all: *mut u64,
        free: *mut u64,
    ) -> i32;
    pub fn QueryPerformanceCounter(ticks: *mut i64) -> i32;
    pub fn QueryPerformanceFrequency(in_a_second: *mut i64) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    pub fn CoInitializeEx(reserved: *mut c_void, how: u32) -> i32;
    pub fn CoTaskMemFree(memory: *mut c_void);
}

/// Where a window is on the desktop, or how large it is inside.
pub fn place_of(window: Handle, is_inside: bool) -> Option<Place> {
    let mut place = Place::default();
    let ask = if is_inside {
        GetClientRect
    } else {
        GetWindowRect
    };
    // SAFETY: a place for the answer; the system looks whether there is such a window.
    (unsafe { ask(window, &mut place) } != 0).then_some(place)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn everything_is_as_long_as_the_system_has_it() {
        assert_eq!(size_of::<Asked>(), 20);
        assert_eq!(size_of::<ScreenName>(), 84);
        assert_eq!(size_of::<ScreenWhite>(), 24);
        assert_eq!(size_of::<Way>(), 72);
        assert_eq!(size_of::<Mode>(), 64);
    }
}
