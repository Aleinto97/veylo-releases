//! Windows on a Mac: AppKit's, on the main thread, which it wants for itself. It gives out what happens one thing after
//! the other, and keeps the thread for as long as somebody drags the window's edge or has a menu open: the interface is
//! drawn whenever the thread is about to sleep ([`system::Turns`]), which it is then as well.

mod graphics;
mod keys;
mod paint;
mod system;
mod view;

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::output::OutputCommand;
use egui::{CursorIcon, Key, UserAttentionType, ViewportCommand, ViewportInfo};
use veylo_base::msg;
use veylo_base::objc::{class, read, text, Held, Id, Pool, Sel};

use self::graphics::Canvas;
use self::paint::Painter;
pub use self::paint::{Callback, Drawing};
use self::system::{NSApp, NSDefaultRunLoopMode, NSPasteboardTypeString, Point, Rect, Size, Turns};
use crate::due::Due;
use crate::input::{Input, Stroke};
use crate::stage::{self, Stage};
use crate::{Create, CreationContext, Failed, Graphics, Look};

/// Whoever thinks without being seen does not do it more often than this.
const UNSEEN: Duration = Duration::from_millis(50);
/// `NSWindowStyleMask...`: a title, the three buttons, and an edge to drag.
const FRAMED: usize = 1 | 2 | 4 | 8;
const FULL: usize = 1 << 14;

/// Opens a window and runs the app in it until it is closed. On the main thread.
pub fn run(look: &Look, create: Create<'_>) -> Result<(), Failed> {
    let _pool = Pool::new();
    // SAFETY: on the main thread, says the caller; each thing knows its messages.
    unsafe {
        if msg!(i8, class(c"NSThread"), c"isMainThread") == 0 {
            return Err("a Mac has windows on its main thread alone".into());
        }
        let app = msg!(Id, class(c"NSApplication"), c"sharedApplication");
        // (`NSApplicationActivationPolicyRegular`: it has a menu and a place among the programs, also without a bundle.)
        msg!((), app, c"setActivationPolicy:", isize: 0);
        msg!((), class(c"NSWindow"), c"setAllowsAutomaticWindowTabbing:", i8: 0);
        system::menu(app, &look.title, &look.menu);
        let hand = Hand::open(look)?;
        let ended = hand.live(app, create);
        // (Whatever AppKit still wants to tell, there is nobody to hear it.)
        view::forget(hand.view);
        view::forget(hand.helper);
        msg!((), hand.window, c"setDelegate:", Id: null_mut());
        msg!((), app, c"setDelegate:", Id: null_mut());
        msg!((), hand.window, c"orderOut:", Id: null_mut());
        ended
    }
}

