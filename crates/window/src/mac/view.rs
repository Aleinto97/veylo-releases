//! What AppKit tells a window: an object of our own is its view, and another one looks after it and the program.

use std::ffi::CStr;
use std::ptr::null_mut;

use egui::{vec2, PointerButton, TouchPhase};
use veylo_base::msg;
use veylo_base::objc::{class, ours, read, Body, Id, Making, Sel};

use super::keys;
use super::system::{body, NSPasteboardTypeFileURL, Point, Range, Rect, Size, NOWHERE};
use super::Hand;
use crate::input::Scrolled;

/// Whose view or helper this is. (None: it was not told yet, or the window is gone.)
fn hand<'a>(object: Id) -> Option<&'a Hand> {
    // SAFETY: only objects of the two classes below come here, which are told of a hand or of nothing.
    unsafe { ours::<Hand>(object) }
}

/// The class of the view, made once.
pub fn view() -> Option<Id> {
    // SAFETY: each function takes and answers what its kinds say.
    unsafe {
        let made = Making::new(c"VeyloView", c"NSView")?
            .is_a(c"NSTextInputClient")
            .is_a(c"NSDraggingDestination")
            .hears(c"isFlipped", c"B@:", body!(yes, fn(Id, Sel) -> i8))
            .hears(
                c"acceptsFirstResponder",
                c"B@:",
                body!(yes, fn(Id, Sel) -> i8),
            )
            .hears(
                c"acceptsFirstMouse:",
                c"B@:@",
                body!(yes_to, fn(Id, Sel, Id) -> i8),
            )
            .hears(
                c"setFrameSize:",
                c"v@:{CGSize=dd}",
                body!(set_size, fn(Id, Sel, Size)),
            )
            .hears(
                c"viewDidChangeBackingProperties",
                c"v@:",
                body!(new_scale, fn(Id, Sel)),
            )
            .hears(c"cursorUpdate:", c"v@:@", body!(cursor, fn(Id, Sel, Id)));
        let mut made = made;
        for (name, how) in [
            (c"mouseMoved:", moved as unsafe extern "C" fn(Id, Sel, Id)),
            (c"mouseDragged:", moved),
            (c"rightMouseDragged:", moved),
            (c"otherMouseDragged:", moved),
            (c"mouseEntered:", moved),
            (c"mouseExited:", exited),
            (c"mouseDown:", pressed),
            (c"rightMouseDown:", pressed),
            (c"otherMouseDown:", pressed),
            (c"mouseUp:", released),
            (c"rightMouseUp:", released),
            (c"otherMouseUp:", released),
            (c"scrollWheel:", scrolled),
            (c"magnifyWithEvent:", magnified),
            (c"keyDown:", key_down),
            (c"keyUp:", key_up),
            (c"flagsChanged:", held),
        ] {
            made = made.hears(name, c"v@:@", body!(how, fn(Id, Sel, Id)));
        }
        // What input methods ask and tell.
        made = made
            .hears(
                c"hasMarkedText",
                c"B@:",
                body!(has_draft, fn(Id, Sel) -> i8),
            )
            .hears(
                c"markedRange",
                c"{_NSRange=QQ}@:",
                body!(draft_range, fn(Id, Sel) -> Range),
            )
            .hears(
                c"selectedRange",
                c"{_NSRange=QQ}@:",
                body!(chosen_range, fn(Id, Sel) -> Range),
            )
            .hears(
                c"setMarkedText:selectedRange:replacementRange:",
                c"v@:@{_NSRange=QQ}{_NSRange=QQ}",
                body!(draft, fn(Id, Sel, Id, Range, Range)),
            )
            .hears(c"unmarkText", c"v@:", body!(no_draft, fn(Id, Sel)))
            .hears(
                c"validAttributesForMarkedText",
                c"@@:",
                body!(none, fn(Id, Sel) -> Id),
            )
            .hears(
                c"attributedSubstringForProposedRange:actualRange:",
                c"@@:{_NSRange=QQ}^{_NSRange=QQ}",
                body!(no_text, fn(Id, Sel, Range, *mut Range) -> Id),
            )
            .hears(
                c"insertText:replacementRange:",
                c"v@:@{_NSRange=QQ}",
                body!(insert, fn(Id, Sel, Id, Range)),
            )
            .hears(
                c"characterIndexForPoint:",
                c"Q@:{CGPoint=dd}",
                body!(nowhere, fn(Id, Sel, Point) -> usize),
            )
            .hears(
                c"firstRectForCharacterRange:actualRange:",
                c"{CGRect={CGPoint=dd}{CGSize=dd}}@:{_NSRange=QQ}^{_NSRange=QQ}",
                body!(place, fn(Id, Sel, Range, *mut Range) -> Rect),
            )
            .hears(
                c"doCommandBySelector:",
                c"v@::",
                body!(command, fn(Id, Sel, Sel)),
            );
        // Files that are held over it, and let go of.
        made = made
            .hears(
                c"draggingEntered:",
                c"Q@:@",
                body!(files_over, fn(Id, Sel, Id) -> usize),
            )
            .hears(
                c"draggingExited:",
                c"v@:@",
                body!(files_away, fn(Id, Sel, Id)),
            )
            .hears(
                c"performDragOperation:",
                c"B@:@",
                body!(files_there, fn(Id, Sel, Id) -> i8),
            );
        Some(made.done())
    }
}
/// The class of what the window and the program ask.
pub fn helper() -> Option<Id> {
    // SAFETY: as above.
    unsafe {
        let mut made = Making::new(c"VeyloHelper", c"NSObject")?
            .is_a(c"NSWindowDelegate")
            .is_a(c"NSApplicationDelegate")
            .hears(
                c"windowShouldClose:",
                c"B@:@",
                body!(should_close, fn(Id, Sel, Id) -> i8),
            )
            .hears(
                c"applicationShouldTerminate:",
                c"Q@:@",
                body!(should_end, fn(Id, Sel, Id) -> usize),
            )
            .hears(
                c"applicationShouldHandleReopen:hasVisibleWindows:",
                c"B@:@B",
                body!(reopened, fn(Id, Sel, Id, i8) -> i8),
            );
        for name in [
            c"windowDidBecomeKey:",
            c"windowDidResignKey:",
            c"windowDidMiniaturize:",
            c"windowDidDeminiaturize:",
            c"windowDidChangeOcclusionState:",
            c"windowDidChangeScreen:",
            c"windowDidEnterFullScreen:",
            c"windowDidExitFullScreen:",
            c"windowWillStartLiveResize:",
            c"windowDidEndLiveResize:",
        ] {
            made = made.hears(name, c"v@:@", body!(window_told, fn(Id, Sel, Id)));
        }
        Some(made.done())
    }
}

