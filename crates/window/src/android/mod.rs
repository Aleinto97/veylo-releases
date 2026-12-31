//! A window on Android: the activity the system starts the program as, and the thread of ours that lives in it.
//!
//! The system speaks on Java's main thread, which must not wait for long; the app is on another one. What the one was
//! told lies in [`SHARED`], and the other is woken to look at it.

mod keys;
mod system;
mod words;

use std::ffi::{c_int, CStr};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use egui::output::IMEOutput;
use egui::{vec2, Key, Modifiers, MouseWheelSource, PointerButton, TouchPhase, ViewportInfo};
use veylo_base::java;

use self::system::*;
use self::words::Letters;
use crate::due::Due;
use crate::egl::Egl;
use crate::gl::Gl;
use crate::input::{Input, Scrolled, Stroke};
use crate::paint::Painter;
use crate::stage::Stage;
use crate::{Create, Failed, Look};

pub use self::words::{copy, paste};

/// Something of the system's, by where it is.
struct Place(Handle);
// SAFETY: only an address; whoever uses what is there sees to it that it still is.
unsafe impl Send for Place {}

/// What the system told last, and how far we are with it.
struct Shared {
    window: Place,
    is_started: bool,
    is_focused: bool,
    /// The part of the window the system leaves to us (left, top, right, bottom).
    content: [i32; 4],
    /// How large a point is may be another one now.
    is_configured_anew: bool,
    /// So many pictures were asked for, and shown.
    wanted: u64,
    shown: u64,
    /// The window we draw into, and whether we are done for as long as nobody sees us.
    ours: Place,
    has_stopped: bool,
}
static SHARED: Mutex<Shared> = Mutex::new(Shared {
    window: Place(null_mut()),
    is_started: false,
    is_focused: false,
    content: [0; 4],
    is_configured_anew: false,
    wanted: 0,
    shown: 0,
    ours: Place(null_mut()),
    has_stopped: true,
});
/// Our thread went on.
static WENT_ON: Condvar = Condvar::new();
/// Where fingers and keys come from. It is held for as long as something is asked of it.
static QUEUE: Mutex<Place> = Mutex::new(Place(null_mut()));
/// Our thread sleeps in this one.
static LOOPER: AtomicPtr<std::ffi::c_void> = AtomicPtr::new(null_mut());
static ACTIVITY: AtomicPtr<Activity> = AtomicPtr::new(null_mut());

fn shared() -> MutexGuard<'static, Shared> {
    SHARED.lock().unwrap_or_else(PoisonError::into_inner)
}
/// Our thread is to look at what there is.
fn wake() {
    let looper = LOOPER.load(Ordering::Acquire);
    if !looper.is_null() {
        // SAFETY: our thread's, which it has for ever.
        unsafe { ALooper_wake(looper) };
    }
}
/// Tells our thread something, and waits until that is so, at most for `time`.
fn tell(what: impl FnOnce(&mut Shared), time: Duration, is_so: impl Fn(&Shared) -> bool) {
    let mut shared = shared();
    what(&mut shared);
    wake();
    if !time.is_zero() {
        let waited = WENT_ON.wait_timeout_while(shared, time, |shared| !is_so(shared));
        drop(waited);
    }
}
/// Longer than this nobody waits for the other: the system would call us dead.
const PATIENCE: Duration = Duration::from_secs(2);
/// So long the system may wait for a picture in a window that has turned.
const TURN: Duration = Duration::from_millis(250);

// ---------------------------------------------------------------------------------------------------------------------
// What the system says, on its thread

