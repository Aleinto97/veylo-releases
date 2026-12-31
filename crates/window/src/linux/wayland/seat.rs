//! What somebody in front of the screen does: pointer, keyboard, fingers, and input methods.

use std::io::Read;
use std::time::{Duration, Instant};

use egui::output::IMEOutput;
use egui::{IMEPurpose, MouseWheelSource, PointerButton, TouchPhase, Vec2};

use super::cursor::Cursor;
use super::link::{new, number, size, Link, Proxy, Told};
use super::protocol::*;
use crate::input::{Input, Scrolled, Stroke};
use crate::linux::keys;
use crate::linux::xkb::Keyboard;
use crate::places;

/// Whose place it is, and what is at hand there.
pub struct Seat {
    seat: Proxy,
    pub pointer: Option<Pointer>,
    pub keys: Option<Keys>,
    touch: Option<Proxy>,
    pub words: Option<Words>,
    /// The message of the last press: with it one may ask for what only a hand may ask for.
    pub serial: u32,
}
pub struct Pointer {
    pub proxy: Proxy,
    pub cursor: Cursor,
    /// Where it is, and over which surface.
    pub at: Option<(Proxy, [f32; 2])>,
    scrolled: Scroll,
    /// Fingers are on the pad.
    is_scrolling: bool,
}
/// What belongs together until a `frame`.
#[derive(Default)]
struct Scroll {
    by: Vec2,
    /// In steps of a wheel.
    steps: Vec2,
    is_over: bool,
    is_any: bool,
}
pub struct Keys {
    proxy: Proxy,
    keyboard: Option<Keyboard>,
    /// From when on a key that is held says the same again, and how often. (None: never.)
    pace: Option<(Duration, Duration)>,
    held: Option<(u32, Instant)>,
}
/// An input method, which writes what no key does.
pub struct Words {
    proxy: Proxy,
    /// It writes into this window.
    is_here: bool,
    /// Something is to be written.
    is_on: bool,
    wanted: Option<IMEOutput>,
    draft: Option<(String, i32, i32)>,
    written: Option<String>,
    /// A draft is shown.
    is_drafting: bool,
}

/// Which buttons and fingers something was done with, for whoever draws a frame around the window.
pub enum Deed {
    /// Over this surface, there.
    Point(Proxy, [f32; 2]),
    Press(Proxy, [f32; 2], PointerButton, bool),
    Leave(Proxy),
}

impl Seat {
    pub fn new(seat: Proxy, words: Option<Proxy>) -> Self {
        Self {
            seat,
            pointer: None,
            keys: None,
            touch: None,
            words: words.map(|proxy| Words {
                proxy,
                is_here: false,
                is_on: false,
                wanted: None,
                draft: None,
                written: None,
                is_drafting: false,
            }),
            serial: 0,
        }
    }
    pub fn proxy(&self) -> Proxy {
        self.seat
    }
    /// What there is came, or went.
    pub fn has(&mut self, link: &Link, what: u32, cursor: impl FnOnce(Proxy) -> Cursor) {
        let [has_pointer, has_keys, has_touch] = [1, 2, 4].map(|bit| what & bit != 0);
        // (Letting go of one came later than having one.)
        let end = |proxy, code| link.end(proxy, (link.version(proxy) >= 3).then_some(code));
        if has_pointer && self.pointer.is_none() {
            let proxy = self.make(link, wl_seat::ask::get_pointer, Kind::wl_pointer);
            self.pointer = Some(Pointer {
                proxy,
                cursor: cursor(proxy),
                at: None,
                scrolled: Scroll::default(),
                is_scrolling: false,
            });
        } else if let Some(pointer) = self.pointer.take_if(|_| !has_pointer) {
            end(pointer.proxy, wl_pointer::ask::release);
        }
        if has_keys && self.keys.is_none() {
            let proxy = self.make(link, wl_seat::ask::get_keyboard, Kind::wl_keyboard);
            self.keys = Some(Keys {
                proxy,
                keyboard: None,
                pace: Some((Duration::from_millis(400), Duration::from_millis(40))),
                held: None,
            });
        } else if let Some(keys) = self.keys.take_if(|_| !has_keys) {
            end(keys.proxy, wl_keyboard::ask::release);
        }
        if has_touch && self.touch.is_none() {
            self.touch = Some(self.make(link, wl_seat::ask::get_touch, Kind::wl_touch));
        } else if let Some(touch) = self.touch.take_if(|_| !has_touch) {
            end(touch, wl_touch::ask::release);
        }
    }
    fn make(&self, link: &Link, code: u32, kind: Kind) -> Proxy {
        link.make(self.seat, code, &[new()], kind)
    }

