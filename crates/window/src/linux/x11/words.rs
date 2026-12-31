//! What keys write, by X's own input methods.

use std::ffi::{c_char, c_int, c_long, c_ulong, c_ushort, c_void, CStr};
use std::ptr::{null, null_mut};
use std::sync::Mutex;

use super::library::{Handle, Id, KeyEvent, Point};
use super::server::Server;

unsafe extern "C" {
    fn setlocale(what: c_int, how: *const c_char) -> *const c_char;
}

/// Something an input method does with what is not written yet.
#[derive(Debug, PartialEq)]
pub enum Draft {
    /// It is this now, and the caret is there in it (in characters). Nothing: there is none any more.
    Shown(Vec<char>, usize),
    /// All of it: the input method is gone.
    Lost,
}
/// What the callbacks say. (They are called from within the library, on the window's own thread.)
#[derive(Default)]
struct Heard {
    draft: Vec<char>,
    said: Vec<Draft>,
}

/// An input method, or what X puts together by itself: accents on letters.
pub struct Words {
    method: Handle,
    context: Handle,
    /// Where the callbacks lay down what they are told.
    heard: Box<Mutex<Heard>>,
    _calls: Box<[Callback; 5]>,
    spot: Option<[i32; 2]>,
}
/// `XIMCallback`.
#[repr(C)]
struct Callback {
    with: *const c_void,
    call: unsafe extern "C" fn(Handle, *const Mutex<Heard>, *const DrawnDraft) -> c_int,
}
/// `XIMPreeditDrawCallbackStruct`.
#[repr(C)]
struct DrawnDraft {
    caret: c_int,
    first: c_int,
    many: c_int,
    text: *const DraftText,
}
/// `XIMText`.
#[repr(C)]
struct DraftText {
    long: c_ushort,
    looks: *const c_ulong,
    is_wide: c_int,
    text: *const c_void,
}
/// `XIMStyles`.
#[repr(C)]
struct Styles {
    count: c_ushort,
    all: *const c_ulong,
}
/// Drafts are shown where they are written, by us; or somewhere, by the input method; or not at all. The rest of what
/// it has to say it shows by itself.
const SHOWN_HERE: c_ulong = 0x0002 | 0x0400;
const SHOWN_THERE: c_ulong = 0x0008 | 0x0400;
const NOT_SHOWN: c_ulong = 0x0010 | 0x0800;