unsafe extern "C" fn yes(_: Id, _: Sel) -> i8 {
    1
}
unsafe extern "C" fn yes_to(_: Id, _: Sel, _: Id) -> i8 {
    1
}
unsafe extern "C" fn set_size(this: Id, _: Sel, size: Size) {
    // SAFETY: as the view would without us; it is the one above ours.
    unsafe { veylo_base::msg_above!((), this, class(c"NSView"), c"setFrameSize:", Size: size) };
    if let Some(hand) = hand(this) {
        hand.look_at_size();
        // Somebody may be dragging the edge: the picture goes with it.
        hand.turn(true);
    }
}
unsafe extern "C" fn new_scale(this: Id, _: Sel) {
    if let Some(hand) = hand(this) {
        hand.look_at_size();
    }
}
unsafe extern "C" fn cursor(this: Id, _: Sel, _: Id) {
    if let Some(hand) = hand(this) {
        hand.point();
    }
}

// ---------------------------------------------------------------------------------------------------------------------
// Mouse and trackpad

/// Where an event is, in pixels from the corner of the view.
///
/// # Safety
/// It is an event of a mouse's.
unsafe fn at(hand: &Hand, event: Id) -> [f32; 2] {
    // SAFETY: the caller's.
    let at = unsafe {
        let at = msg!(Point, event, c"locationInWindow");
        msg!(Point, hand.view, c"convertPoint:fromView:", Point: at, Id: null_mut())
    };
    let scale = hand.scale.get();
    [(at.x * scale) as f32, (at.y * scale) as f32]
}
/// # Safety
/// It is an event of a mouse's or a keyboard's.
unsafe fn hold(hand: &Hand, event: Id) -> usize {
    // SAFETY: the caller's.
    let held = unsafe { msg!(usize, event, c"modifierFlags") };
    hand.input.borrow_mut().hold(keys::modifiers(held));
    held
}
unsafe extern "C" fn moved(this: Id, _: Sel, event: Id) {
    let Some(hand) = hand(this) else { return };
    // SAFETY: an event of a mouse's.
    unsafe {
        hold(hand, event);
        let at = at(hand, event);
        hand.input.borrow_mut().point(at);
    }
}
unsafe extern "C" fn exited(this: Id, _: Sel, _: Id) {
    let Some(hand) = hand(this) else { return };
    // SAFETY: a question without anything in it. (What is held goes on being told.)
    if unsafe { msg!(usize, class(c"NSEvent"), c"pressedMouseButtons") } == 0 {
        hand.input.borrow_mut().leave();
    }
    hand.left();
}
unsafe extern "C" fn pressed(this: Id, _: Sel, event: Id) {
    // SAFETY: as it was told.
    unsafe { button(this, event, true) };
}
unsafe extern "C" fn released(this: Id, _: Sel, event: Id) {
    // SAFETY: as it was told.
    unsafe { button(this, event, false) };
}
/// # Safety
/// It is a mouse's event about a button.
unsafe fn button(this: Id, event: Id, is_down: bool) {
    let Some(hand) = hand(this) else { return };
    // SAFETY: the caller's.
    let (at, button) = unsafe {
        hold(hand, event);
        (at(hand, event), msg!(isize, event, c"buttonNumber"))
    };
    let button = match button {
        0 => PointerButton::Primary,
        1 => PointerButton::Secondary,
        2 => PointerButton::Middle,
        3 => PointerButton::Extra1,
        4 => PointerButton::Extra2,
        _ => return,
    };
    let mut input = hand.input.borrow_mut();
    if !input.is_at(at) {
        input.point(at);
    }
    input.button(button, is_down);
}
unsafe extern "C" fn scrolled(this: Id, _: Sel, event: Id) {
    /// `NSEventPhase...`
    const BEGAN: usize = 1;
    const ENDED: usize = 1 << 3;
    const CANCELLED: usize = 1 << 4;
    const MAY_BEGIN: usize = 1 << 5;
    let Some(hand) = hand(this) else { return };
    // SAFETY: a wheel's event.
    unsafe {
        hold(hand, event);
        let at = at(hand, event);
        let by = vec2(
            msg!(f64, event, c"scrollingDeltaX") as f32,
            msg!(f64, event, c"scrollingDeltaY") as f32,
        );
        let is_fine = msg!(i8, event, c"hasPreciseScrollingDeltas") != 0;
        let by = match is_fine {
            true => Scrolled::Pixels(by * hand.scale.get() as f32),
            false => Scrolled::Lines(by),
        };
        // (It rolls on by itself after the fingers were lifted.)
        let rolls = msg!(usize, event, c"momentumPhase");
        let fingers = msg!(usize, event, c"phase");
        let phase = [rolls, fingers].into_iter().find_map(|phase| match phase {
            BEGAN | MAY_BEGIN => Some(TouchPhase::Start),
            ENDED | CANCELLED => Some(TouchPhase::End),
            _ => None,
        });
        let source = match is_fine {
            true => egui::MouseWheelSource::Unknown,
            false => egui::MouseWheelSource::Wheel,
        };
        let mut input = hand.input.borrow_mut();
        if !input.is_at(at) {
            input.point(at);
        }
        input.scroll(by, phase.unwrap_or(TouchPhase::Move), source);
    }
}
unsafe extern "C" fn magnified(this: Id, _: Sel, event: Id) {
    let Some(hand) = hand(this) else { return };
    // SAFETY: an event of two fingers'.
    let by = unsafe { msg!(f64, event, c"magnification") };
    hand.input.borrow_mut().zoom((by as f32).exp());
}

