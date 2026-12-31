//! What the keys of a keyboard are called on Windows.

use egui::{Key, Modifiers};

use super::system;
use crate::places::{by_place, function};

/// The key at this place, by what Windows says of it: what the keyboard sends, and whether that is one of the second
/// kind (which came later, and has the number of an older one).
pub fn place(code: u32, is_second: bool) -> Option<Key> {
    by_place(match (code, is_second) {
        // (These two have changed places.)
        (0x45, false) => 119,
        (0x45, true) => 69,
        (0x46, true) => 119,
        (0x54, false) => 99,
        // From F13 on.
        (0x64..=0x6e, false) => code - 0x64 + 183,
        (0x76, false) => 194,
        (1..=88, false) => code,
        (0x10, true) => 165,
        (0x19, true) => 163,
        (0x1c, true) => 96,
        (0x1d, true) => 97,
        (0x20, true) => 113,
        (0x21, true) => 140,
        (0x22, true) => 164,
        (0x24, true) => 166,
        (0x2e, true) => 114,
        (0x30, true) => 115,
        (0x32, true) => 172,
        (0x35, true) => 98,
        (0x37, true) => 99,
        (0x38, true) => 100,
        // Home, the arrows and what stands around them.
        (0x47..=0x49, true) => code - 0x47 + 102,
        (0x4b, true) => 105,
        (0x4d, true) => 106,
        (0x4f..=0x53, true) => code - 0x4f + 107,
        (0x5b..=0x5d, true) => code - 0x5b + 125,
        (0x5e, true) => 116,
        (0x5f, true) => 142,
        (0x65, true) => 217,
        (0x66, true) => 156,
        (0x67, true) => 173,
        (0x68, true) => 128,
        (0x69, true) => 159,
        (0x6a, true) => 158,
        (0x6b, true) => 157,
        (0x6c, true) => 155,
        _ => return None,
    })
}
/// By what Windows makes of it in the language of the keyboard (`VK_...`), for those that write nothing.
fn by_meaning(meaning: u32) -> Option<Key> {
    use Key::*;
    Some(match meaning {
        // Ctrl and Pause.
        0x03 | 0x13 => Pause,
        0x08 => Backspace,
        0x09 => Tab,
        0x0c => Clear,
        0x0d => Enter,
        0x14 => CapsLock,
        0x1b => Escape,
        0x20 => Space,
        0x21 => PageUp,
        0x22 => PageDown,
        0x23 => End,
        0x24 => Home,
        0x25 => ArrowLeft,
        0x26 => ArrowUp,
        0x27 => ArrowRight,
        0x28 => ArrowDown,
        0x2c => PrintScreen,
        0x2d => Insert,
        0x2e => Delete,
        0x2f => Help,
        0x5d => Menu,
        0x5f => Sleep,
        0x70..=0x87 => return function(meaning - 0x6f),
        0x90 => NumLock,
        0x91 => ScrollLock,
        0xa6 => BrowserBack,
        0xa7 => BrowserForward,
        0xa8 => BrowserRefresh,
        0xa9 => BrowserStop,
        0xaa => BrowserSearch,
        0xab => BrowserFavorites,
        0xac => BrowserHome,
        0xad => AudioVolumeMute,
        0xae => AudioVolumeDown,
        0xaf => AudioVolumeUp,
        0xb0 => MediaTrackNext,
        0xb1 => MediaTrackPrevious,
        0xb2 => MediaStop,
        // (And the key of its own that some have for it.)
        0xb3 | 0xfa => MediaPlayPause,
        0xb4 => LaunchMail,
        0xb6 => LaunchApp1,
        0xb7 => LaunchApp2,
        _ => return None,
    })
}
/// A letter or a digit, which is called the same in every language that has others.
fn by_letter(meaning: u32) -> Option<Key> {
    let letter = u8::try_from(meaning).ok()?;
    let is_one = letter.is_ascii_uppercase() || letter.is_ascii_digit();
    is_one
        .then(|| Key::from_name(char::from(letter).encode_utf8(&mut [0; 4])))
        .flatten()
}
/// `VK_SHIFT`, `VK_CONTROL`, `VK_MENU` (Alt) and the right one of that.
const SHIFT: usize = 0x10;
const CTRL: usize = 0x11;
const ALT: usize = 0x12;
const RIGHT_ALT: usize = 0xa5;