impl Words {
    /// None: keys write what stands on them.
    pub fn new(server: &Server, window: Id) -> Option<Self> {
        let (x, display) = (server.x, server.display);
        // SAFETY: the calls X's papers describe, each list ended by nothing; what the callbacks are given stays as long as
        // the context.
        unsafe {
            /// `LC_CTYPE`: how letters are written, as the system has it.
            const LETTERS: c_int = 0;
            setlocale(LETTERS, c"".as_ptr());
            (x.set_modifiers)(c"".as_ptr());
            let nothing = null_mut::<c_void>();
            let mut method = (x.words)(display, nothing, nothing, nothing);
            if method.is_null() {
                // (The one that is set does not answer: X's own.)
                (x.set_modifiers)(c"@im=none".as_ptr());
                method = (x.words)(display, nothing, nothing, nothing);
            }
            if method.is_null() {
                return None;
            }
            let mut styles: *const Styles = null();
            (x.words_get)(
                method,
                c"queryInputStyle".as_ptr(),
                &raw mut styles,
                nothing,
            );
            let known: Vec<c_ulong> = match styles.as_ref() {
                Some(styles) if !styles.all.is_null() => {
                    std::slice::from_raw_parts(styles.all, usize::from(styles.count)).to_vec()
                }
                _ => Vec::new(),
            };
            if !styles.is_null() {
                (x.free)(styles.cast_mut().cast());
            }
            let wanted = [SHOWN_HERE, SHOWN_THERE, NOT_SHOWN];
            let Some(style) = wanted.into_iter().find(|style| known.contains(style)) else {
                (x.words_end)(method);
                return None;
            };
            let heard = Box::new(Mutex::new(Heard::default()));
            let with = (&raw const *heard).cast();
            let calls = Box::new([
                Callback { with, call: begin },
                Callback { with, call: draw },
                Callback { with, call: caret },
                Callback { with, call: end },
                Callback { with, call: gone },
            ]);
            (x.words_set)(
                method,
                c"destroyCallback".as_ptr(),
                &raw const calls[4],
                nothing,
            );
            let drawn = match style {
                SHOWN_HERE => (x.list)(
                    0,
                    c"preeditStartCallback".as_ptr(),
                    &raw const calls[0],
                    c"preeditDrawCallback".as_ptr(),
                    &raw const calls[1],
                    c"preeditCaretCallback".as_ptr(),
                    &raw const calls[2],
                    c"preeditDoneCallback".as_ptr(),
                    &raw const calls[3],
                    nothing,
                ),
                _ => nothing,
            };
            let (is, of) = (c"inputStyle".as_ptr(), c"clientWindow".as_ptr());
            let context = match drawn.is_null() {
                true => (x.draft)(method, is, style, of, window, nothing),
                false => {
                    let name = c"preeditAttributes".as_ptr();
                    let context = (x.draft)(method, is, style, of, window, name, drawn, nothing);
                    (x.free)(drawn);
                    context
                }
            };
            if context.is_null() {
                (x.words_end)(method);
                return None;
            }
            Some(Self {
                method,
                context,
                heard,
                _calls: calls,
                spot: None,
            })
        }
    }
    /// The events it has to have besides.
    pub fn events(&self, server: &Server) -> c_long {
        let mut events: c_ulong = 0;
        let nothing = null_mut::<c_void>();
        // SAFETY: its own context, and a place for a number.
        unsafe {
            (server.x.draft_get)(
                self.context,
                c"filterEvents".as_ptr(),
                &raw mut events,
                nothing,
            );
        }
        events as c_long
    }
    pub fn focus(&self, server: &Server, is_focused: bool) {
        // SAFETY: its own context.
        unsafe {
            match is_focused {
                true => (server.x.draft_focus)(self.context),
                false => (server.x.draft_leave)(self.context),
            }
        }
    }
    /// What a key says and writes.
    pub fn say(&self, server: &Server, event: &mut KeyEvent) -> (u32, Option<String>) {
        let mut buffer = vec![0_u8; 64];
        let (mut symbol, mut status) = (0, 0);
        // SAFETY: its own context, a press of a key, and a buffer as long as it says.
        let mut read = |buffer: &mut Vec<u8>| unsafe {
            (server.x.text)(
                self.context,
                event,
                buffer.as_mut_ptr().cast(),
                buffer.len() as c_int,
                &mut symbol,
                &mut status,
            )
        };
        let mut long = read(&mut buffer);
        // (More than fits: it says how much.)
        if long > buffer.len() as c_int {
            buffer.resize(long as usize + 1, 0);
            long = read(&mut buffer);
        }
        // 2: only text, 3: only a symbol, 4: both.
        let text = matches!(status, 2 | 4) && long > 0;
        buffer.truncate(usize::try_from(long).unwrap_or(0));
        let text = text.then(|| String::from_utf8_lossy(&buffer).into_owned());
        let symbol = if matches!(status, 3 | 4) { symbol } else { 0 };
        (symbol as u32, text)
    }
    /// What happened to the draft since the last time.
    pub fn drafts(&self) -> Vec<Draft> {
        let mut heard = self.heard.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut heard.said)
    }
    /// It is written there, in pixels of the window.
    pub fn place(&mut self, server: &Server, spot: [i32; 2]) {
        if self.spot.replace(spot) == Some(spot) {
            return;
        }
        let side = |side: i32| side.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        let point = Point {
            x: side(spot[0]),
            y: side(spot[1]),
        };
        let nothing = null_mut::<c_void>();
        // SAFETY: lists ended by nothing; the point is read during the call.
        unsafe {
            let at = (server.x.list)(0, c"spotLocation".as_ptr(), &raw const point, nothing);
            if !at.is_null() {
                (server.x.draft_set)(self.context, c"preeditAttributes".as_ptr(), at, nothing);
                (server.x.free)(at);
            }
        }
    }
    /// What is not written yet is given up.
    pub fn give_up(&self, server: &Server) {
        // SAFETY: its own context; a text that comes back is ours to free.
        unsafe {
            let left = (server.x.draft_reset)(self.context);
            if !left.is_null() {
                (server.x.free)(left.cast());
            }
        }
    }
    pub fn end(self, server: &Server) {
        // SAFETY: each once, in this order.
        unsafe {
            (server.x.draft_end)(self.context);
            (server.x.words_end)(self.method);
        }
    }
}
/// # Safety
/// `with` is what [`Words::new`] gave.
unsafe fn heard<'a>(with: *const Mutex<Heard>) -> std::sync::MutexGuard<'a, Heard> {
    // SAFETY: the caller's.
    unsafe { &*with }.lock().unwrap_or_else(|e| e.into_inner())
}
unsafe extern "C" fn begin(_: Handle, with: *const Mutex<Heard>, _: *const DrawnDraft) -> c_int {
    // SAFETY: what was given with the call.
    unsafe { heard(with) }.draft.clear();
    // (It may be as long as it likes.)
    -1
}
unsafe extern "C" fn end(_: Handle, with: *const Mutex<Heard>, _: *const DrawnDraft) -> c_int {
    // SAFETY: as above.
    let mut heard = unsafe { heard(with) };
    heard.draft.clear();
    heard.said.push(Draft::Shown(Vec::new(), 0));
    0
}
unsafe extern "C" fn gone(_: Handle, with: *const Mutex<Heard>, _: *const DrawnDraft) -> c_int {
    // SAFETY: as above.
    unsafe { heard(with) }.said.push(Draft::Lost);
    0
}
unsafe extern "C" fn caret(_: Handle, _: *const Mutex<Heard>, _: *const DrawnDraft) -> c_int {
    // (Where it goes is told with the next draft.)
    0
}
unsafe extern "C" fn draw(_: Handle, with: *const Mutex<Heard>, drawn: *const DrawnDraft) -> c_int {
    // SAFETY: what was given with the call, and what the library says it hands over.
    unsafe {
        let Some(drawn) = drawn.as_ref() else {
            return 0;
        };
        let new: Vec<char> = match drawn.text.as_ref() {
            Some(text) if !text.text.is_null() && text.is_wide == 0 => {
                let text = CStr::from_ptr(text.text.cast::<c_char>());
                text.to_string_lossy().chars().collect()
            }
            Some(text) if !text.text.is_null() => {
                let many = usize::from(text.long);
                // (`wchar_t`: which sign its numbers have depends on the processor, and letters have none.)
                let wide = std::slice::from_raw_parts(text.text.cast::<u32>(), many);
                let letters = wide.iter().map(|letter| char::from_u32(*letter));
                letters.map(|letter| letter.unwrap_or('\u{fffd}')).collect()
            }
            _ => Vec::new(),
        };
        let mut heard = heard(with);
        let long = heard.draft.len();
        let first = usize::try_from(drawn.first).unwrap_or(0).min(long);
        let last = first
            .saturating_add(usize::try_from(drawn.many).unwrap_or(long))
            .min(long);
        heard.draft.splice(first..last, new);
        let caret = usize::try_from(drawn.caret)
            .unwrap_or(0)
            .min(heard.draft.len());
        let draft = heard.draft.clone();
        heard.said.push(Draft::Shown(draft, caret));
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_is_changed_part_by_part() {
        let place = Mutex::new(Heard::default());
        let tell = |first, many, caret, text: Option<&CStr>| {
            let text = text.map(|text| DraftText {
                long: 0,
                looks: null(),
                is_wide: 0,
                text: text.as_ptr().cast(),
            });
            let drawn = DrawnDraft {
                caret,
                first,
                many,
                text: text.as_ref().map_or(null(), |text| text),
            };
            // SAFETY: as the library would.
            unsafe { draw(null_mut(), &place, &drawn) };
        };
        tell(0, 0, 2, Some(c"nì"));
        tell(1, 1, 3, Some(c"ìh"));
        tell(0, 1, 9, None);
        tell(5, 9, -1, Some(c"!"));
        // SAFETY: as above.
        unsafe { end(null_mut(), &place, null()) };
        let said = std::mem::take(&mut place.lock().unwrap().said);
        let shown = |text: &str, caret| Draft::Shown(text.chars().collect(), caret);
        assert_eq!(
            said,
            [
                shown("nì", 2),
                shown("nìh", 3),
                shown("ìh", 2),
                shown("ìh!", 0),
                shown("", 0)
            ]
        );
    }
}