// ---------------------------------------------------------------------------------------------------------------------
// Keys, and what they write

unsafe extern "C" fn key_down(this: Id, _: Sel, event: Id) {
    let Some(hand) = hand(this) else { return };
    // SAFETY: a key's event.
    unsafe {
        hold(hand, event);
        hand.written.borrow_mut().take();
        let mut is_taken = false;
        if hand.is_writing.get() {
            // The input method looks at it first.
            let had_draft = hand.has_draft.get();
            hand.is_composed.set(false);
            hand.in_key.set(true);
            let one = msg!(Id, class(c"NSArray"), c"arrayWithObject:", Id: event);
            msg!((), this, c"interpretKeyEvents:", Id: one);
            hand.in_key.set(false);
            is_taken = had_draft || hand.has_draft.get() || hand.is_composed.get();
        }
        if !is_taken {
            let text = hand.written.borrow_mut().take();
            let text = text.or_else(|| read(msg!(Id, event, c"characters")));
            hand.key(event, true, text);
        }
    }
}
unsafe extern "C" fn key_up(this: Id, _: Sel, event: Id) {
    let Some(hand) = hand(this) else { return };
    // SAFETY: a key's event.
    unsafe {
        hold(hand, event);
        hand.key(event, false, None);
    }
}
/// Shift and the like went down or up.
unsafe extern "C" fn held(this: Id, _: Sel, event: Id) {
    let Some(hand) = hand(this) else { return };
    // SAFETY: a key's event.
    unsafe {
        let held = hold(hand, event);
        let code = msg!(u16, event, c"keyCode");
        if let Some(is_down) = keys::is_held(code, held) {
            hand.key(event, is_down, None);
        }
    }
}
/// What is written, with or without a look of its own.
///
/// # Safety
/// It is an `NSString` or an `NSAttributedString`.
unsafe fn words(text: Id) -> String {
    // SAFETY: the caller's.
    unsafe {
        let kind = class(c"NSAttributedString");
        let is_dressed = msg!(i8, text, c"isKindOfClass:", Id: kind) != 0;
        let text = if is_dressed {
            msg!(Id, text, c"string")
        } else {
            text
        };
        read(text).unwrap_or_default()
    }
}
unsafe extern "C" fn has_draft(this: Id, _: Sel) -> i8 {
    hand(this).is_some_and(|hand| hand.has_draft.get()).into()
}
unsafe extern "C" fn draft_range(this: Id, _: Sel) -> Range {
    let long = hand(this).map_or(0, |hand| hand.draft_long.get());
    match hand(this).is_some_and(|hand| hand.has_draft.get()) {
        true => Range { from: 0, long },
        false => Range {
            from: NOWHERE,
            long: 0,
        },
    }
}
/// (Nothing is known of the text here. Somewhere there is a caret: or input methods would not begin.)
unsafe extern "C" fn chosen_range(_: Id, _: Sel) -> Range {
    Range { from: 0, long: 0 }
}
unsafe extern "C" fn draft(this: Id, _: Sel, text: Id, chosen: Range, _: Range) {
    let Some(hand) = hand(this) else { return };
    // SAFETY: a text of an input method's.
    let text = unsafe { words(text) };
    let units: Vec<u16> = text.encode_utf16().collect();
    let letters = |units_before: usize| {
        let before = &units[..units_before.min(units.len())];
        String::from_utf16_lossy(before).chars().count()
    };
    let end = chosen.from.saturating_add(chosen.long);
    let part = (!text.is_empty()).then(|| letters(chosen.from)..letters(end));
    hand.has_draft.set(!text.is_empty());
    hand.draft_long.set(units.len());
    hand.input.borrow_mut().compose(text, part);
}
unsafe extern "C" fn no_draft(this: Id, _: Sel) {
    if let Some(hand) = hand(this) {
        hand.has_draft.set(false);
        hand.input.borrow_mut().compose(String::new(), None);
    }
}
unsafe extern "C" fn insert(this: Id, _: Sel, text: Id, instead: Range) {
    let Some(hand) = hand(this) else { return };
    // SAFETY: a text of an input method's.
    let text = unsafe { words(text) };
    if hand.has_draft.replace(false) {
        hand.is_composed.set(true);
        let mut input = hand.input.borrow_mut();
        input.compose(String::new(), None);
        input.write(text);
    } else if hand.in_key.get() && instead.from == NOWHERE {
        // What the key writes, as it always would: it goes with it.
        hand.written
            .borrow_mut()
            .get_or_insert_default()
            .push_str(&text);
    } else if !text.is_empty() {
        // An emoji from the system's table, or an accent for the letter that was written last.
        hand.is_composed.set(true);
        let mut input = hand.input.borrow_mut();
        if instead.from != NOWHERE {
            input.erase(instead.long, 0);
        }
        input.write(text);
    }
}
unsafe extern "C" fn none(_: Id, _: Sel) -> Id {
    // SAFETY: a list with nothing in it.
    unsafe { msg!(Id, class(c"NSArray"), c"array") }
}
unsafe extern "C" fn no_text(_: Id, _: Sel, _: Range, _: *mut Range) -> Id {
    null_mut()
}
unsafe extern "C" fn nowhere(_: Id, _: Sel, _: Point) -> usize {
    NOWHERE
}
/// Where something is written, on the screen: what there is to choose from is shown beside it.
unsafe extern "C" fn place(this: Id, _: Sel, _: Range, _: *mut Range) -> Rect {
    let Some(hand) = hand(this) else {
        return Rect::default();
    };
    // SAFETY: plain questions.
    unsafe {
        let there =
            msg!(Rect, this, c"convertRect:toView:", Rect: hand.words_at.get(), Id: null_mut());
        msg!(Rect, hand.window, c"convertRectToScreen:", Rect: there)
    }
}
/// (Enter, the arrows and all others are keys.)
unsafe extern "C" fn command(_: Id, _: Sel, _: Sel) {}

