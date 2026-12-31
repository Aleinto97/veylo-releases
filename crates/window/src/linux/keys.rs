//! What the keys of a keyboard are called on Linux.

use egui::Key;

use crate::places::function;

/// The key that says this in the language of the keyboard (`X11/keysymdef.h` and `X11/XF86keysym.h`).
pub fn by_name(symbol: u32) -> Option<Key> {
    use Key::*;
    // What it writes.
    if let Some(character) = latin(symbol) {
        return Key::from_name(character.encode_utf8(&mut [0; 4]));
    }
    Some(match symbol {
        0xff08 => Backspace,
        // With Shift, and in the block of numbers.
        0xff09 | 0xfe20 | 0xff89 => Tab,
        0xff0b => Clear,
        0xff0d | 0xff8d | 0xfe34 => Enter,
        0xff13 | 0xff6b => Pause,
        0xff14 => ScrollLock,
        0xff15 | 0xff61 => PrintScreen,
        0xff1b => Escape,
        0xffff | 0xff9f => Delete,
        0xff50 | 0xff95 => Home,
        0xff51 | 0xff96 => ArrowLeft,
        0xff52 | 0xff97 => ArrowUp,
        0xff53 | 0xff98 => ArrowRight,
        0xff54 | 0xff99 => ArrowDown,
        0xff55 | 0xff9a => PageUp,
        0xff56 | 0xff9b => PageDown,
        0xff57 | 0xff9c => End,
        0xff63 | 0xff9e => Insert,
        0xff67 => Menu,
        0xff6a => Help,
        0xff7f => NumLock,
        0xffe5 => CapsLock,
        0xff91..=0xff94 => return function(symbol - 0xff90),
        0xffbe..=0xffe0 => return function(symbol - 0xffbd),
        0x1008_ff11 => AudioVolumeDown,
        0x1008_ff12 => AudioVolumeMute,
        0x1008_ff13 => AudioVolumeUp,
        // Play, which plays and pauses.
        0x1008_ff14 => MediaPlayPause,
        0x1008_ff15 => MediaStop,
        0x1008_ff16 => MediaTrackPrevious,
        0x1008_ff17 => MediaTrackNext,
        // One that only pauses is a keyboard's Pause; rewind and fast forward move as the arrows do.
        0x1008_ff31 => Pause,
        0x1008_ff3e => ArrowLeft,
        0x1008_ff97 => ArrowRight,
        // The channels, up and down.
        0x1008_1192 => PageUp,
        0x1008_1193 => PageDown,
        0x1008_ff18 => BrowserHome,
        0x1008_ff19 => LaunchMail,
        0x1008_ff1b => BrowserSearch,
        0x1008_ff1d => LaunchApp2,
        0x1008_ff10 | 0x1008_ff2f => Sleep,
        0x1008_ff21 | 0x1008_ff2a => Power,
        0x1008_ff26 => BrowserBack,
        0x1008_ff27 => BrowserForward,
        0x1008_ff28 => BrowserStop,
        0x1008_ff29 | 0x1008_ff73 => BrowserRefresh,
        0x1008_ff2c => Eject,
        0x1008_ff30 => BrowserFavorites,
        0x1008_ff33 => LaunchApp1,
        0x1008_ff57 => Copy,
        0x1008_ff58 => Cut,
        0x1008_ff6d => Paste,
        0x1008_ff65 => Menu,
        _ => return None,
    })
}
/// What a symbol of the Latin ones, or one of the block of numbers, writes.
fn latin(symbol: u32) -> Option<char> {
    let code = match symbol {
        0x20..=0x7e | 0xa0..=0xff => symbol,
        0xff80 => 0x20,
        // From the asterisk to the nine, as they stand in ASCII, and the equals sign.
        0xffaa..=0xffb9 | 0xffbd => symbol - 0xff80,
        _ => return None,
    };
    char::from_u32(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_called_what_stands_on_them() {
        for (symbol, key) in [
            (0x61, Key::A),
            (0x5a, Key::Z),
            (0x20, Key::Space),
            (0x3f, Key::Questionmark),
            (0xffb7, Key::Num7),
            (0xffab, Key::Plus),
            (0xffaf, Key::Slash),
            (0xffbd, Key::Equals),
            (0xffbe, Key::F1),
            (0xffe0, Key::F35),
            (0xff92, Key::F2),
        ] {
            assert_eq!(by_name(symbol), Some(key), "{symbol:#x}");
        }
        // Shift, a dead accent, and what no keyboard has.
        for symbol in [0xffe1, 0xfe51, 0, 0x01000451, u32::MAX] {
            assert_eq!(by_name(symbol), None, "{symbol:#x}");
        }
    }
}
