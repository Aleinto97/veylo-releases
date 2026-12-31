//! What happens to a window, told as the interface wants to hear it.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use egui::{
    pos2, vec2, Event, ImeEvent, Key, Modifiers, MouseWheelSource, MouseWheelUnit, PointerButton,
    Pos2, RawInput, Rect, TouchDeviceId, TouchId, TouchPhase, Vec2, ViewportId, ViewportInfo,
};

/// A key that went down or up.
pub struct Stroke {
    /// What it says on it in the language of the keyboard, and what stands there on an American one. (Where a keyboard
    /// has no Latin letters, that is how it copies and pastes.)
    pub key: Option<Key>,
    pub place: Option<Key>,
    pub is_down: bool,
    /// What it writes.
    pub text: Option<String>,
}
/// How far something was scrolled.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scrolled {
    /// By the steps of a wheel.
    Lines(Vec2),
    /// As far as fingers went, in pixels.
    Pixels(Vec2),
}

/// All that came in since the frame before.
pub struct Input {
    began: Instant,
    events: Vec<Event>,
    dropped: Vec<PathBuf>,
    hovered: Vec<PathBuf>,
    /// Pixels in a point: the screen's own, times what the app makes of it.
    scale: f32,
    modifiers: Modifiers,
    pointer: Option<Pos2>,
    /// The fingers on the screen, and where; the first one that came is the pointer as well.
    fingers: Vec<(u64, [f32; 2])>,
    finger: Option<u64>,
    is_focused: bool,
}
impl Default for Input {
    fn default() -> Self {
        Self {
            began: Instant::now(),
            events: Vec::new(),
            dropped: Vec::new(),
            hovered: Vec::new(),
            scale: 1.0,
            modifiers: Modifiers::NONE,
            pointer: None,
            fingers: Vec::new(),
            finger: None,
            is_focused: false,
        }
    }
}
impl Input {
    /// Nothing is to be told yet.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.dropped.is_empty()
    }
    pub fn is_focused(&self) -> bool {
        self.is_focused
    }
    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }
    fn place(&self, [x, y]: [f32; 2]) -> Pos2 {
        pos2(x / self.scale, y / self.scale)
    }

    /// The pointer is there, in pixels from the window's corner.
    pub fn point(&mut self, at: [f32; 2]) {
        let at = self.place(at);
        self.pointer = Some(at);
        self.events.push(Event::PointerMoved(at));
    }
    /// The pointer is there already, as far as one was told.
    pub fn is_at(&self, at: [f32; 2]) -> bool {
        self.pointer == Some(self.place(at))
    }
    /// It left the window.
    pub fn leave(&mut self) {
        self.pointer = None;
        self.events.push(Event::PointerGone);
    }
    pub fn button(&mut self, button: PointerButton, is_down: bool) {
        if let Some(pos) = self.pointer {
            self.events.push(Event::PointerButton {
                pos,
                button,
                pressed: is_down,
                modifiers: self.modifiers,
            });
        }
    }
    /// The middle button wrote what is selected somewhere, where the pointer is.
    pub fn paste_there(&mut self, text: Option<String>) {
        let text = text.map(lines).filter(|text| !text.is_empty());
        if let Some((pos, text)) = self.pointer.zip(text) {
            self.events.push(Event::MiddleClickPaste { pos, text });
        }
    }
    pub fn scroll(&mut self, by: Scrolled, phase: TouchPhase, source: MouseWheelSource) {
        let (unit, delta) = match by {
            Scrolled::Lines(by) => (MouseWheelUnit::Line, by),
            Scrolled::Pixels(by) => (MouseWheelUnit::Point, by / self.scale),
        };
        self.events.push(Event::MouseWheel {
            unit,
            delta,
            phase,
            source,
            modifiers: self.modifiers,
        });
    }
    /// Two fingers went apart (more than one) or together.
    #[cfg(target_os = "macos")]
    pub fn zoom(&mut self, by: f32) {
        self.events.push(Event::Zoom(by));
    }
    /// A finger on the screen, by its number. The first one is the pointer, too, until it goes.
    pub fn touch(&mut self, finger: u64, phase: TouchPhase, at: [f32; 2], force: Option<f32>) {
        self.events.push(Event::Touch {
            device_id: TouchDeviceId(0),
            id: TouchId(finger),
            phase,
            pos: self.place(at),
            force,
        });
        match (
            self.fingers.iter_mut().find(|(known, _)| *known == finger),
            phase,
        ) {
            (_, TouchPhase::End | TouchPhase::Cancel) => {
                self.fingers.retain(|(known, _)| *known != finger);
            }
            (Some((_, there)), _) => *there = at,
            (None, _) => self.fingers.push((finger, at)),
        }
        if *self.finger.get_or_insert(finger) != finger {
            return;
        }
        match phase {
            TouchPhase::Start => {
                self.point(at);
                self.button(PointerButton::Primary, true);
            }
            TouchPhase::Move => self.point(at),
            TouchPhase::End | TouchPhase::Cancel => {
                self.finger = None;
                if phase == TouchPhase::End {
                    self.button(PointerButton::Primary, false);
                }
                self.leave();
            }
        }
    }

    /// A finger that goes where it was last.
    pub fn lift(&mut self, finger: u64, phase: TouchPhase) {
        let there = self.fingers.iter().find(|(known, _)| *known == finger);
        if let Some((_, at)) = there.copied() {
            self.touch(finger, phase, at, None);
        }
    }
    /// All of them were meant for somebody else.
    pub fn lift_all(&mut self) {
        while let Some((finger, _)) = self.fingers.first().copied() {
            self.lift(finger, TouchPhase::Cancel);
        }
    }

    pub fn hold(&mut self, modifiers: Modifiers) {
        if self.modifiers != modifiers {
            self.modifiers = modifiers;
            self.events.push(Event::ModifiersChanged(modifiers));
        }
    }
    /// `pasted`: what there is to be pasted.
    pub fn key(&mut self, stroke: Stroke, pasted: &mut dyn FnMut() -> Option<String>) {
        let modifiers = self.modifiers;
        if let Some(key) = stroke.key.or(stroke.place) {
            if stroke.is_down {
                if cuts(modifiers, key) {
                    return self.events.push(Event::Cut);
                }
                if copies(modifiers, key) {
                    return self.events.push(Event::Copy);
                }
                if pastes(modifiers, key) {
                    let text = pasted().map(lines);
                    self.events
                        .extend(text.filter(|text| !text.is_empty()).map(Event::Paste));
                    return;
                }
            }
            self.events.push(Event::Key {
                key,
                physical_key: stroke.place,
                pressed: stroke.is_down,
                // (The interface sees that for itself.)
                repeat: false,
                modifiers,
            });
        }
        // What is written with one of these held down is no text, but a command.
        let is_command = modifiers.ctrl || modifiers.command || modifiers.mac_cmd;
        if stroke.is_down && !is_command {
            self.events
                .extend(stroke.text.filter(|text| is_text(text)).map(Event::Text));
        }
    }
    /// Something is being put together that is not written yet; the caret is there in it (in characters). Nothing: it
    /// was given up.
    pub fn compose(&mut self, text: String, caret: Option<std::ops::Range<usize>>) {
        self.events.push(Event::Ime(ImeEvent::Preedit {
            text,
            active_range_chars: caret,
        }));
    }
    /// What was put together is written.
    pub fn write(&mut self, text: String) {
        self.events.push(Event::Ime(ImeEvent::Commit(text)));
    }
    /// So many characters before the caret and after it go.
    pub fn erase(&mut self, before: usize, after: usize) {
        self.events.push(Event::Ime(ImeEvent::DeleteSurrounding {
            before_chars: before,
            after_chars: after,
        }));
    }
    pub fn focus(&mut self, is_focused: bool) {
        if self.is_focused != is_focused {
            self.is_focused = is_focused;
            self.events.push(Event::WindowFocused(is_focused));
            if !is_focused {
                // (Nobody tells when they are let go of in another window.)
                self.hold(Modifiers::NONE);
            }
        }
    }
    /// Files are held over the window, or were taken away again (none).
    pub fn hover(&mut self, files: Vec<PathBuf>) {
        self.hovered = files;
    }
    pub fn drop_in(&mut self, files: Vec<PathBuf>) {
        self.hovered.clear();
        self.dropped.extend(files);
    }

    /// Everything for the next frame. `size`: of the window in pixels; `own`: pixels in a point of its screen; `zoom`:
    /// what the app makes of that.
    pub fn take(
        &mut self,
        size: [u32; 2],
        own: f32,
        zoom: f32,
        mut viewport: ViewportInfo,
    ) -> RawInput {
        self.scale = own * zoom;
        let points = vec2(size[0] as f32, size[1] as f32) / self.scale;
        // (One that is hidden may have no size at all: then it is as it was.)
        let screen =
            (points.x > 0.0 && points.y > 0.0).then(|| Rect::from_min_size(Pos2::ZERO, points));
        viewport.native_pixels_per_point = Some(own);
        viewport.focused = Some(self.is_focused);
        viewport.inner_rect = viewport.inner_rect.or(screen);
        RawInput {
            viewport_id: ViewportId::ROOT,
            viewports: std::iter::once((ViewportId::ROOT, viewport)).collect(),
            screen_rect: screen,
            time: Some(self.began.elapsed().as_secs_f64()),
            events: std::mem::take(&mut self.events),
            hovered_files: (self.hovered.iter())
                .map(|path| egui::HoveredFile {
                    path: Some(path.clone()),
                    ..Default::default()
                })
                .collect(),
            dropped_files: (self.dropped.drain(..))
                .map(|path| Arc::new(Dropped(path)) as _)
                .collect(),
            focused: self.is_focused,
            ..RawInput::default()
        }
    }
    /// Pixels in a point, before the first frame and when it changes in between.
    pub fn set_scale(&mut self, scale: f32) {
        self.scale = scale.max(0.01);
    }
}
/// A file that was let go of over the window.
#[derive(Debug)]
struct Dropped(PathBuf);
impl egui::DroppedFile for Dropped {
    fn path(&self) -> &std::path::Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        std::fs::read(&self.0).map_err(|e| e.to_string())
    }
}