unsafe extern "C" fn start(_: *mut Activity) {
    tell(|shared| shared.is_started = true, Duration::ZERO, |_| true);
}
/// (Android calls an activity "paused" as soon as another one has the focus, though it may well be seen: as the small
/// window a film goes on in, beside another app, under a question of the system's. Only this is the end.)
unsafe extern "C" fn stop(_: *mut Activity) {
    tell(
        |shared| {
            shared.is_started = false;
            shared.has_stopped = false;
        },
        PATIENCE,
        |shared| shared.has_stopped,
    );
}
unsafe extern "C" fn focus(_: *mut Activity, is_focused: c_int) {
    tell(
        |shared| shared.is_focused = is_focused != 0,
        Duration::ZERO,
        |_| true,
    );
}
unsafe extern "C" fn window(_: *mut Activity, window: Handle) {
    // SAFETY: a window that is there; it is ours, too, from now on.
    unsafe { ANativeWindow_acquire(window) };
    tell(
        |shared| shared.window = Place(window),
        Duration::ZERO,
        |_| true,
    );
}
unsafe extern "C" fn window_changed(_: *mut Activity, _: Handle) {
    let mut wanted = 0;
    tell(
        |shared| {
            shared.wanted += 1;
            wanted = shared.wanted;
        },
        Duration::ZERO,
        |_| true,
    );
}
unsafe extern "C" fn window_redraw(_: *mut Activity, _: Handle) {
    // (Until it is shown the system shows the old one, drawn out of shape.)
    let mut shared = shared();
    shared.wanted += 1;
    let wanted = shared.wanted;
    wake();
    let is_late = |shared: &mut Shared| shared.is_started && shared.shown < wanted;
    drop(WENT_ON.wait_timeout_while(shared, TURN, is_late));
}
unsafe extern "C" fn window_gone(_: *mut Activity, window: Handle) {
    tell(
        |shared| shared.window = Place(null_mut()),
        PATIENCE,
        |shared| shared.ours.0 != window,
    );
    // SAFETY: what `window` took.
    unsafe { ANativeWindow_release(window) };
}
unsafe extern "C" fn queue(_: *mut Activity, queue: Handle) {
    let mut ours = QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
    ours.0 = queue;
    attach(&ours);
}
unsafe extern "C" fn queue_gone(_: *mut Activity, queue: Handle) {
    let mut ours = QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
    if ours.0 == queue {
        ours.0 = null_mut();
        // SAFETY: a queue that is there until this returns; nobody else asks anything of it now.
        unsafe { AInputQueue_detachLooper(queue) };
    }
}
/// From now on our thread wakes when something comes into it. (Once there is a thread.)
fn attach(queue: &Place) {
    let looper = LOOPER.load(Ordering::Acquire);
    if !looper.is_null() && !queue.0.is_null() {
        // SAFETY: both are there; a name, and nothing that is to be called.
        unsafe { AInputQueue_attachLooper(queue.0, looper, 1, null_mut(), null_mut()) };
    }
}
unsafe extern "C" fn content(_: *mut Activity, rect: *const Rect) {
    // SAFETY: what comes with the call.
    let rect = unsafe { *rect };
    let content = [rect.left, rect.top, rect.right, rect.bottom];
    tell(|shared| shared.content = content, Duration::ZERO, |_| true);
}
unsafe extern "C" fn configuration(_: *mut Activity) {
    tell(
        |shared| shared.is_configured_anew = true,
        Duration::ZERO,
        |_| true,
    );
}