// ---------------------------------------------------------------------------------------------------------------------
// Files

/// # Safety
/// It is what a drag tells of itself.
unsafe fn files(drag: Id) -> Vec<std::path::PathBuf> {
    // SAFETY: the caller's; each thing on the board knows its messages.
    unsafe {
        let board = msg!(Id, drag, c"draggingPasteboard");
        let items = msg!(Id, board, c"pasteboardItems");
        (0..msg!(usize, items, c"count"))
            .filter_map(|at| {
                let item = msg!(Id, items, c"objectAtIndex:", usize: at);
                let address = msg!(Id, item, c"stringForType:", Id: NSPasteboardTypeFileURL);
                // (The system knows files by numbers, too: this one has names.)
                let url = msg!(Id, class(c"NSURL"), c"URLWithString:", Id: address);
                read(msg!(Id, url, c"path")).map(Into::into)
            })
            .collect()
    }
}
unsafe extern "C" fn files_over(this: Id, _: Sel, drag: Id) -> usize {
    /// `NSDragOperationCopy`
    const COPY: usize = 1;
    if let Some(hand) = hand(this) {
        // SAFETY: what a drag tells of itself.
        let files = unsafe { files(drag) };
        hand.input.borrow_mut().hover(files);
        hand.due.now();
    }
    COPY
}
unsafe extern "C" fn files_away(this: Id, _: Sel, _: Id) {
    if let Some(hand) = hand(this) {
        hand.input.borrow_mut().hover(Vec::new());
        hand.due.now();
    }
}
unsafe extern "C" fn files_there(this: Id, _: Sel, drag: Id) -> i8 {
    if let Some(hand) = hand(this) {
        // SAFETY: what a drag tells of itself.
        let files = unsafe { files(drag) };
        hand.input.borrow_mut().drop_in(files);
    }
    1
}

