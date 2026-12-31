//! What a window tells: keys, pointers, fingers, text, and what it looks like itself.

use std::path::PathBuf;
use std::sync::Arc;

use crate::math::{Pos2, Rect, Vec2};
use crate::shape::Margin;

macro_rules! keys {
    ($($name:ident)*) => {
        /// A key, by what it writes or does.
        #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
        pub enum Key { $($name),* }
        impl Key {
            const ALL: &[(&str, Self)] = &[$((stringify!($name), Self::$name)),*];
        }
    };
}
keys! {
    ArrowDown ArrowLeft ArrowRight ArrowUp Escape Tab Backspace Enter Space Insert Delete Home End PageUp PageDown Copy Cut Paste
    Colon Comma Backslash Slash Pipe Questionmark Exclamationmark OpenBracket CloseBracket OpenCurlyBracket CloseCurlyBracket Backtick Minus Period Plus Equals Semicolon Quote
    Num0 Num1 Num2 Num3 Num4 Num5 Num6 Num7 Num8 Num9
    A B C D E F G H I J K L M N O P Q R S T U V W X Y Z
    F1 F2 F3 F4 F5 F6 F7 F8 F9 F10 F11 F12 F13 F14 F15 F16 F17 F18 F19 F20 F21 F22 F23 F24 F25 F26 F27 F28 F29 F30 F31 F32 F33 F34 F35
    BrowserBack BrowserForward BrowserRefresh BrowserSearch BrowserHome BrowserFavorites BrowserStop
    MediaPlayPause MediaTrackNext MediaTrackPrevious MediaStop AudioVolumeMute AudioVolumeDown AudioVolumeUp LaunchMail LaunchApp1 LaunchApp2
    ShiftLeft ShiftRight ControlLeft ControlRight AltLeft AltRight SuperLeft SuperRight IntlBackslash CapsLock NumLock ScrollLock PrintScreen Pause Menu Fn Eject Help Power Sleep Clear
}
impl Key {
    /// By its name here, or by the sign it writes.
    pub fn from_name(name: &str) -> Option<Self> {
        let signs = [
            (":", Self::Colon),
            (",", Self::Comma),
            ("\\", Self::Backslash),
            ("/", Self::Slash),
            ("|", Self::Pipe),
            ("?", Self::Questionmark),
            ("!", Self::Exclamationmark),
            ("[", Self::OpenBracket),
            ("]", Self::CloseBracket),
            ("{", Self::OpenCurlyBracket),
            ("}", Self::CloseCurlyBracket),
            ("`", Self::Backtick),
            ("-", Self::Minus),
            (".", Self::Period),
            ("+", Self::Plus),
            ("=", Self::Equals),
            (";", Self::Semicolon),
            ("'", Self::Quote),
            (" ", Self::Space),
        ];
        if let &[digit @ b'0'..=b'9'] = name.as_bytes() {
            return Self::from_name(&format!("Num{}", digit - b'0'));
        }
        if let &[letter @ b'a'..=b'z'] = name.as_bytes() {
            return Self::from_name(&char::from(letter.to_ascii_uppercase()).to_string());
        }
        let mut all = signs.iter().chain(Self::ALL);
        all.find(|(its, _)| *its == name).map(|(_, key)| *key)
    }
    pub fn name(self) -> &'static str {
        Self::ALL[self as usize].0
    }
}