    /// Something of the pointer's. What it did, if it did something.
    pub fn hear_pointer(
        &mut self,
        link: &Link,
        told: &mut Told,
        scale: f32,
        input: &mut Input,
    ) -> Option<Deed> {
        let pointer = self.pointer.as_mut()?;
        match told.code {
            wl_pointer::tell::enter => {
                let serial = told.size();
                let surface = told.object()?;
                let at = [told.part(), told.part()];
                pointer.at = Some((surface, at));
                pointer.cursor.over(Some(serial));
                pointer.cursor.show(link, pointer.proxy, scale);
                return Some(Deed::Point(surface, at));
            }
            wl_pointer::tell::leave => {
                pointer.cursor.over(None);
                pointer.is_scrolling = false;
                let (surface, _) = pointer.at.take()?;
                return Some(Deed::Leave(surface));
            }
            wl_pointer::tell::motion => {
                let _time = told.size();
                let at = [told.part(), told.part()];
                let (surface, old) = pointer.at.as_mut()?;
                *old = at;
                return Some(Deed::Point(*surface, at));
            }
            wl_pointer::tell::button => {
                let (serial, _time) = (told.size(), told.size());
                let button = match told.size() {
                    0x110 => PointerButton::Primary,
                    0x111 => PointerButton::Secondary,
                    0x112 => PointerButton::Middle,
                    // Back and forward, by two names each.
                    0x113 | 0x116 => PointerButton::Extra1,
                    0x114 | 0x115 => PointerButton::Extra2,
                    _ => return None,
                };
                let is_down = told.size() == 1;
                if is_down {
                    self.serial = serial;
                }
                let (surface, at) = pointer.at?;
                return Some(Deed::Press(surface, at, button, is_down));
            }
            wl_pointer::tell::axis => {
                let _time = told.size();
                let is_across = told.size() == 1;
                let by = told.part();
                let scrolled = &mut pointer.scrolled;
                *(if is_across {
                    &mut scrolled.by.x
                } else {
                    &mut scrolled.by.y
                }) += by;
                scrolled.is_any = true;
            }
            wl_pointer::tell::axis_stop => {
                pointer.scrolled.is_over = true;
                pointer.scrolled.is_any = true;
            }
            // (The second one in hundred-and-twentieths of a step: some wheels know less than one.)
            wl_pointer::tell::axis_discrete | wl_pointer::tell::axis_value120 => {
                let is_across = told.size() == 1;
                let steps = told.number() as f32;
                let steps = match told.code == wl_pointer::tell::axis_value120 {
                    true => steps / 120.0,
                    false => steps,
                };
                let all = &mut pointer.scrolled.steps;
                *(if is_across { &mut all.x } else { &mut all.y }) += steps;
                pointer.scrolled.is_any = true;
            }
            wl_pointer::tell::frame => pointer.scroll(scale, input),
            _ => {}
        }
        // (An old compositor says nothing of what belongs together.)
        if link.version(pointer.proxy) < 5 {
            pointer.scroll(scale, input);
        }
        None
    }

