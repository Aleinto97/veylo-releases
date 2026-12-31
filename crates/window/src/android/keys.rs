//! What the keys of Android's keyboards and remotes are called.

use egui::Key;

/// By its number in `<android/keycodes.h>`. (What it writes is told by the keyboard's own map.)
pub fn by_code(code: i32) -> Option<Key> {
    use Key::*;
    const LETTERS: [Key; 26] = [
        A, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    ];
    const NUMBERS: [Key; 10] = [Num0, Num1, Num2, Num3, Num4, Num5, Num6, Num7, Num8, Num9];
    let of = |list: &[Key], from: i32| list.get(usize::try_from(code - from).ok()?).copied();
    Some(match code {
        3 => BrowserHome,
        4 => BrowserBack,
        7..=16 => return of(&NUMBERS, 7),
        19 => ArrowUp,
        20 => ArrowDown,
        21 => ArrowLeft,
        22 => ArrowRight,
        // The middle of a remote's arrows is its OK.
        23 | 66 | 160 => Enter,
        24 => AudioVolumeUp,
        25 => AudioVolumeDown,
        164 => AudioVolumeMute,
        26 => Power,
        28 => Clear,
        29..=54 => return of(&LETTERS, 29),
        55 | 159 => Comma,
        56 | 158 => Period,
        57 => AltLeft,
        58 => AltRight,
        59 => ShiftLeft,
        60 => ShiftRight,
        61 => Tab,
        62 => Space,
        65 => LaunchMail,
        67 => Backspace,
        68 => Backtick,
        69 | 156 => Minus,
        70 | 161 => Equals,
        71 => OpenBracket,
        72 => CloseBracket,
        73 => Backslash,
        74 => Semicolon,
        75 => Quote,
        76 | 154 => Slash,
        81 | 157 => Plus,
        // A remote's Menu.
        82 => Menu,
        84 => BrowserSearch,
        // Play and pause: of a remote, of one that only plays, and the button of a headset with a wire.
        85 | 126 | 79 => MediaPlayPause,
        // One that only pauses is a keyboard's Pause.
        121 | 127 => Pause,
        86 => MediaStop,
        87 => MediaTrackNext,
        88 => MediaTrackPrevious,
        // Rewind and fast forward move as the arrows do.
        89 => ArrowLeft,
        90 => ArrowRight,
        // The channels, up and down.
        92 | 166 => PageUp,
        93 | 167 => PageDown,
        111 => Escape,
        112 => Delete,
        113 => ControlLeft,
        114 => ControlRight,
        115 => CapsLock,
        116 => ScrollLock,
        117 => SuperLeft,
        118 => SuperRight,
        119 => Fn,
        120 => PrintScreen,
        122 => Home,
        123 => End,
        124 => Insert,
        125 => BrowserForward,
        129 => Eject,
        131..=142 => return Key::from_name(&format!("F{}", code - 130)),
        143 => NumLock,
        144..=153 => return of(&NUMBERS, 144),
        174 => BrowserFavorites,
        210 => LaunchApp2,
        223 => Sleep,
        259 => Help,
        277 => Cut,
        278 => Copy,
        279 => Paste,
        285 => BrowserRefresh,
        _ => return None,
    })
}
/// The volume is the system's.
pub fn is_the_systems(code: i32) -> bool {
    matches!(code, 24 | 25 | 164)
}