// ---------------------------------------------------------------------------------------------------------------------
// The window and the program

unsafe extern "C" fn should_close(this: Id, _: Sel, _: Id) -> i8 {
    if let Some(hand) = hand(this) {
        hand.end();
    }
    // (It is closed once the app is over.)
    0
}
/// Quit was chosen, or somebody logs out: the app sees to everything of its own, and that is the end.
unsafe extern "C" fn should_end(this: Id, _: Sel, _: Id) -> usize {
    /// `NSTerminateCancel`: the end comes by itself, as when the window is closed.
    const NOT_SO: usize = 0;
    if let Some(hand) = hand(this) {
        hand.quit();
    }
    NOT_SO
}
/// Its picture among the programs was pressed.
unsafe extern "C" fn reopened(this: Id, _: Sel, _: Id, _: i8) -> i8 {
    if let Some(hand) = hand(this).filter(|hand| hand.is_small()) {
        // SAFETY: a window of ours.
        unsafe { msg!((), hand.window, c"deminiaturize:", Id: null_mut()) };
    }
    1
}
unsafe extern "C" fn window_told(this: Id, what: Sel, _: Id) {
    let Some(hand) = hand(this) else { return };
    let is = |name: &CStr| what == veylo_base::objc::sel(name);
    if is(c"windowDidBecomeKey:") || is(c"windowDidResignKey:") {
        let is_focused = is(c"windowDidBecomeKey:");
        hand.input.borrow_mut().focus(is_focused);
    } else if is(c"windowWillStartLiveResize:") || is(c"windowDidEndLiveResize:") {
        hand.drags_the_edge(is(c"windowWillStartLiveResize:"));
    } else if is(c"windowDidEnterFullScreen:") || is(c"windowDidExitFullScreen:") {
        hand.changed_full(is(c"windowDidEnterFullScreen:"));
    }
    hand.due.now();
}