    pub fn hear_keys(
        &mut self,
        told: &mut Told,
        surface: Proxy,
        input: &mut Input,
        pasted: &mut dyn FnMut() -> Option<String>,
    ) {
        let Some(keys) = &mut self.keys else { return };
        match told.code {
            wl_keyboard::tell::keymap => {
                let format = told.size();
                let file = told.file().map(std::fs::File::from);
                let long = told.size();
                let mut description = Vec::new();
                // (The place in the file is shared with everybody who got it: where it stands is no matter of ours.)
                let read = file.filter(|_| format == 1).map(|file| {
                    let from = std::io::BufReader::new(At { file, at: 0 });
                    from.take(u64::from(long)).read_to_end(&mut description)
                });
                if matches!(read, Some(Ok(_))) {
                    match Keyboard::new(&description) {
                        Ok(keyboard) => keys.keyboard = Some(keyboard),
                        Err(why) => eprintln!("veylo: the keyboard: {why}"),
                    }
                }
            }
            wl_keyboard::tell::enter => {
                let _serial = told.size();
                if told.object() == Some(surface) {
                    input.focus(true);
                }
            }
            wl_keyboard::tell::leave => {
                let _serial = told.size();
                keys.held = None;
                if let Some(keyboard) = &mut keys.keyboard {
                    keyboard.forget();
                }
                // (A surface that is gone already is none.)
                if told.object().is_none_or(|left| left == surface) {
                    input.focus(false);
                }
            }
            wl_keyboard::tell::key => {
                let (serial, _time, code) = (told.size(), told.size(), told.size());
                let state = told.size();
                let is_down = state != 0;
                if state == 1 {
                    self.serial = serial;
                    let repeats = keys.keyboard.as_ref().is_some_and(|all| all.repeats(code));
                    if let Some((first, _)) = keys.pace.filter(|_| repeats) {
                        keys.held = Some((code, Instant::now() + first));
                    }
                } else if keys.held.is_some_and(|(held, _)| held == code) {
                    keys.held = None;
                }
                keys.say(code, is_down, input, pasted);
            }
            wl_keyboard::tell::modifiers => {
                let _serial = told.size();
                let state = [told.size(), told.size(), told.size(), told.size()];
                if let Some(keyboard) = &mut keys.keyboard {
                    input.hold(keyboard.hold(state));
                }
            }
            wl_keyboard::tell::repeat_info => {
                let (rate, first) = (told.number(), told.number());
                let pace = (rate > 0).then(|| {
                    let first = Duration::from_millis(first.max(0).cast_unsigned().into());
                    (first, Duration::from_secs(1) / rate.cast_unsigned())
                });
                keys.pace = pace;
                keys.held = keys.held.filter(|_| pace.is_some());
            }
            _ => {}
        }
    }
    /// How long it is until a key that is held says the same again.
    pub fn next(&self) -> Option<Duration> {
        let (_, at) = self.keys.as_ref()?.held?;
        Some(at.saturating_duration_since(Instant::now()))
    }
    /// What is held says the same again, if it is time.
    pub fn again(&mut self, input: &mut Input, pasted: &mut dyn FnMut() -> Option<String>) {
        let Some(keys) = &mut self.keys else { return };
        let (Some((code, at)), Some((_, each))) = (keys.held, keys.pace) else {
            return;
        };
        let now = Instant::now();
        if at <= now {
            // (What was missed while something took long does not come all at once.)
            keys.held = Some((code, (at + each).max(now)));
            keys.say(code, true, input, pasted);
        }
    }

    pub fn hear_touch(&mut self, told: &mut Told, surface: Proxy, scale: f32, input: &mut Input) {
        // (Where a finger was that goes says only what was said before; it is not looked at.)
        match told.code {
            wl_touch::tell::down => {
                let (serial, _time) = (told.size(), told.size());
                self.serial = serial;
                let is_here = told.object() == Some(surface);
                let finger = told.number();
                let at = [told.part() * scale, told.part() * scale];
                if is_here {
                    input.touch(finger as u64, TouchPhase::Start, at, None);
                }
            }
            wl_touch::tell::up => {
                let (_serial, _time) = (told.size(), told.size());
                input.lift(told.number() as u64, TouchPhase::End);
            }
            wl_touch::tell::motion => {
                let _time = told.size();
                let finger = told.number();
                let at = [told.part() * scale, told.part() * scale];
                input.touch(finger as u64, TouchPhase::Move, at, None);
            }
            wl_touch::tell::cancel => input.lift_all(),
            _ => {}
        }
    }
}
impl Pointer {
    fn scroll(&mut self, scale: f32, input: &mut Input) {
        let scrolled = std::mem::take(&mut self.scrolled);
        if !scrolled.is_any {
            return;
        }
        let is_wheel = scrolled.steps != Vec2::ZERO;
        let phase = match (scrolled.is_over, is_wheel || self.is_scrolling) {
            (true, _) => TouchPhase::End,
            (false, true) => TouchPhase::Move,
            (false, false) => TouchPhase::Start,
        };
        self.is_scrolling = !scrolled.is_over && !is_wheel;
        // (Down is where the page goes here, and where the eyes go there.)
        let by = match is_wheel {
            true => Scrolled::Lines(-scrolled.steps),
            false => Scrolled::Pixels(-scrolled.by * scale),
        };
        input.scroll(by, phase, MouseWheelSource::Unknown);
    }
}
impl Keys {
    fn say(
        &mut self,
        code: u32,
        is_down: bool,
        input: &mut Input,
        pasted: &mut dyn FnMut() -> Option<String>,
    ) {
        let Some(keyboard) = &mut self.keyboard else {
            return;
        };
        let said = keyboard.say(code, is_down);
        let stroke = Stroke {
            key: keys::by_name(said.symbol),
            place: places::by_place(code),
            is_down,
            text: said.text,
        };
        input.key(stroke, pasted);
    }
}
/// A file, read from a place of our own.
struct At {
    file: std::fs::File,
    at: u64,
}
impl Read for At {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let count = std::os::unix::fs::FileExt::read_at(&self.file, into, self.at)?;
        self.at += count as u64;
        Ok(count)
    }
}