/// The key that says this in the language of the keyboard, with Shift or AltGr if they are held.
pub fn key(meaning: u32, code: u32, is_graph: bool) -> Option<Key> {
    if let Some(key) = by_meaning(meaning) {
        return Some(key);
    }
    let mut held = [0_u8; 256];
    let mut written = [0_u16; 8];
    // SAFETY: places as long as they are said to be. (4: a dead accent that waits for its letter goes on waiting.)
    let long = unsafe {
        system::keys(held.as_mut_ptr());
        if !is_graph {
            // (With Ctrl it would write something else.)
            for key in [CTRL, 0xa2, 0xa3, ALT, 0xa4, RIGHT_ALT] {
                held[key] = 0;
            }
        }
        let long = written.len() as i32;
        system::write_key(meaning, code, held.as_ptr(), written.as_mut_ptr(), long, 4)
    };
    let written = &written[..usize::try_from(long).unwrap_or(0).min(8)];
    let written = String::from_utf16_lossy(written);
    Key::from_name(&written).or(by_letter(meaning))
}
fn is_held(key: usize) -> bool {
    // SAFETY: a plain call.
    unsafe { system::key_state(key as i32) < 0 }
}
/// What is held down. `has_graph`: the right Alt writes the third sign on a key, and Windows says that Ctrl and Alt are
/// held then.
pub fn modifiers(has_graph: bool) -> Modifiers {
    let is_graph = has_graph && is_held(RIGHT_ALT);
    let ctrl = is_held(CTRL) && !is_graph;
    Modifiers {
        alt: is_held(ALT) && !is_graph,
        ctrl,
        shift: is_held(SHIFT),
        mac_cmd: false,
        command: ctrl,
    }
}
pub fn is_graph(has_graph: bool) -> bool {
    has_graph && is_held(RIGHT_ALT)
}
/// Whether there is an AltGr in the language that the keyboard has now.
pub fn has_graph() -> bool {
    // SAFETY: plain calls. (6: Ctrl and Alt; one that is not on the keyboard is -1.)
    unsafe {
        let layout = system::layout(0);
        (0x21_u16..0x2100).any(|character| {
            let key = system::key_of(character, layout);
            key != -1 && (key >> 8) & 7 >= 6
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_where_they_are_and_say_what_they_say() {
        for (code, is_second, key) in [
            (0x01, false, Key::Escape),
            (0x1e, false, Key::A),
            (0x39, false, Key::Space),
            (0x3b, false, Key::F1),
            (0x57, false, Key::F11),
            (0x64, false, Key::F13),
            (0x76, false, Key::F24),
            (0x45, false, Key::Pause),
            (0x45, true, Key::NumLock),
            (0x1c, true, Key::Enter),
            (0x38, false, Key::AltLeft),
            (0x38, true, Key::AltRight),
            (0x47, false, Key::Num7),
            (0x47, true, Key::Home),
            (0x48, true, Key::ArrowUp),
            (0x49, true, Key::PageUp),
            (0x4b, true, Key::ArrowLeft),
            (0x4d, true, Key::ArrowRight),
            (0x4f, true, Key::End),
            (0x50, true, Key::ArrowDown),
            (0x51, true, Key::PageDown),
            (0x53, true, Key::Delete),
            (0x5d, true, Key::Menu),
            (0x22, true, Key::MediaPlayPause),
            (0x6a, true, Key::BrowserBack),
        ] {
            assert_eq!(place(code, is_second), Some(key), "{code:#x} {is_second}");
        }
        assert_eq!(
            (place(0, false), place(0x7f, true), place(u32::MAX, true)),
            (None, None, None)
        );
        assert_eq!(by_meaning(0x0d), Some(Key::Enter));
        assert_eq!(by_meaning(0x87), Some(Key::F24));
        assert_eq!((by_meaning(0x41), by_letter(0x41)), (None, Some(Key::A)));
        assert_eq!((by_letter(0x35), by_letter(0xba)), (Some(Key::Num5), None));
    }
}
