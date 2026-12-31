//! What Android offers a program without Java of its own (`<android/native_activity.h>` and what belongs to it).

use std::ffi::{c_char, c_int, c_void};

pub type Handle = *mut c_void;
type Told = Option<unsafe extern "C" fn(*mut Activity)>;
type ToldOf = Option<unsafe extern "C" fn(*mut Activity, Handle)>;

/// `ANativeActivity`.
#[repr(C)]
pub struct Activity {
    pub told: *mut Callbacks,
    /// Java's machine, and what the activity is to it.
    pub machine: Handle,
    pub table: Handle,
    pub object: Handle,
    pub files: *const c_char,
    pub more_files: *const c_char,
    pub sdk: i32,
    pub ours: Handle,
    pub assets: Handle,
    pub obb: *const c_char,
}
/// `ANativeActivityCallbacks`: what it tells, on Java's main thread.
#[repr(C)]
pub struct Callbacks {
    pub start: Told,
    pub resume: Told,
    pub save: Option<unsafe extern "C" fn(*mut Activity, *mut usize) -> Handle>,
    pub pause: Told,
    pub stop: Told,
    pub destroy: Told,
    pub focus: Option<unsafe extern "C" fn(*mut Activity, c_int)>,
    pub window: ToldOf,
    pub window_resized: ToldOf,
    pub window_redraw: ToldOf,
    pub window_gone: ToldOf,
    pub queue: ToldOf,
    pub queue_gone: ToldOf,
    pub content: Option<unsafe extern "C" fn(*mut Activity, *const Rect)>,
    pub configuration: Told,
    pub low_memory: Told,
}
/// `ARect`.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Rect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[link(name = "android")]
unsafe extern "C" {
    pub fn ALooper_prepare(how: c_int) -> Handle;
    pub fn ALooper_acquire(looper: Handle);
    pub fn ALooper_wake(looper: Handle);
    pub fn ALooper_pollOnce(
        time: c_int,
        file: *mut c_int,
        events: *mut c_int,
        data: *mut Handle,
    ) -> c_int;

    pub fn AInputQueue_attachLooper(
        queue: Handle,
        looper: Handle,
        name: c_int,
        call: Handle,
        data: Handle,
    );
    pub fn AInputQueue_detachLooper(queue: Handle);
    pub fn AInputQueue_getEvent(queue: Handle, event: *mut Handle) -> i32;
    pub fn AInputQueue_preDispatchEvent(queue: Handle, event: Handle) -> i32;
    pub fn AInputQueue_finishEvent(queue: Handle, event: Handle, is_done: c_int);

    pub fn AInputEvent_getType(event: Handle) -> i32;
    pub fn AInputEvent_getDeviceId(event: Handle) -> i32;
    pub fn AInputEvent_getSource(event: Handle) -> i32;
    pub fn AKeyEvent_getAction(event: Handle) -> i32;
    pub fn AKeyEvent_getKeyCode(event: Handle) -> i32;
    pub fn AKeyEvent_getMetaState(event: Handle) -> i32;
    pub fn AMotionEvent_getAction(event: Handle) -> i32;
    pub fn AMotionEvent_getMetaState(event: Handle) -> i32;
    pub fn AMotionEvent_getButtonState(event: Handle) -> i32;
    pub fn AMotionEvent_getPointerCount(event: Handle) -> usize;
    pub fn AMotionEvent_getPointerId(event: Handle, at: usize) -> i32;
    pub fn AMotionEvent_getX(event: Handle, at: usize) -> f32;
    pub fn AMotionEvent_getY(event: Handle, at: usize) -> f32;
    pub fn AMotionEvent_getPressure(event: Handle, at: usize) -> f32;
    pub fn AMotionEvent_getAxisValue(event: Handle, axis: i32, at: usize) -> f32;

    pub fn ANativeWindow_acquire(window: Handle);
    pub fn ANativeWindow_release(window: Handle);
    pub fn ANativeWindow_getWidth(window: Handle) -> i32;
    pub fn ANativeWindow_getHeight(window: Handle) -> i32;
    pub fn ANativeWindow_setBuffersGeometry(window: Handle, w: i32, h: i32, format: i32) -> i32;

    pub fn ANativeActivity_finish(activity: *mut Activity);

    pub fn malloc(long: usize) -> Handle;

    pub fn AConfiguration_new() -> Handle;
    pub fn AConfiguration_delete(configuration: Handle);
    pub fn AConfiguration_fromAssetManager(configuration: Handle, assets: Handle);
    pub fn AConfiguration_getDensity(configuration: Handle) -> i32;
}

/// Numbers of `<android/input.h>` and `<android/looper.h>` that are used here.
#[rustfmt::skip]
pub mod is {
    use std::ffi::c_int;

    pub const KEY_EVENT: i32 = 1;
    pub const MOTION_EVENT: i32 = 2;
    pub const KEY_DOWN: i32 = 0;
    pub const KEY_UP: i32 = 1;

    pub const DOWN: i32 = 0;
    pub const UP: i32 = 1;
    pub const MOVE: i32 = 2;
    pub const CANCEL: i32 = 3;
    pub const POINTER_DOWN: i32 = 5;
    pub const POINTER_UP: i32 = 6;
    pub const HOVER_MOVE: i32 = 7;
    pub const SCROLL: i32 = 8;
    pub const HOVER_ENTER: i32 = 9;
    pub const HOVER_EXIT: i32 = 10;
    pub const BUTTON_PRESS: i32 = 11;
    pub const BUTTON_RELEASE: i32 = 12;
    pub const WHEEL_DOWN: i32 = 9;
    pub const WHEEL_ACROSS: i32 = 10;

    /// What sticks and pads for games are; Android makes arrows of them for whoever does not take them.
    pub const GAME_PAD: i32 = 0x10;
    pub const MOUSE: i32 = 0x2002;

    pub const SHIFT: i32 = 0x1;
    pub const ALT: i32 = 0x2;
    pub const CTRL: i32 = 0x1000;

    /// Files are told by a name, and not by a call.
    pub const WITH_NAMES: c_int = 1;
}
