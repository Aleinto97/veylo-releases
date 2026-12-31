//! Where the keys of a keyboard are.

use egui::Key;

/// The key at this place of a keyboard, as an American one has it (`linux/input-event-codes.h`: up to 88 what a
/// keyboard sends itself).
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
pub fn function(number: u32) -> Option<Key> {
    Key::from_name(&format!("F{number}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_is_known_by_its_place() {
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
        assert_eq!(
            (by_place(0), by_place(101), by_place(u32::MAX)),
            (None, None, None)
        );
    }
}