/// Lines that end as they do here.
fn lines(text: String) -> String {
    match text.contains('\r') {
        true => text.replace("\r\n", "\n"),
        false => text,
    }
}
/// Something that can be read, and not what a key sends that writes nothing. (A new line is the Enter key's.)
fn is_text(text: &str) -> bool {
    let is_private =
        |c: char| matches!(c, '\u{e000}'..='\u{f8ff}' | '\u{f0000}'..='\u{ffffd}' | '\u{100000}'..);
    !text.is_empty() && !text.chars().any(|c| c.is_ascii_control() || is_private(c))
}
fn cuts(modifiers: Modifiers, key: Key) -> bool {
    key == Key::Cut
        || modifiers.command_only() && key == Key::X
        || cfg!(windows) && modifiers.shift && key == Key::Delete
}
fn copies(modifiers: Modifiers, key: Key) -> bool {
    key == Key::Copy
        || modifiers.command_only() && key == Key::C
        || cfg!(windows) && modifiers.ctrl && key == Key::Insert
}
fn pastes(modifiers: Modifiers, key: Key) -> bool {
    key == Key::Paste
        || modifiers.command_only() && key == Key::V
        || cfg!(windows) && modifiers.shift && key == Key::Insert
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(key: Key, text: &str) -> Stroke {
        Stroke {
            key: Some(key),
            place: Some(key),
            is_down: true,
            text: (!text.is_empty()).then(|| text.to_owned()),
        }
    }
    fn events(input: &mut Input) -> Vec<Event> {
        input
            .take([800, 600], 2.0, 1.0, ViewportInfo::default())
            .events
    }

    #[test]
    fn a_command_writes_nothing() {
        let mut input = Input::default();
        let mut none = || None;
        input.key(stroke(Key::A, "a"), &mut none);
        input.key(stroke(Key::Enter, "\r"), &mut none);
        assert!(
            matches!(&events(&mut input)[..], [Event::Key { .. }, Event::Text(a), Event::Key { .. }] if a == "a")
        );
        let ctrl = Modifiers {
            ctrl: true,
            command: !cfg!(target_os = "macos"),
            ..Modifiers::NONE
        };
        input.hold(ctrl);
        input.key(stroke(Key::W, "w"), &mut none);
        let told = events(&mut input);
        assert!(
            matches!(&told[..], [Event::ModifiersChanged(_), Event::Key { modifiers, .. }] if *modifiers == ctrl)
        );
        input.hold(Modifiers::COMMAND);
        events(&mut input);
        input.key(stroke(Key::C, "c"), &mut none);
        input.key(stroke(Key::X, "x"), &mut none);
        input.key(stroke(Key::V, "v"), &mut || Some("two\r\nlines".into()));
        input.key(stroke(Key::V, "v"), &mut none);
        let told = events(&mut input);
        assert!(
            matches!(&told[..], [Event::Copy, Event::Cut, Event::Paste(text)] if text == "two\nlines"),
            "{told:?}"
        );
    }

    /// The first finger is the pointer, the others are not; and once it is lifted there is no pointer any more.
    #[test]
    fn the_first_finger_points() {
        let mut input = Input::default();
        input.take([800, 600], 2.0, 1.0, ViewportInfo::default());
        input.touch(7, TouchPhase::Start, [100.0, 50.0], None);
        input.touch(9, TouchPhase::Start, [10.0, 10.0], None);
        input.touch(9, TouchPhase::End, [10.0, 10.0], None);
        input.touch(7, TouchPhase::Move, [120.0, 50.0], None);
        input.touch(7, TouchPhase::End, [120.0, 50.0], None);
        let told = events(&mut input);
        let pointer: Vec<_> = told
            .iter()
            .filter(|event| !matches!(event, Event::Touch { .. }))
            .collect();
        assert_eq!((told.len(), pointer.len()), (10, 5));
        assert!(matches!(pointer[0], Event::PointerMoved(at) if *at == pos2(50.0, 25.0)));
        assert!(matches!(
            pointer[1],
            Event::PointerButton { pressed: true, .. }
        ));
        assert!(matches!(pointer[2], Event::PointerMoved(at) if *at == pos2(60.0, 25.0)));
        assert!(matches!(
            pointer[3],
            Event::PointerButton { pressed: false, .. }
        ));
        assert!(matches!(pointer[4], Event::PointerGone));
        // Whoever cancels lets nothing go: it was no press.
        input.touch(1, TouchPhase::Start, [0.0, 0.0], None);
        input.touch(1, TouchPhase::Cancel, [0.0, 0.0], None);
        let told = events(&mut input);
        assert!(!told
            .iter()
            .any(|event| matches!(event, Event::PointerButton { pressed: false, .. })));
    }

    #[test]
    fn what_cannot_be_read_is_no_text() {
        assert!(is_text("é") && is_text("漢字") && is_text(" "));
        assert!(!is_text("") && !is_text("\u{8}") && !is_text("\u{f728}") && !is_text("\t"));
    }
}
