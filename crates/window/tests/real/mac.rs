//! Somebody at a Mac.

use std::ptr::null_mut;

use veylo_base::msg;
use veylo_base::objc::{class, text, Id};

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Rect([f64; 4]);
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Point([f64; 2]);

/// (What the app knows is the inside of the window: its view.)
fn window(view: usize) -> Id {
    // SAFETY: the test's own view, on the main thread.
    unsafe {
        msg!(
            Id,
            std::ptr::without_provenance_mut::<std::ffi::c_void>(view),
            c"window"
        )
    }
}
fn post(event: Id) {
    // SAFETY: an event of the system's, on the main thread.
    unsafe {
        let app = msg!(Id, class(c"NSApplication"), c"sharedApplication");
        msg!((), app, c"postEvent:atStart:", Id: event, i8: 0);
    }
}
fn key(view: usize, is_down: bool, code: u16, writes: &str) {
    // SAFETY: plain messages, on the main thread.
    unsafe {
        let number = msg!(isize, window(view), c"windowNumber");
        post(msg!(
            Id, class(c"NSEvent"),
            c"keyEventWithType:location:modifierFlags:timestamp:windowNumber:context:characters:charactersIgnoringModifiers:isARepeat:keyCode:",
            usize: if is_down { 10 } else { 11 }, Point: Point::default(), usize: 0, f64: 0.0, isize: number,
            Id: null_mut(), Id: text(writes), Id: text(writes), i8: 0, u16: code,
        ));
    }
}
fn mouse(view: usize, kind: usize, at: [f64; 2]) {
    // SAFETY: as above.
    unsafe {
        let number = msg!(isize, window(view), c"windowNumber");
        post(msg!(
            Id, class(c"NSEvent"),
            c"mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:",
            usize: kind, Point: Point(at), usize: 0, f64: 0.0, isize: number, Id: null_mut(),
            isize: 0, isize: 1, f32: 1.0,
        ));
    }
}
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateScrollWheelEvent2(
        source: Id,
        units: u32,
        wheels: u32,
        first: i32,
        second: i32,
        third: i32,
    ) -> Id;
}
/// A key and what it writes; an emoji that no key has; an arrow; the pointer, its button, the wheel.
pub fn play(view: usize) {
    key(view, true, 0, "a");
    key(view, false, 0, "a");
    // SAFETY: the view takes what an input method writes, on the main thread. (`NSNotFound`: in no other's place.)
    unsafe {
        let view = std::ptr::without_provenance_mut::<std::ffi::c_void>(view);
        let nowhere = [isize::MAX as usize, 0];
        msg!((), view, c"insertText:replacementRange:", Id: text("😀"), [usize; 2]: nowhere);
    }
    key(view, true, 0x7b, "\u{f702}");
    // (The left button goes down and up.)
    mouse(view, 1, [30.0, 50.0]);
    mouse(view, 2, [30.0, 50.0]);
    // SAFETY: an event of the system's, given to the view. (Two lines up.)
    unsafe {
        let made = CGEventCreateScrollWheelEvent2(null_mut(), 1, 1, 2, 0, 0);
        let event = msg!(Id, class(c"NSEvent"), c"eventWithCGEvent:", Id: made);
        let view = std::ptr::without_provenance_mut::<std::ffi::c_void>(view);
        msg!((), view, c"scrollWheel:", Id: event);
    }
}
pub fn close(view: usize) {
    // SAFETY: as somebody who presses the red button.
    unsafe { msg!((), window(view), c"performClose:", Id: null_mut()) };
}
/// In pixels.
pub fn inside(view: usize) -> [i32; 2] {
    // SAFETY: questions about a window of this process, on the main thread.
    unsafe {
        let scale = msg!(f64, window(view), c"backingScaleFactor");
        let view = std::ptr::without_provenance_mut::<std::ffi::c_void>(view);
        let Rect([_, _, wide, high]) = msg!(Rect, view, c"bounds");
        [wide, high].map(|side| (side * scale) as i32)
    }
}
/// In points.
pub fn outside(view: usize) -> [i32; 2] {
    // SAFETY: as above.
    let Rect([_, _, wide, high]) = unsafe { msg!(Rect, window(view), c"frame") };
    [wide as i32, high as i32]
}
pub fn is_full(view: usize) -> bool {
    // SAFETY: as above.
    unsafe { msg!(usize, window(view), c"styleMask") & 1 << 14 != 0 }
}
/// With all that is around it.
pub fn resize(view: usize, [wide, high]: [i32; 2]) {
    // SAFETY: a window of this process, on the main thread.
    unsafe {
        let window = window(view);
        let Rect([x, y, ..]) = msg!(Rect, window, c"frame");
        // (As a hand would: no smaller than it may be.)
        let Point([least_wide, least_high]) = msg!(Point, window, c"contentMinSize");
        let least = msg!(Rect, window, c"frameRectForContentRect:", Rect: Rect([0.0, 0.0, least_wide, least_high]));
        let size = [
            f64::from(wide).max(least.0[2]),
            f64::from(high).max(least.0[3]),
        ];
        let frame = Rect([x, y, size[0], size[1]]);
        msg!((), window, c"setFrame:display:", Rect: frame, i8: 1);
    }
}