/// The system begins: it is listened to, and the app gets a thread of its own.
///
/// # Safety
/// `activity` is what `NativeActivity` handed over, on its main thread, and the process ends with it.
pub unsafe fn begin(activity: *mut std::ffi::c_void, main: fn()) {
    let activity: *mut Activity = activity.cast();
    // SAFETY: the caller's.
    unsafe {
        let told = &mut *(*activity).told;
        told.start = Some(start);
        told.stop = Some(stop);
        told.focus = Some(focus);
        told.window = Some(window);
        told.window_resized = Some(window_changed);
        told.window_redraw = Some(window_redraw);
        told.window_gone = Some(window_gone);
        told.queue = Some(queue);
        told.queue_gone = Some(queue_gone);
        told.content = Some(content);
        told.configuration = Some(configuration);
        java::begin((*activity).machine, (*activity).object);
    }
    ACTIVITY.store(activity, Ordering::Release);
    let live = move || {
        // SAFETY: this thread's own, kept for ever: whoever wakes it asks nobody.
        unsafe {
            let looper = ALooper_prepare(is::WITH_NAMES);
            ALooper_acquire(looper);
            LOOPER.store(looper, Ordering::Release);
        }
        attach(&QUEUE.lock().unwrap_or_else(PoisonError::into_inner));
        // (Whoever falls over has said why by now; half a program is none.)
        if std::panic::catch_unwind(main).is_err() {
            std::process::abort();
        }
        // SAFETY: the activity is there until the process ends.
        unsafe { ANativeActivity_finish(ACTIVITY.load(Ordering::Acquire)) };
    };
    let thread = std::thread::Builder::new().name("veylo".into());
    if thread.spawn(live).is_err() {
        std::process::abort();
    }
}
/// The app's own folder.
pub fn files() -> Option<PathBuf> {
    let activity = ACTIVITY.load(Ordering::Acquire);
    // SAFETY: a text of the activity's, or none.
    unsafe {
        let files = activity.as_ref()?.files;
        let files = (!files.is_null()).then(|| CStr::from_ptr(files))?;
        Some(PathBuf::from(std::ffi::OsStr::from_bytes(files.to_bytes())))
    }
}
/// The part of the window the system leaves to us (left, top, right, bottom), in pixels. Nothing until it is known.
pub fn content_rect() -> [i32; 4] {
    shared().content
}
/// Pixels in a point.
fn density() -> f32 {
    let activity = ACTIVITY.load(Ordering::Acquire);
    // SAFETY: made, asked and given back.
    let dots = unsafe {
        let configuration = AConfiguration_new();
        AConfiguration_fromAssetManager(configuration, (*activity).assets);
        let dots = AConfiguration_getDensity(configuration);
        AConfiguration_delete(configuration);
        dots
    };
    // (`ACONFIGURATION_DENSITY_ANY` and `_NONE` say nothing.)
    match dots {
        1..0xfffe => dots as f32 / 160.0,
        _ => 1.0,
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// The app, on ours

/// One more picture is drawn when nobody sees the window any more, while there still is one.
static DRAWS_WHEN_LEFT: AtomicBool = AtomicBool::new(false);
static IS_LEAVING: AtomicBool = AtomicBool::new(false);
/// Whether there is to be one more frame when Veylo leaves the screen, in which it lets go of what it can.
pub fn draw_when_left(is_so: bool) {
    DRAWS_WHEN_LEFT.store(is_so, Ordering::Relaxed);
}
/// Whether the frame that is made now is that one.
pub fn is_leaving() -> bool {
    IS_LEAVING.load(Ordering::Relaxed)
}

/// Runs the app in the activity's window until it is closed.
pub fn run(_look: &Look, create: Create<'_>) -> Result<(), Failed> {
    if let Err(why) = words::register() {
        eprintln!("The keyboard on the screen: {why:#}");
    }
    // SAFETY: no display: the system has one. (There is something to be seen through the window: what lies under it.)
    let egl = unsafe { Egl::open(None, null_mut(), true, &|_| Some(0))? };
    let mut window = Window {
        egl,
        hands: Hands::default(),
        scale: density(),
        purpose: None,
    };
    while !window.look_at_window()? {
        window.sleep(None);
    }
    // SAFETY: the context is current whenever a window is there, and finds its own functions.
    let gl = Arc::new(unsafe { Gl::find(&|name| window.egl.find(name))? });
    let due = Arc::new(Due::new(wake));
    // SAFETY: as above.
    let painter = unsafe { Painter::new(Arc::clone(&gl), true)? };
    // SAFETY: as above.
    let mut stage = unsafe { Stage::new(Box::new(painter), Some(gl), Arc::clone(&due), create)? };
    let ended = window.play(&mut stage, &due);
    if matches!(ended, Err(Failed::Lost(_))) {
        stage.lost();
    }
    stage.close();
    ended
}

struct Window {
    egl: Egl,
    hands: Hands,
    scale: f32,
    /// The keyboard on the screen is there, for this kind of text.
    purpose: Option<egui::IMEPurpose>,
}
impl Window {
    /// Takes over what the system gave us to draw into, or gives it back. Whether there is something now.
    fn look_at_window(&mut self) -> Result<bool, Failed> {
        let mut shared = shared();
        if shared.window.0 != shared.ours.0 {
            let window = shared.window.0;
            self.egl.let_go();
            shared.ours = Place(null_mut());
            WENT_ON.notify_all();
            if !window.is_null() {
                // SAFETY: it stays until `window_gone` has our word that it may go, which waits for this lock.
                unsafe {
                    ANativeWindow_setBuffersGeometry(window, 0, 0, self.egl.visual());
                    self.egl.draw_into(window)?;
                }
                self.egl.wait_for(1);
                shared.ours = Place(window);
                shared.wanted += 1;
            }
        }
        Ok(!shared.ours.0.is_null())
    }
    /// Until something comes, at most for so long.
    fn sleep(&self, time: Option<Duration>) {
        let time = time.map_or(-1, |time| {
            c_int::try_from(time.as_micros().div_ceil(1000)).unwrap_or(c_int::MAX)
        });
        let (mut file, mut events, mut data) = (0, 0, null_mut());
        // SAFETY: this thread's own looper, and places for what it says.
        unsafe { ALooper_pollOnce(time, &mut file, &mut events, &mut data) };
    }
    fn play(&mut self, stage: &mut Stage, due: &Due) -> Result<(), Failed> {
        loop {
            self.hands
                .input
                .set_scale(self.scale * stage.ctx().zoom_factor());
            self.hands.hear();
            words::hear(&mut self.hands.input);
            let has_window = self.look_at_window()?;
            let (is_started, is_stopping) = {
                let mut shared = shared();
                let is_back = shared.is_focused && !self.hands.input.is_focused();
                self.hands.input.focus(shared.is_focused);
                if is_back && self.purpose.is_none() {
                    // (Android shows the keyboard again that was there when somebody left, and heeds nobody who has
                    // not got the focus.)
                    words::show(None, false);
                }
                if std::mem::take(&mut shared.is_configured_anew) {
                    self.scale = density();
                    due.now();
                }
                if shared.shown < shared.wanted {
                    due.now();
                }
                (shared.is_started, !shared.is_started && !shared.has_stopped)
            };
            if !self.hands.input.is_empty() {
                due.now();
            }
            if is_stopping {
                if has_window && DRAWS_WHEN_LEFT.load(Ordering::Relaxed) {
                    IS_LEAVING.store(true, Ordering::Relaxed);
                    let shown = self.show(stage);
                    IS_LEAVING.store(false, Ordering::Relaxed);
                    shown?;
                }
                shared().has_stopped = true;
                WENT_ON.notify_all();
                continue;
            }
            // (Nobody sees it: nothing is drawn, and nothing is thought of.)
            if !is_started || !has_window {
                self.sleep(None);
                continue;
            }
            if !due.take() {
                self.sleep(due.left());
                continue;
            }
            if self.show(stage)? {
                return Ok(());
            }
        }
    }
    /// One frame. Whether it was the last one.
    fn show(&mut self, stage: &mut Stage) -> Result<bool, Failed> {
        let (window, wanted) = {
            let shared = shared();
            (shared.ours.0, shared.wanted)
        };
        // SAFETY: ours until we say otherwise.
        let size = unsafe {
            [
                ANativeWindow_getWidth(window),
                ANativeWindow_getHeight(window),
            ]
        };
        let size = size.map(|side| side.max(1).cast_unsigned());
        let zoom = stage.ctx().zoom_factor();
        let points = size.map(|side| side as f32 / (self.scale * zoom));
        let viewport = ViewportInfo {
            fullscreen: Some(true),
            minimized: Some(false),
            monitor_size: Some(vec2(points[0], points[1])),
            ..ViewportInfo::default()
        };
        let input = self.hands.input.take(size, self.scale, zoom, viewport);
        let has_pressed = std::mem::take(&mut self.hands.pressed);
        let wishes = stage.show(input, size);
        self.egl.swap().map_err(|lost| Failed::Lost(lost.0))?;
        {
            let mut shared = shared();
            shared.shown = shared.shown.max(wanted);
            WENT_ON.notify_all();
        }
        let is_over = wishes.closes();
        for command in wishes.output.commands {
            if let egui::OutputCommand::CopyText(text) = command {
                if let Err(why) = copy("Veylo", &text) {
                    eprintln!("Nothing was copied: {why:#}");
                }
            }
        }
        self.write(wishes.output.ime, has_pressed, self.scale * zoom);
        Ok(is_over)
    }
    /// The keyboard on the screen comes and goes with what is to be written.
    fn write(&mut self, ime: Option<IMEOutput>, pressed: Option<[f32; 2]>, scale: f32) {
        let purpose = ime.map(|ime| ime.purpose);
        // (Somebody sent it away and presses on the text again.)
        let is_asked = ime
            .zip(pressed)
            .is_some_and(|(ime, at)| ime.rect.contains(egui::pos2(at[0] / scale, at[1] / scale)));
        let is_other = ime.is_some_and(|ime| ime.should_interrupt_composition);
        let is_new = self.purpose != purpose;
        if is_new || is_asked || is_other {
            words::show(purpose, is_new || is_other);
        }
        self.purpose = purpose;
    }
}

/// Fingers, mice, keyboards and remotes.
#[derive(Default)]
struct Hands {
    input: Input,
    letters: Letters,
    /// The buttons of a mouse that are held.
    held: i32,
    /// Where something was pressed since the last frame, in pixels.
    pressed: Option<[f32; 2]>,
}
impl Hands {
    fn hear(&mut self) {
        let queue = QUEUE.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.0.is_null() {
            return;
        }
        let mut event = null_mut();
        // SAFETY: the queue is there as long as the lock is held; each event is given back once.
        unsafe {
            while AInputQueue_getEvent(queue.0, &mut event) >= 0 {
                // (The keyboard on the screen comes first.)
                if AInputQueue_preDispatchEvent(queue.0, event) != 0 {
                    continue;
                }
                let is_done = match AInputEvent_getType(event) {
                    is::KEY_EVENT => self.key(event),
                    is::MOTION_EVENT => self.motion(event),
                    _ => false,
                };
                AInputQueue_finishEvent(queue.0, event, is_done.into());
            }
        }
    }
    /// Whether it was for us. (With the others the system does what it likes.)
    ///
    /// # Safety
    /// It is the event of a key.
    unsafe fn key(&mut self, event: Handle) -> bool {
        // SAFETY: the caller's.
        let (code, action, held, device) = unsafe {
            (
                AKeyEvent_getKeyCode(event),
                AKeyEvent_getAction(event),
                AKeyEvent_getMetaState(event),
                AInputEvent_getDeviceId(event),
            )
        };
        if keys::is_the_systems(code) || !matches!(action, is::KEY_DOWN | is::KEY_UP) {
            return false;
        }
        let is_down = action == is::KEY_DOWN;
        let letter = self.letters.of(device, code, held, is_down);
        let place = keys::by_code(code);
        let named = |letter: char| Key::from_name(letter.encode_utf8(&mut [0; 4]));
        let key = letter.map_or(place, named);
        if key.is_none() && place.is_none() && letter.is_none() {
            return false;
        }
        self.input.hold(modifiers(held));
        let stroke = Stroke {
            key,
            place,
            is_down,
            text: letter.map(String::from),
        };
        self.input.key(stroke, &mut || paste().ok().flatten());
        true
    }
    /// # Safety
    /// It is the event of something that points.
    unsafe fn motion(&mut self, event: Handle) -> bool {
        // SAFETY: the caller's; each pointer is one of as many as there are.
        unsafe {
            let source = AInputEvent_getSource(event);
            if source & is::GAME_PAD != 0 {
                return false;
            }
            let told = AMotionEvent_getAction(event);
            let (action, which) = (told & 0xff, (told >> 8 & 0xff) as usize);
            let count = AMotionEvent_getPointerCount(event);
            let at = |which| {
                [
                    AMotionEvent_getX(event, which),
                    AMotionEvent_getY(event, which),
                ]
            };
            self.input.hold(modifiers(AMotionEvent_getMetaState(event)));
            if source & is::MOUSE == is::MOUSE {
                self.mouse(event, action, at(0));
                return true;
            }
            let phase = match action {
                is::DOWN | is::POINTER_DOWN => TouchPhase::Start,
                is::UP | is::POINTER_UP => TouchPhase::End,
                is::MOVE => TouchPhase::Move,
                is::CANCEL => TouchPhase::Cancel,
                _ => return true,
            };
            // (Whoever comes or goes is one; the others may all have moved.)
            let all = match phase {
                TouchPhase::Start | TouchPhase::End => which..(which + 1).min(count),
                _ => 0..count,
            };
            for which in all {
                let finger = AMotionEvent_getPointerId(event, which).cast_unsigned();
                let force = AMotionEvent_getPressure(event, which);
                if phase == TouchPhase::End {
                    self.pressed = Some(at(which));
                }
                self.input
                    .touch(finger.into(), phase, at(which), Some(force));
            }
        }
        true
    }
    /// # Safety
    /// It is the event of a mouse.
    unsafe fn mouse(&mut self, event: Handle, action: i32, at: [f32; 2]) {
        // SAFETY: the caller's.
        let held = unsafe { AMotionEvent_getButtonState(event) };
        match action {
            is::HOVER_ENTER | is::HOVER_MOVE | is::MOVE | is::DOWN => self.input.point(at),
            // (It "exits" before each press as well.)
            is::HOVER_EXIT if held == 0 => self.input.leave(),
            is::SCROLL => {
                // SAFETY: as above.
                let (down, across) = unsafe {
                    (
                        AMotionEvent_getAxisValue(event, is::WHEEL_DOWN, 0),
                        AMotionEvent_getAxisValue(event, is::WHEEL_ACROSS, 0),
                    )
                };
                let by = Scrolled::Lines(vec2(-across, down));
                self.input
                    .scroll(by, TouchPhase::Move, MouseWheelSource::Unknown);
            }
            _ => {}
        }
        let held = match action {
            // (One that says nothing of its buttons has one.)
            is::DOWN if held == 0 => 1,
            is::UP | is::CANCEL => 0,
            is::DOWN | is::BUTTON_PRESS | is::BUTTON_RELEASE | is::MOVE => held,
            _ => return,
        };
        let changed = std::mem::replace(&mut self.held, held) ^ held;
        for (bit, button) in [
            PointerButton::Primary,
            PointerButton::Secondary,
            PointerButton::Middle,
            PointerButton::Extra1,
            PointerButton::Extra2,
        ]
        .into_iter()
        .enumerate()
        {
            if changed >> bit & 1 != 0 {
                self.input.button(button, held >> bit & 1 != 0);
            }
        }
        if action == is::UP {
            self.pressed = Some(at);
        }
    }
}
fn modifiers(held: i32) -> Modifiers {
    let ctrl = held & is::CTRL != 0;
    Modifiers {
        alt: held & is::ALT != 0,
        ctrl,
        shift: held & is::SHIFT != 0,
        mac_cmd: false,
        command: ctrl,
    }
}
