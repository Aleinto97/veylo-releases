//! What the keys of a Mac's keyboard are called.

use egui::{Key, Modifiers};

/// The key at this place (`kVK_...` of `<Carbon/HIToolbox/Events.h>`), as an American one has it.
pub fn by_place(code: u16) -> Option<Key> {
    use Key::*;
    /// From 0 to 50; the places of an old keyboard's wires.
    const FIRST: [Option<Key>; 51] = [
        Some(A),
        Some(S),
        Some(D),
        Some(F),
        Some(H),
        Some(G),
        Some(Z),
        Some(X),
        Some(C),
        Some(V),
        Some(IntlBackslash),
        Some(B),
        Some(Q),
        Some(W),
        Some(E),
        Some(R),
        Some(Y),
        Some(T),
        Some(Num1),
        Some(Num2),
        Some(Num3),
        Some(Num4),
        Some(Num6),
        Some(Num5),
        Some(Equals),
        Some(Num9),
        Some(Num7),
        Some(Minus),
        Some(Num8),
        Some(Num0),
        Some(CloseBracket),
        Some(O),
        Some(U),
        Some(OpenBracket),
        Some(I),
        Some(P),
        Some(Enter),
        Some(L),
        Some(J),
        Some(Quote),
        Some(K),
        Some(Semicolon),
        Some(Backslash),
        Some(Comma),
        Some(Slash),
        Some(N),
        Some(M),
        Some(Period),
        Some(Tab),
        Some(Space),
        Some(Backtick),
    ];
    if let Some(key) = FIRST.get(usize::from(code)) {
        return *key;
    }
    Some(match code {
        0x33 => Backspace,
        0x35 => Escape,
        0x36 => SuperRight,
        0x37 => SuperLeft,
        0x38 => ShiftLeft,
        0x39 => CapsLock,
        0x3a => AltLeft,
        0x3b => ControlLeft,
        0x3c => ShiftRight,
        0x3d => AltRight,
        0x3e => ControlRight,
        0x40 => F17,
        0x41 => Period,
        0x45 => Plus,
        0x47 => NumLock,
        0x48 => AudioVolumeUp,
        0x49 => AudioVolumeDown,
        0x4a => AudioVolumeMute,
        0x4b => Slash,
        0x4c => Enter,
        0x4e => Minus,
        0x4f => F18,
        0x50 => F19,
        0x51 => Equals,
        0x52 => Num0,
        0x53 => Num1,
        0x54 => Num2,
        0x55 => Num3,
        0x56 => Num4,
        0x57 => Num5,
        0x58 => Num6,
        0x59 => Num7,
        0x5a => F20,
        0x5b => Num8,
        0x5c => Num9,
        0x60 => F5,
        0x61 => F6,
        0x62 => F7,
        0x63 => F3,
        0x64 => F8,
        0x65 => F9,
        0x67 => F11,
        0x69 => F13,
        0x6a => F16,
        0x6b => F14,
        0x6d => F10,
        0x6e => Menu,
        0x6f => F12,
        0x71 => F15,
        0x72 => Insert,
        0x73 => Home,
        0x74 => PageUp,
        0x75 => Delete,
        0x76 => F4,
        0x77 => End,
        0x78 => F2,
        0x79 => PageDown,
        0x7a => F1,
        0x7b => ArrowLeft,
        0x7c => ArrowRight,
        0x7d => ArrowDown,
        0x7e => ArrowUp,
        _ => return None,
    })
}
/// `NSEventModifierFlag...`
const SHIFT: usize = 1 << 17;
const CTRL: usize = 1 << 18;
const OPTION: usize = 1 << 19;
pub const COMMAND: usize = 1 << 20;

pub fn modifiers(held: usize) -> Modifiers {
    let is_held = |flag| held & flag != 0;
    Modifiers {
        alt: is_held(OPTION),
        ctrl: is_held(CTRL),
        shift: is_held(SHIFT),
        mac_cmd: is_held(COMMAND),
        command: is_held(COMMAND),
    }
}
/// For a key that is only held (Shift and the like): whether it is, by what the system says of its own bits.
pub fn is_held(code: u16, held: usize) -> Option<bool> {
    // (`NX_DEVICELCTLKEYMASK` and the ones after it: which of the two it was.)
    let bit = match code {
        0x3b => 1,
        0x38 => 2,
        0x3c => 4,
        0x37 => 8,
        0x36 => 0x10,
        0x3a => 0x20,
        0x3d => 0x40,
        0x3e => 0x2000,
        _ => return None,
    };
    Some(held & bit != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_where_they_are() {
        for (code, key) in [
            (0, Key::A),
            (12, Key::Q),
            (18, Key::Num1),
            (29, Key::Num0),
            (36, Key::Enter),
            (49, Key::Space),
            (50, Key::Backtick),
            (0x35, Key::Escape),
            (0x7a, Key::F1),
            (0x6f, Key::F12),
            (0x7b, Key::ArrowLeft),
            (0x7e, Key::ArrowUp),
        ] {
            assert_eq!(by_place(code), Some(key), "{code:#x}");
        }
        assert_eq!(
            (by_place(0x34), by_place(0x3f), by_place(u16::MAX)),
            (None, None, None)
        );
        assert_eq!(is_held(0x38, 1 << 17 | 2), Some(true));
        assert_eq!(
            (is_held(0x3c, 1 << 17 | 2), is_held(0, 1)),
            (Some(false), None)
        );
        assert!(modifiers(COMMAND).command && modifiers(COMMAND).mac_cmd);
    }
}