impl Words {
    pub fn hear(&mut self, link: &Link, told: &mut Told, scale: f32, input: &mut Input) {
        match told.code {
            zwp_text_input_v3::tell::enter => {
                self.is_here = true;
                if let Some(wanted) = self.wanted.filter(|_| self.is_on) {
                    self.begin(link, &wanted, scale);
                }
            }
            zwp_text_input_v3::tell::leave => {
                self.is_here = false;
                self.end(link, input);
            }
            zwp_text_input_v3::tell::preedit_string => {
                let text = told.text().unwrap_or_default();
                self.draft = Some((text, told.number(), told.number()));
            }
            zwp_text_input_v3::tell::commit_string => self.written = told.text(),
            // (What stands around is never told, so nothing of it is to go: `delete_surrounding_text`.)
            zwp_text_input_v3::tell::done => {
                let (draft, written) = (self.draft.take(), self.written.take());
                let draft = draft.filter(|(text, ..)| !text.is_empty());
                if self.is_drafting && (written.is_some() || draft.is_none()) {
                    self.is_drafting = false;
                    input.compose(String::new(), None);
                }
                if let Some(text) = written {
                    input.write(text);
                }
                if let Some((text, from, to)) = draft {
                    self.is_drafting = true;
                    // (Bytes there, characters here.)
                    let count = |to: i32| {
                        let part = text.get(..usize::try_from(to).ok()?)?;
                        Some(part.chars().count())
                    };
                    let caret = count(from)
                        .zip(count(to))
                        .map(|(from, to)| from..to.max(from));
                    input.compose(text, caret);
                }
            }
            _ => {}
        }
    }
    /// Something is to be written there, or nothing any more.
    pub fn want(&mut self, link: &Link, wanted: Option<IMEOutput>, scale: f32, input: &mut Input) {
        let was_on = std::mem::replace(&mut self.is_on, wanted.is_some());
        let before = std::mem::replace(&mut self.wanted, wanted);
        if !self.is_here {
            return;
        }
        match (wanted, before) {
            (None, _) if was_on => self.end(link, input),
            (Some(wanted), _) if !was_on || wanted.should_interrupt_composition => {
                if was_on {
                    self.end(link, input);
                }
                self.begin(link, &wanted, scale);
            }
            (Some(wanted), Some(before))
                if (wanted.cursor_rect, wanted.purpose) != (before.cursor_rect, before.purpose) =>
            {
                self.place(link, &wanted, scale);
                link.ask(self.proxy, zwp_text_input_v3::ask::commit, &[]);
            }
            _ => {}
        }
    }
    fn begin(&self, link: &Link, wanted: &IMEOutput, scale: f32) {
        link.ask(self.proxy, zwp_text_input_v3::ask::enable, &[]);
        self.place(link, wanted, scale);
        link.ask(self.proxy, zwp_text_input_v3::ask::commit, &[]);
    }
    /// Where it is written and what: `scale` makes the window's points of the app's.
    fn place(&self, link: &Link, wanted: &IMEOutput, scale: f32) {
        let (hint, purpose) = match wanted.purpose {
            IMEPurpose::Normal => (0, 0),
            // Not to be learned, and not to be shown.
            IMEPurpose::Password => (0x80, 8),
            IMEPurpose::Terminal => (0, 13),
        };
        let kind = [size(hint), size(purpose)];
        link.ask(self.proxy, zwp_text_input_v3::ask::set_content_type, &kind);
        let at = wanted.cursor_rect * scale;
        let at = [
            at.min.x,
            at.min.y,
            at.width().max(1.0),
            at.height().max(1.0),
        ];
        let at = at.map(|side| number(side.round() as i32));
        link.ask(
            self.proxy,
            zwp_text_input_v3::ask::set_cursor_rectangle,
            &at,
        );
    }
    fn end(&mut self, link: &Link, input: &mut Input) {
        link.ask(self.proxy, zwp_text_input_v3::ask::disable, &[]);
        link.ask(self.proxy, zwp_text_input_v3::ask::commit, &[]);
        (self.draft, self.written) = (None, None);
        if std::mem::take(&mut self.is_drafting) {
            input.compose(String::new(), None);
        }
    }
}