/// Which keys that do nothing alone are held.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash, Debug)]
pub struct Modifiers {
    pub alt: bool,
    pub ctrl: bool,
    pub shift: bool,
    pub mac_cmd: bool,
    /// What shortcuts are held with: `mac_cmd` on the Mac, `ctrl` elsewhere.
    pub command: bool,
}
impl Modifiers {
    pub const NONE: Self = Self {
        alt: false,
        ctrl: false,
        shift: false,
        mac_cmd: false,
        command: false,
    };
    pub const ALT: Self = Self {
        alt: true,
        ..Self::NONE
    };
    pub const CTRL: Self = Self {
        ctrl: true,
        ..Self::NONE
    };
    pub const SHIFT: Self = Self {
        shift: true,
        ..Self::NONE
    };
    pub const COMMAND: Self = Self {
        command: true,
        ..Self::NONE
    };
    pub fn is_none(&self) -> bool {
        *self == Self::NONE
    }
    pub fn any(&self) -> bool {
        !self.is_none()
    }
    /// Nothing but what shortcuts are held with.
    pub fn command_only(&self) -> bool {
        self.command && !self.alt && !self.shift
    }
    /// Whether a shortcut with `asked` is meant. (Shift and Alt may be held besides: some keyboards need them to
    /// write a sign at all.)
    pub fn matches_logically(&self, asked: Self) -> bool {
        let has_shift_and_alt = self.shift >= asked.shift && self.alt >= asked.alt;
        has_shift_and_alt && self.has_control_as(asked)
    }
    /// The same, and nothing may be held besides.
    pub fn matches_exact(&self, asked: Self) -> bool {
        self.shift == asked.shift && self.alt == asked.alt && self.has_control_as(asked)
    }
    fn has_control_as(&self, asked: Self) -> bool {
        if asked.mac_cmd {
            return self.mac_cmd && self.ctrl == asked.ctrl;
        }
        if !asked.ctrl && !asked.command {
            return !self.ctrl && !self.command;
        }
        self.ctrl >= asked.ctrl && self.command >= asked.command
    }
}
impl std::ops::BitOr for Modifiers {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self {
            alt: self.alt | other.alt,
            ctrl: self.ctrl | other.ctrl,
            shift: self.shift | other.shift,
            mac_cmd: self.mac_cmd | other.mac_cmd,
            command: self.command | other.command,
        }
    }
}
impl std::ops::BitOrAssign for Modifiers {
    fn bitor_assign(&mut self, other: Self) {
        *self = *self | other;
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum PointerButton {
    Primary,
    Secondary,
    Middle,
    Extra1,
    Extra2,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TouchDeviceId(pub u64);
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct TouchId(pub u64);
impl From<u64> for TouchId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TouchPhase {
    Start,
    Move,
    End,
    Cancel,
}
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MouseWheelUnit {
    Point,
    /// As many as the wheel's notches.
    Line,
    /// As high as the window.
    Page,
}
/// What turned the wheel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MouseWheelSource {
    Unknown,
    Wheel,
    Trackpad,
    /// Nobody any more: it goes on by itself.
    Momentum,
}
/// Text that is not written by single keys, as Chinese is.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ImeEvent {
    /// What it is so far, and which letters of it are being worked on.
    Preedit {
        text: String,
        active_range_chars: Option<std::ops::Range<usize>>,
    },
    Commit(String),
    DeleteSurrounding {
        before_chars: usize,
        after_chars: usize,
    },
}
#[derive(Clone, PartialEq, Debug)]
pub enum Event {
    Copy,
    Cut,
    Paste(String),
    MiddleClickPaste {
        pos: Pos2,
        text: String,
    },
    Text(String),
    Key {
        key: Key,
        /// By its place on the keyboard.
        physical_key: Option<Key>,
        pressed: bool,
        /// It is held, and tells so again. (Found out here.)
        repeat: bool,
        modifiers: Modifiers,
    },
    ModifiersChanged(Modifiers),
    PointerMoved(Pos2),
    PointerButton {
        pos: Pos2,
        button: PointerButton,
        pressed: bool,
        modifiers: Modifiers,
    },
    PointerGone,
    /// Two fingers on a trackpad: so many times as large.
    Zoom(f32),
    Ime(ImeEvent),
    Touch {
        device_id: TouchDeviceId,
        id: TouchId,
        phase: TouchPhase,
        pos: Pos2,
        force: Option<f32>,
    },
    MouseWheel {
        unit: MouseWheelUnit,
        delta: Vec2,
        phase: TouchPhase,
        source: MouseWheelSource,
        modifiers: Modifiers,
    },
    WindowFocused(bool),
}
/// Which keys somebody who has the focus keeps for themselves, instead of the focus going elsewhere by them.
#[derive(Clone, Copy, Default, Debug)]
pub struct EventFilter {
    pub tab: bool,
    pub horizontal_arrows: bool,
    pub vertical_arrows: bool,
    pub escape: bool,
}
impl EventFilter {
    pub(crate) fn keeps(&self, key: Key) -> bool {
        match key {
            Key::Tab => self.tab,
            Key::ArrowUp | Key::ArrowDown => self.vertical_arrows,
            Key::ArrowLeft | Key::ArrowRight => self.horizontal_arrows,
            Key::Escape => self.escape,
            _ => true,
        }
    }
}

/// A file that is held over the window.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
pub struct HoveredFile {
    pub path: Option<PathBuf>,
    pub mime: String,
}
/// One that was let go there.
pub trait DroppedFile: std::fmt::Debug {
    fn path(&self) -> &std::path::Path;
    fn bytes(&self) -> Result<Vec<u8>, String>;
}
pub type DroppedFileHandle = Arc<dyn DroppedFile + Send + Sync>;

/// How the window is.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct ViewportInfo {
    /// Somebody wants it closed.
    pub wants_to_close: bool,
    /// Pixels to a point as the system has it.
    pub native_pixels_per_point: Option<f32>,
    pub monitor_size: Option<Vec2>,
    pub monitor_refresh_rate: Option<f32>,
    pub minimized: Option<bool>,
    pub maximized: Option<bool>,
    pub fullscreen: Option<bool>,
    pub focused: Option<bool>,
    /// Nothing of it is seen.
    pub occluded: Option<bool>,
}
/// All that a frame is told.
#[derive(Clone, Debug)]
pub struct RawInput {
    pub viewport: ViewportInfo,
    /// None: as before.
    pub screen_rect: Option<Rect>,
    /// What the system covers at each side.
    pub safe_area_insets: Option<SafeAreaInsets>,
    /// The largest picture that the graphics take.
    pub max_texture_side: Option<usize>,
    /// In seconds, from whenever.
    pub time: Option<f64>,
    /// How long a frame should last.
    pub predicted_dt: f32,
    pub events: Vec<Event>,
    pub hovered_files: Vec<HoveredFile>,
    pub dropped_files: Vec<DroppedFileHandle>,
    pub focused: bool,
}
impl Default for RawInput {
    fn default() -> Self {
        Self {
            viewport: ViewportInfo::default(),
            screen_rect: None,
            safe_area_insets: None,
            max_texture_side: None,
            time: None,
            predicted_dt: 1. / 60.,
            events: Vec::new(),
            hovered_files: Vec::new(),
            dropped_files: Vec::new(),
            focused: true,
        }
    }
}
impl RawInput {
    /// What came after it.
    pub fn append(&mut self, newer: Self) {
        let before = std::mem::replace(self, newer);
        self.viewport.wants_to_close |= before.viewport.wants_to_close;
        self.screen_rect = self.screen_rect.or(before.screen_rect);
        self.safe_area_insets = self.safe_area_insets.or(before.safe_area_insets);
        self.max_texture_side = self.max_texture_side.or(before.max_texture_side);
        self.events.splice(0..0, before.events);
        self.dropped_files.splice(0..0, before.dropped_files);
    }
}
/// See [`RawInput::safe_area_insets`]; in points.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct SafeAreaInsets {
    pub left: f32,
    pub right: f32,
    pub top: f32,
    pub bottom: f32,
}
impl From<Margin> for SafeAreaInsets {
    fn from(its: Margin) -> Self {
        Self {
            left: its.left.into(),
            right: its.right.into(),
            top: its.top.into(),
            bottom: its.bottom.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_has_a_name() {
        for (name, key) in Key::ALL {
            assert_eq!((Key::from_name(name), key.name()), (Some(*key), *name));
        }
        assert_eq!(Key::from_name("7"), Some(Key::Num7));
        assert_eq!(Key::from_name("q"), Some(Key::Q));
        assert_eq!(Key::from_name("/"), Some(Key::Slash));
        assert_eq!(Key::from_name("F36"), None);
    }
    #[test]
    fn a_shortcut_is_meant_or_not() {
        let held = Modifiers::CTRL | Modifiers::COMMAND;
        assert!(
            held.matches_logically(Modifiers::COMMAND) && !held.matches_logically(Modifiers::NONE)
        );
        assert!((held | Modifiers::SHIFT).matches_logically(Modifiers::COMMAND));
        assert!(!(held | Modifiers::SHIFT).matches_exact(Modifiers::COMMAND));
        assert!(Modifiers::SHIFT.matches_logically(Modifiers::NONE));
        assert!(!held.matches_logically(Modifiers::SHIFT));
    }
}
