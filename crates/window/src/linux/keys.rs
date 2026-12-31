//! What the keys of a keyboard are called.

use egui::Key;

/// The key at this place of a keyboard (`linux/input-event-codes.h`), as an American one has it.
pub fn by_place(code: u32) -> Option<Key> {
    use Key::*;
    /// From 1 on.
    const FIRST: [Key; 53] = [
        Escape,
        Num1,
        Num2,
        Num3,
        Num4,
        Num5,
        Num6,
        Num7,
        Num8,
        Num9,
        Num0,
        Minus,
        Equals,
        Backspace,
        Tab,
        Q,
        W,
        E,
        R,
        T,
        Y,
        U,
        I,
        O,
        P,
        OpenBracket,
        CloseBracket,
        Enter,
        ControlLeft,
        A,
        S,
        D,
        F,
        G,
        H,
        J,
        K,
        L,
        Semicolon,
        Quote,
        Backtick,
        ShiftLeft,
        Backslash,
        Z,
        X,
        C,
        V,
        B,
        N,
        M,
        Comma,
        Period,
        Slash,
    ];
    /// From 71 on: the block of numbers.
    const NUMBERS: [Key; 12] = [
        Num7, Num8, Num9, Minus, Num4, Num5, Num6, Plus, Num1, Num2, Num3, Num0,
    ];
    /// From 96 on.
    const SECOND: [Key; 16] = [
        Enter,
        ControlRight,
        Slash,
        PrintScreen,
        AltRight,
        Enter,
        Home,
        ArrowUp,
        PageUp,
        ArrowLeft,
        ArrowRight,
        End,
        ArrowDown,
        PageDown,
        Insert,
        Delete,
    ];
    let of = |list: &[Key], from: u32| list.get((code - from) as usize).copied();
    Some(match code {
        1..=53 => return of(&FIRST, 1),
        54 => ShiftRight,
        56 => AltLeft,
        57 => Space,
        58 => CapsLock,
        59..=68 => return function(code - 58),
        69 => NumLock,
        70 => ScrollLock,
        71..=82 => return of(&NUMBERS, 71),
        86 => IntlBackslash,
        87 | 88 => return function(code - 76),
        // (There is something else between Alt and Home that no keyboard has.)
        101 => return None,
        96..=111 => return of(&SECOND, 96),
        113 => AudioVolumeMute,
        114 => AudioVolumeDown,
        115 => AudioVolumeUp,
        116 => Power,
        119 => Pause,
        125 => SuperLeft,
        126 => SuperRight,
        127 => Menu,
        128 => BrowserStop,
        133 => Copy,
        135 => Paste,
        137 => Cut,
        138 => Help,
        140 => LaunchApp2,
        142 => Sleep,
        144 | 157 => LaunchApp1,
        155 => LaunchMail,
        156 => BrowserFavorites,
        158 => BrowserBack,
        159 => BrowserForward,
        161 => Eject,
        163 => MediaTrackNext,
        164 => MediaPlayPause,
        165 => MediaTrackPrevious,
        166 => MediaStop,
        172 => BrowserHome,
        173 => BrowserRefresh,
        183..=194 => return function(code - 170),
        217 => BrowserSearch,
        _ => return None,
    })
}
/// F1 and the ones after it.
fn function(number: u32) -> Option<Key> {
    Key::from_name(&format!("F{number}"))
}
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
        for (code, key) in [
            (1, Key::Escape),
            (11, Key::Num0),
            (16, Key::Q),
            (28, Key::Enter),
            (30, Key::A),
            (41, Key::Backtick),
            (44, Key::Z),
            (53, Key::Slash),
            (59, Key::F1),
            (68, Key::F10),
            (74, Key::Minus),
            (82, Key::Num0),
            (88, Key::F12),
            (96, Key::Enter),
            (100, Key::AltRight),
            (102, Key::Home),
            (105, Key::ArrowLeft),
            (111, Key::Delete),
            (183, Key::F13),
            (194, Key::F24),
        ] {
            assert_eq!(by_place(code), Some(key), "{code}");
        }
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
        assert_eq!(
            (by_place(0), by_place(101), by_place(u32::MAX)),
            (None, None, None)
        );
    }
}