/// Makes one object of a class of ours and tells it whose it is.
///
/// # Safety
/// On the main thread; the hand stays until the object is told of none ([`forget`]).
pub unsafe fn make(class: Id, hand: *const Hand) -> Option<veylo_base::objc::Held> {
    // SAFETY: the caller's.
    unsafe {
        let made = veylo_base::objc::Held::ours(msg!(Id, class, c"new"))?;
        veylo_base::objc::set_ours(made.id(), hand);
        Some(made)
    }
}
pub fn forget(object: Id) {
    // SAFETY: an object of one of the two classes above.
    unsafe { veylo_base::objc::set_ours::<Hand>(object, std::ptr::null()) };
}
/// Files may be let go of over it, and it hears of the pointer.
pub fn listens(view: Id) {
    // SAFETY: a list with a name of the system's in it.
    unsafe {
        let kinds = msg!(Id, class(c"NSArray"), c"arrayWithObject:", Id: NSPasteboardTypeFileURL);
        msg!((), view, c"registerForDraggedTypes:", Id: kinds);
        // The pointer is told of wherever it goes over the view, also when the window is not in front.
        /// `NSTrackingMouseEnteredAndExited`, `...MouseMoved`, `...CursorUpdate`, `...ActiveAlways`, `...InVisibleRect`
        const ALL: usize = 1 | 2 | 4 | 0x80 | 0x200;
        let area = msg!(Id, class(c"NSTrackingArea"), c"alloc");
        let area = msg!(
            Id, area, c"initWithRect:options:owner:userInfo:",
            Rect: Rect::default(), usize: ALL, Id: view, Id: null_mut(),
        );
        msg!((), view, c"addTrackingArea:", Id: area);
        msg!((), area, c"release");
    }
}
