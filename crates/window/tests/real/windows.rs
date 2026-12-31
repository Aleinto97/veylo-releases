//! Somebody at a computer with Windows.

use std::ffi::c_void;

#[link(name = "user32")]
unsafe extern "system" {
    fn PostMessageW(window: *mut c_void, what: u32, first: usize, second: isize) -> i32;
    fn GetClientRect(window: *mut c_void, rect: *mut [i32; 4]) -> i32;
    fn GetWindowRect(window: *mut c_void, rect: *mut [i32; 4]) -> i32;
    fn GetSystemMetrics(which: i32) -> i32;
    fn SetWindowPos(
        window: *mut c_void,
        after: *mut c_void,
        x: i32,
        y: i32,
        wide: i32,
        high: i32,
        how: u32,
    ) -> i32;
}
fn post(window: usize, what: u32, first: usize, second: isize) {
    let window = std::ptr::without_provenance_mut(window);
    // SAFETY: a message with nothing but numbers.
    assert_ne!(unsafe { PostMessageW(window, what, first, second) }, 0);
}
/// A key and what it writes; a letter that comes in two halves; the pointer, its button, the wheel.
pub fn play(window: usize) {
    post(window, 0x100, 0x41, 0x001e_0001);
    post(window, 0x102, 0x61, 0x001e_0001);
    post(window, 0x101, 0x41, 0xc01e_0001_u32 as i32 as isize);
    post(window, 0x102, 0xd83d, 0);
    post(window, 0x102, 0xde00, 0);
    post(window, 0x100, 0x25, 0x014b_0001);
    post(window, 0x200, 0, 50 << 16 | 30);
    post(window, 0x201, 1, 50 << 16 | 30);
    post(window, 0x202, 0, 50 << 16 | 30);
    post(window, 0x20a, 240 << 16, 0);
}
pub fn close(window: usize) {
    post(window, 0x10, 0, 0);
}
/// In pixels.
pub fn inside(window: usize) -> [i32; 2] {
    let mut rect = [0; 4];
    // SAFETY: a place for it.
    unsafe { GetClientRect(std::ptr::without_provenance_mut(window), &mut rect) };
    [rect[2], rect[3]]
}
pub fn outside(window: usize) -> [i32; 2] {
    let mut rect = [0; 4];
    // SAFETY: a place for it.
    unsafe { GetWindowRect(std::ptr::without_provenance_mut(window), &mut rect) };
    [rect[2] - rect[0], rect[3] - rect[1]]
}
pub fn is_full(window: usize) -> bool {
    // SAFETY: a plain call.
    let screen = [0, 1].map(|which| unsafe { GetSystemMetrics(which) });
    inside(window) == screen
}
/// With all that is around it.
pub fn resize(window: usize, [wide, high]: [i32; 2]) {
    let window = std::ptr::without_provenance_mut(window);
    // SAFETY: a window of this process.
    unsafe { SetWindowPos(window, std::ptr::null_mut(), 0, 0, wide, high, 2 | 4) };
}