/// What the window and whoever listens for it have in hand. AppKit may tell one thing in the midst of another, so nothing
/// here is held while AppKit is asked for anything.
struct Hand {
    window: Id,
    view: Id,
    helper: Id,
    /// (They stay for as long as this.)
    _held: [Held; 3],
    canvas: Rc<Canvas>,
    stage: RefCell<Option<Stage>>,
    due: Arc<Due>,
    turns: Cell<Option<&'static Turns>>,
    input: RefCell<Input>,
    size: Cell<[u32; 2]>,
    /// Pixels in a point.
    scale: Cell<f64>,
    is_over: Cell<bool>,
    is_shown: Cell<bool>,
    /// Somebody drags its edge.
    is_dragged: Cell<bool>,
    is_full: Cell<bool>,
    /// It is on its way there or back: whoever asks for the other meanwhile gets it afterwards.
    is_turning_full: Cell<bool>,
    wants_full: Cell<bool>,
    icon: Cell<CursorIcon>,
    is_pointer_hidden: Cell<bool>,
    is_writing: Cell<bool>,
    words_at: Cell<Rect>,
    /// What an input method has begun, and is not written yet: whether there is something, and how long it is.
    has_draft: Cell<bool>,
    draft_long: Cell<usize>,
    /// The input method wrote with this key, and not the key.
    is_composed: Cell<bool>,
    in_key: Cell<bool>,
    /// What this key writes.
    written: RefCell<Option<String>>,
    thought: Cell<Option<Instant>>,
    failed: RefCell<Option<Failed>>,
}
impl Hand {
    /// # Safety
    /// On the main thread, in a pool.
    unsafe fn open(look: &Look) -> Result<Box<Self>, Failed> {
        let (view_kind, helper_kind) = (view::view(), view::helper());
        let (Some(view_kind), Some(helper_kind)) = (view_kind, helper_kind) else {
            return Err("one window is enough".into());
        };
        let size = |[wide, high]: [f32; 2]| Size {
            wide: wide.into(),
            high: high.into(),
        };
        // SAFETY: the caller's; each thing knows its messages, and what is made is held.
        unsafe {
            // No larger than the screen has room for.
            let screen = msg!(Id, class(c"NSScreen"), c"mainScreen");
            let mut inside = size(look.size);
            if !screen.is_null() {
                let free = msg!(Rect, screen, c"visibleFrame").size;
                // (28 points for the title.)
                inside.wide = inside.wide.min(free.wide);
                inside.high = inside.high.min((free.high - 28.0).max(100.0));
            }
            let place = Rect {
                at: Point::default(),
                size: inside,
            };
            let window = msg!(Id, class(c"NSWindow"), c"alloc");
            let window = msg!(
                Id, window, c"initWithContentRect:styleMask:backing:defer:",
                Rect: place, usize: FRAMED, usize: 2, i8: 0,
            );
            let window = Held::ours(window).ok_or("the Mac gives no window")?;
            let it = window.id();
            msg!((), it, c"setReleasedWhenClosed:", i8: 0);
            msg!((), it, c"setTitle:", Id: text(&look.title));
            msg!((), it, c"setContentMinSize:", Size: size(look.least));
            // `NSWindowCollectionBehaviorFullScreenPrimary`
            msg!((), it, c"setCollectionBehavior:", usize: 1 << 7);
            msg!((), it, c"setAcceptsMouseMovedEvents:", i8: 1);
            msg!((), it, c"center");
            let none = std::ptr::null();
            let view = view::make(view_kind, none).ok_or("the window has no inside")?;
            let helper = view::make(helper_kind, none).ok_or("nobody looks after the window")?;
            msg!((), view.id(), c"setWantsLayer:", i8: 1);
            msg!((), it, c"setContentView:", Id: view.id());
            msg!((), it, c"makeFirstResponder:", Id: view.id());
            view::listens(view.id());
            let scale = msg!(f64, it, c"backingScaleFactor").max(1.0);
            let size = [inside.wide, inside.high].map(|side| (side * scale).round() as u32);
            let graphics = graphics::Graphics::open()?;
            let canvas = Rc::new(Canvas::new(graphics, view.id(), size, scale)?);
            let hand = Box::new(Self {
                window: it,
                view: view.id(),
                helper: helper.id(),
                _held: [window, view, helper],
                canvas,
                stage: RefCell::new(None),
                due: Arc::new(Due::new(system::wake)),
                turns: Cell::new(None),
                input: RefCell::new(Input::default()),
                size: Cell::new(size),
                scale: Cell::new(scale),
                is_over: Cell::new(false),
                is_shown: Cell::new(false),
                is_dragged: Cell::new(false),
                is_full: Cell::new(false),
                is_turning_full: Cell::new(false),
                wants_full: Cell::new(false),
                icon: Cell::new(CursorIcon::Default),
                is_pointer_hidden: Cell::new(false),
                is_writing: Cell::new(false),
                words_at: Cell::new(Rect::default()),
                has_draft: Cell::new(false),
                draft_long: Cell::new(0),
                is_composed: Cell::new(false),
                in_key: Cell::new(false),
                written: RefCell::new(None),
                thought: Cell::new(None),
                failed: RefCell::new(None),
            });
            hand.input.borrow_mut().set_scale(scale as f32);
            veylo_base::objc::set_ours(hand.view, &raw const *hand);
            veylo_base::objc::set_ours(hand.helper, &raw const *hand);
            msg!((), it, c"setDelegate:", Id: hand.helper);
            Ok(hand)
        }
    }
    /// The app in its window, from its first frame to its end.
    ///
    /// # Safety
    /// On the main thread, in a pool.
    unsafe fn live(&self, app: Id, create: Create<'_>) -> Result<(), Failed> {
        /// `NSEventTypeKeyUp`, and any at all
        const KEY_UP: usize = 11;
        const ANY: usize = usize::MAX;
        // SAFETY: the caller's; each thing knows its messages.
        unsafe {
            msg!((), app, c"setDelegate:", Id: self.helper);
            msg!((), app, c"finishLaunching");
            let painter = Painter::new(Rc::clone(&self.canvas))?;
            let graphics = Graphics {
                window: self.view,
                name: self.canvas.graphics.name.clone(),
                is_software: false,
                is_clear: true,
            };
            let create: Create<'_> = Box::new(move |context| {
                create(&CreationContext {
                    egui_ctx: context.egui_ctx.clone(),
                    gl: None,
                    graphics: Some(&graphics),
                })
            });
            let stage = Stage::new(Box::new(painter), None, Arc::clone(&self.due), create)?;
            *self.stage.borrow_mut() = Some(stage);
            // (For as long as the program: what the system still calls when this ends finds it there.)
            let turns: &'static Turns = Box::leak(Box::new(Turns::new(
                before_sleep,
                rung,
                std::ptr::from_ref(self).cast(),
            )));
            self.turns.set(Some(turns));
            self.turn(false);
            while !self.is_over.get() {
                let _pool = Pool::new();
                let for_ever = msg!(Id, class(c"NSDate"), c"distantFuture");
                let event = msg!(
                    Id, app, c"nextEventMatchingMask:untilDate:inMode:dequeue:",
                    usize: ANY, Id: for_ever, Id: NSDefaultRunLoopMode, i8: 1,
                );
                if event.is_null() {
                    continue;
                }
                // (With Command held nobody would hear that a key was let go of.)
                let is_lost = msg!(usize, event, c"type") == KEY_UP
                    && msg!(usize, event, c"modifierFlags") & keys::COMMAND != 0;
                if is_lost {
                    msg!((), msg!(Id, app, c"keyWindow"), c"sendEvent:", Id: event);
                } else {
                    msg!((), app, c"sendEvent:", Id: event);
                }
            }
            turns.end();
        }
        self.finish();
        match self.failed.borrow_mut().take() {
            Some(failed) => Err(failed),
            None => Ok(()),
        }
    }
    /// The app sees to everything of its own.
    fn finish(&self) {
        let stage = self.stage.borrow_mut().take();
        if let Some(mut stage) = stage {
            if matches!(*self.failed.borrow(), Some(Failed::Lost(_))) {
                stage.lost();
            }
            stage.close();
        }
    }
    /// The window is to be closed.
    fn end(&self) {
        self.is_over.set(true);
        // An event that nobody hears of: whoever waits for one goes on. (`NSEventTypeApplicationDefined`)
        // SAFETY: plain calls on the main thread.
        unsafe {
            let event = msg!(
                Id, class(c"NSEvent"),
                c"otherEventWithType:location:modifierFlags:timestamp:windowNumber:context:subtype:data1:data2:",
                usize: 15, Point: Point::default(), usize: 0, f64: 0.0, isize: 0, Id: null_mut(),
                i16: 0, isize: 0, isize: 0,
            );
            msg!((), NSApp, c"postEvent:atStart:", Id: event, i8: 1);
        }
    }
    /// The program is to end. (Somebody logs out, perhaps: nobody waits for long then.)
    fn quit(&self) {
        self.end();
    }

    // -----------------------------------------------------------------------------------------------------------------
    // One frame after the other

    /// Whatever is due is done. `with_edge`: the window has another size, and its edge waits for the picture.
    fn turn(&self, with_edge: bool) {
        let Ok(mut held) = self.stage.try_borrow_mut() else {
            // (In the midst of one.)
            return;
        };
        let Some(stage) = held.as_mut() else { return };
        if self.is_over.get() {
            return;
        }
        let _pool = Pool::new();
        if !self.input.borrow().is_empty() {
            self.due.now();
        }
        let is_seen = !self.is_shown.get() || self.is_seen();
        let wishes = if is_seen && (self.due.take() || with_edge) {
            let at_once = with_edge && self.is_dragged.get();
            self.canvas.resize(self.size.get(), self.scale.get());
            let input = self.take_input(stage, false);
            let wishes = stage.show(input, self.size.get());
            self.canvas.show(at_once);
            Some(wishes)
        } else {
            let rest = self
                .thought
                .get()
                .map(|at| UNSEEN.saturating_sub(at.elapsed()));
            let rests = rest.is_some_and(|rest| !rest.is_zero());
            (!is_seen && !rests && self.due.take()).then(|| {
                self.thought.set(Some(Instant::now()));
                let input = self.take_input(stage, true);
                stage.think(input)
            })
        };
        let zoom = stage.ctx().zoom_factor();
        // (What follows may have AppKit tell something at once.)
        drop(held);
        if let Some(wishes) = wishes {
            if !self.is_shown.replace(true) {
                self.show();
            }
            self.grant(wishes, zoom);
        }
        if let Some(turns) = self.turns.get() {
            if let Some(left) = self.due.left() {
                let least = if is_seen { 0.0 } else { UNSEEN.as_secs_f64() };
                turns.within(left.as_secs_f64().max(least));
            }
        }
    }
    fn show(&self) {
        // SAFETY: a window of ours, on the main thread.
        unsafe {
            msg!((), self.window, c"makeKeyAndOrderFront:", Id: null_mut());
            msg!((), NSApp, c"activateIgnoringOtherApps:", i8: 1);
        }
    }
    fn is_seen(&self) -> bool {
        /// `NSWindowOcclusionStateVisible`
        const SEEN: usize = 1 << 1;
        // SAFETY: a question about a window of ours.
        unsafe { msg!(usize, self.window, c"occlusionState") & SEEN != 0 }
    }
    fn is_small(&self) -> bool {
        // SAFETY: as above.
        unsafe { msg!(i8, self.window, c"isMiniaturized") != 0 }
    }
    fn look_at_size(&self) {
        // SAFETY: as above.
        let (scale, inside) = unsafe {
            (
                msg!(f64, self.window, c"backingScaleFactor").max(1.0),
                msg!(Rect, self.view, c"bounds").size,
            )
        };
        let size = [inside.wide, inside.high].map(|side| (side * scale).round().max(1.0) as u32);
        if self.size.replace(size) != size || self.scale.replace(scale) != scale {
            self.due.now();
        }
    }
    fn drags_the_edge(&self, is_so: bool) {
        self.is_dragged.set(is_so);
        self.canvas.go_with_the_edge(is_so);
    }
    fn changed_full(&self, is_so: bool) {
        self.is_full.set(is_so);
        self.is_turning_full.set(false);
        self.fill(self.wants_full.get());
    }
    /// All of the screen, in a room of its own; or as it was before.
    fn fill(&self, on: bool) {
        self.wants_full.set(on);
        // SAFETY: a window of ours, on the main thread.
        unsafe {
            let is_full = msg!(usize, self.window, c"styleMask") & FULL != 0;
            if is_full != on && !self.is_turning_full.replace(true) {
                msg!((), self.window, c"toggleFullScreen:", Id: null_mut());
            }
        }
    }
    fn take_input(&self, stage: &Stage, is_unseen: bool) -> egui::RawInput {
        let zoom = stage.ctx().zoom_factor();
        let scale = self.scale.get() as f32;
        // SAFETY: questions about a window of ours.
        let (is_large, screen) = unsafe {
            let screen = msg!(Id, self.window, c"screen");
            let size = (!screen.is_null()).then(|| msg!(Rect, screen, c"frame").size);
            (msg!(i8, self.window, c"isZoomed") != 0, size)
        };
        let viewport = ViewportInfo {
            fullscreen: Some(self.is_full.get()),
            maximized: Some(is_large),
            minimized: Some(self.is_small()),
            occluded: Some(is_unseen),
            monitor_size: screen
                .map(|size| egui::vec2(size.wide as f32 / zoom, size.high as f32 / zoom)),
            ..ViewportInfo::default()
        };
        let mut input = self.input.borrow_mut();
        input.take(self.size.get(), scale, zoom, viewport)
    }
    /// A key went down or up.
    ///
    /// # Safety
    /// It is a key's event.
    unsafe fn key(&self, event: Id, is_down: bool, text: Option<String>) {
        // SAFETY: the caller's.
        let (code, said) = unsafe {
            let code = msg!(u16, event, c"keyCode");
            // (Shift and the like say nothing, and may not be asked: `NSEventTypeFlagsChanged`.)
            let is_held = msg!(usize, event, c"type") == 12;
            let said = (!is_held)
                .then(|| read(msg!(Id, event, c"charactersIgnoringModifiers")))
                .flatten();
            (code, said)
        };
        let place = keys::by_place(code);
        let said = said.and_then(|said| Key::from_name(&said));
        let stroke = Stroke {
            key: said.or(place),
            place,
            is_down,
            text,
        };
        self.input.borrow_mut().key(stroke, &mut paste);
    }

    // -----------------------------------------------------------------------------------------------------------------
    // What the app asks for

    fn grant(&self, wishes: stage::Wishes, zoom: f32) {
        if wishes.closes() {
            self.end();
        }
        for command in &wishes.commands {
            // SAFETY: plain messages to a window of ours, on the main thread.
            unsafe {
                match command {
                    ViewportCommand::Fullscreen(on) => self.fill(*on),
                    ViewportCommand::Maximized(on) => {
                        if (msg!(i8, self.window, c"isZoomed") != 0) != *on {
                            msg!((), self.window, c"zoom:", Id: null_mut());
                        }
                    }
                    ViewportCommand::Minimized(true) => {
                        msg!((), self.window, c"miniaturize:", Id: null_mut());
                    }
                    ViewportCommand::Minimized(false) => {
                        msg!((), self.window, c"deminiaturize:", Id: null_mut());
                    }
                    ViewportCommand::Focus => self.show(),
                    ViewportCommand::RequestUserAttention(how) => {
                        // `NSInformationalRequest`, `NSCriticalRequest`
                        let how = match how {
                            UserAttentionType::Informational => 10,
                            UserAttentionType::Critical => 0,
                            UserAttentionType::Reset => continue,
                        };
                        msg!(isize, NSApp, c"requestUserAttention:", usize: how);
                    }
                    _ => {}
                }
            }
        }
        for command in wishes.output.commands {
            if let OutputCommand::CopyText(text) = command {
                copy(&text);
            }
        }
        if self.icon.replace(wishes.output.cursor_icon) != wishes.output.cursor_icon {
            self.point();
        }
        let wanted = wishes.output.ime;
        let was_writing = self.is_writing.replace(wanted.is_some());
        let is_other = wanted.is_some_and(|wanted| wanted.should_interrupt_composition);
        if (is_other || was_writing && wanted.is_none()) && self.has_draft.replace(false) {
            // SAFETY: plain messages on the main thread.
            unsafe {
                let words = msg!(Id, self.view, c"inputContext");
                msg!((), words, c"discardMarkedText");
            }
        }
        if let Some(wanted) = wanted {
            let at = wanted.cursor_rect * zoom;
            self.words_at.set(Rect {
                at: Point {
                    x: at.min.x.into(),
                    y: at.min.y.into(),
                },
                size: Size {
                    wide: at.width().into(),
                    high: at.height().into(),
                },
            });
        }
    }
    /// The pointer looks as it is to look, over the window.
    fn point(&self) {
        use CursorIcon as Icon;
        let icon = self.icon.get();
        self.hide_pointer(icon == Icon::None);
        let name = match icon {
            Icon::PointingHand => c"pointingHandCursor",
            Icon::Text => c"IBeamCursor",
            Icon::VerticalText => c"IBeamCursorForVerticalLayout",
            Icon::Crosshair | Icon::Cell => c"crosshairCursor",
            Icon::Grab | Icon::Move | Icon::AllScroll => c"openHandCursor",
            Icon::Grabbing => c"closedHandCursor",
            Icon::NotAllowed | Icon::NoDrop => c"operationNotAllowedCursor",
            Icon::Copy => c"dragCopyCursor",
            Icon::Alias => c"dragLinkCursor",
            Icon::ContextMenu => c"contextualMenuCursor",
            Icon::ResizeHorizontal | Icon::ResizeColumn | Icon::ResizeEast | Icon::ResizeWest => {
                c"resizeLeftRightCursor"
            }
            Icon::ResizeVertical | Icon::ResizeRow | Icon::ResizeNorth | Icon::ResizeSouth => {
                c"resizeUpDownCursor"
            }
            _ => c"arrowCursor",
        };
        // SAFETY: one of the system's own.
        unsafe {
            let cursor = veylo_base::objc::sel(name);
            let cursor = msg!(Id, class(c"NSCursor"), c"performSelector:", Sel: cursor);
            msg!((), cursor, c"set");
        }
    }
    /// (It counts how often it was hidden.)
    fn hide_pointer(&self, is_hidden: bool) {
        if self.is_pointer_hidden.replace(is_hidden) != is_hidden {
            // SAFETY: plain messages.
            unsafe {
                if is_hidden {
                    msg!((), class(c"NSCursor"), c"hide");
                } else {
                    msg!((), class(c"NSCursor"), c"unhide");
                }
            }
        }
    }
    /// The pointer left the window: outside it is as it always is.
    fn left(&self) {
        self.hide_pointer(false);
        self.icon.set(CursorIcon::Default);
    }
}
unsafe extern "C" fn before_sleep(_: Id, _: usize, hand: *const c_void) {
    // SAFETY: told when it was made; it ends before the hand goes.
    unsafe { &*hand.cast::<Hand>() }.turn(false);
}
/// (The thread is awake now, and looks before it sleeps again.)
unsafe extern "C" fn rung(_: Id, _: *const c_void) {}

fn copy(words: &str) {
    // SAFETY: plain messages on the main thread.
    unsafe {
        let board = msg!(Id, class(c"NSPasteboard"), c"generalPasteboard");
        msg!(isize, board, c"clearContents");
        msg!(i8, board, c"setString:forType:", Id: text(words), Id: NSPasteboardTypeString);
    }
}
fn paste() -> Option<String> {
    // SAFETY: as above.
    unsafe {
        let board = msg!(Id, class(c"NSPasteboard"), c"generalPasteboard");
        read(msg!(Id, board, c"stringForType:", Id: NSPasteboardTypeString))
    }
}
