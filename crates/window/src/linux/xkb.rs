//! What a key writes, in the language the keyboard is set to (`libxkbcommon`, opened at run time).

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::ptr::NonNull;
use std::sync::OnceLock;

use egui::Modifiers;
use veylo_base::library::Library;

type Handle = *mut c_void;
type Made = Option<NonNull<c_void>>;
/// The functions of `<xkbcommon/xkbcommon.h>` and `<xkbcommon/xkbcommon-compose.h>` that are used here.
struct Api {
    context: unsafe extern "C" fn(c_int) -> Made,
    context_end: unsafe extern "C" fn(Handle),
    keymap: unsafe extern "C" fn(Handle, *const c_char, usize, c_int, c_int) -> Made,
    keymap_end: unsafe extern "C" fn(Handle),
    repeats: unsafe extern "C" fn(Handle, u32) -> c_int,
    state: unsafe extern "C" fn(Handle) -> Made,
    state_end: unsafe extern "C" fn(Handle),
    hold: unsafe extern "C" fn(Handle, u32, u32, u32, u32, u32, u32) -> u32,
    is_held: unsafe extern "C" fn(Handle, *const c_char, c_int) -> c_int,
    symbol: unsafe extern "C" fn(Handle, u32) -> u32,
    text: unsafe extern "C" fn(Handle, u32, *mut c_char, usize) -> c_int,
    accents: unsafe extern "C" fn(Handle, *const c_char, c_int) -> Made,
    accents_end: unsafe extern "C" fn(Handle),
    accent: unsafe extern "C" fn(Handle, c_int) -> Made,
    accent_end: unsafe extern "C" fn(Handle),
    accent_feed: unsafe extern "C" fn(Handle, u32) -> c_int,
    accent_status: unsafe extern "C" fn(Handle) -> c_int,
    accent_text: unsafe extern "C" fn(Handle, *mut c_char, usize) -> c_int,
    accent_symbol: unsafe extern "C" fn(Handle) -> u32,
    accent_reset: unsafe extern "C" fn(Handle),
}
/// `XKB_KEYMAP_FORMAT_TEXT_V1`.
const TEXT: c_int = 1;
/// `XKB_STATE_MODS_EFFECTIVE`.
const EFFECTIVE: c_int = 1 << 3;
/// `XKB_COMPOSE_*`: where one stands after a key.
const COMPOSING: c_int = 1;
const COMPOSED: c_int = 2;
const CANCELLED: c_int = 3;

impl Api {
    fn get() -> Result<&'static Self, String> {
        static API: OnceLock<Result<Api, String>> = OnceLock::new();
        API.get_or_init(Self::load).as_ref().map_err(String::clone)
    }
    fn load() -> Result<Self, String> {
        // SAFETY: a library of the system; each function is taken for what its headers say it is.
        unsafe {
            let library = Library::open("libxkbcommon.so.0")?;
            Ok(Self {
                context: library.get("xkb_context_new")?,
                context_end: library.get("xkb_context_unref")?,
                keymap: library.get("xkb_keymap_new_from_buffer")?,
                keymap_end: library.get("xkb_keymap_unref")?,
                repeats: library.get("xkb_keymap_key_repeats")?,
                state: library.get("xkb_state_new")?,
                state_end: library.get("xkb_state_unref")?,
                hold: library.get("xkb_state_update_mask")?,
                is_held: library.get("xkb_state_mod_name_is_active")?,
                symbol: library.get("xkb_state_key_get_one_sym")?,
                text: library.get("xkb_state_key_get_utf8")?,
                accents: library.get("xkb_compose_table_new_from_locale")?,
                accents_end: library.get("xkb_compose_table_unref")?,
                accent: library.get("xkb_compose_state_new")?,
                accent_end: library.get("xkb_compose_state_unref")?,
                accent_feed: library.get("xkb_compose_state_feed")?,
                accent_status: library.get("xkb_compose_state_get_status")?,
                accent_text: library.get("xkb_compose_state_get_utf8")?,
                accent_symbol: library.get("xkb_compose_state_get_one_sym")?,
                accent_reset: library.get("xkb_compose_state_reset")?,
            })
        }
    }
}
/// Something the library made, which is given back when it is dropped.
struct Held(NonNull<c_void>, unsafe extern "C" fn(Handle));
impl Held {
    fn new(made: Made, end: unsafe extern "C" fn(Handle)) -> Option<Self> {
        Some(Self(made?, end))
    }
    fn get(&self) -> Handle {
        self.0.as_ptr()
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: it was made by the library that takes it back, and once.
        unsafe { (self.1)(self.get()) };
    }
}

/// What happened to a key, or what stands for it once an accent is on its letter.
pub struct Said {
    pub symbol: u32,
    pub text: Option<String>,
}
/// A keyboard: what its keys write, and what is held down on it.
pub struct Keyboard {
    api: &'static Api,
    state: Held,
    keymap: Held,
    /// Accents that wait for their letter.
    accent: Option<Held>,
    _accents: Option<Held>,
    _context: Held,
}
impl Keyboard {
    /// As the compositor describes it.
    pub fn new(description: &[u8]) -> Result<Self, String> {
        let api = Api::get()?;
        // (It says how long it is with the zero that ends it.)
        let long = description.iter().position(|byte| *byte == 0);
        let description = &description[..long.unwrap_or(description.len())];
        // SAFETY: what is handed over was made by the library, and the text is as long as it says.
        unsafe {
            let context = Held::new((api.context)(0), api.context_end);
            let context = context.ok_or("no keyboards here")?;
            let keymap = (api.keymap)(
                context.get(),
                description.as_ptr().cast(),
                description.len(),
                TEXT,
                0,
            );
            let keymap = Held::new(keymap, api.keymap_end).ok_or("an unknown keyboard")?;
            let state = Held::new((api.state)(keymap.get()), api.state_end);
            let state = state.ok_or("no room for a keyboard")?;
            let locale = locale();
            let accents = (api.accents)(context.get(), locale.as_ptr(), 0);
            let accents = Held::new(accents, api.accents_end);
            let accent = accents
                .as_ref()
                .and_then(|accents| Held::new((api.accent)(accents.get(), 0), api.accent_end));
            Ok(Self {
                api,
                state,
                keymap,
                accent,
                _accents: accents,
                _context: context,
            })
        }
    }
    /// What is held down now, or locked, and which of several languages is on.
    pub fn hold(&mut self, [down, latched, locked, group]: [u32; 4]) -> Modifiers {
        // SAFETY: its own state.
        unsafe { (self.api.hold)(self.state.get(), down, latched, locked, 0, 0, group) };
        let is_held = |name: &CStr| {
            // SAFETY: as above, and a name that ends as it should.
            unsafe { (self.api.is_held)(self.state.get(), name.as_ptr(), EFFECTIVE) > 0 }
        };
        let ctrl = is_held(c"Control");
        Modifiers {
            alt: is_held(c"Mod1"),
            ctrl,
            shift: is_held(c"Shift"),
            mac_cmd: false,
            command: ctrl,
        }
    }
    /// Whether it says the same again and again for as long as it is held.
    pub fn repeats(&self, code: u32) -> bool {
        // SAFETY: its own keymap.
        unsafe { (self.api.repeats)(self.keymap.get(), code + 8) == 1 }
    }
    /// What a key says and writes. `is_down`: only then an accent is put on a letter, or waits for it.
    pub fn say(&mut self, code: u32, is_down: bool) -> Said {
        // (X counts keys from eight.)
        let code = code + 8;
        let (api, state) = (self.api, self.state.get());
        // SAFETY: what the library made, and a buffer as long as it says.
        unsafe {
            let symbol = (api.symbol)(state, code);
            if let (true, Some(accent)) = (is_down, &self.accent) {
                let accent = accent.get();
                (api.accent_feed)(accent, symbol);
                let read = |buffer, long| (api.accent_text)(accent, buffer, long);
                match (api.accent_status)(accent) {
                    COMPOSING => return Said { symbol, text: None },
                    COMPOSED => {
                        let text = text(read);
                        let symbol = (api.accent_symbol)(accent);
                        (api.accent_reset)(accent);
                        return Said { symbol, text };
                    }
                    CANCELLED => {
                        (api.accent_reset)(accent);
                        return Said { symbol, text: None };
                    }
                    _ => {}
                }
            }
            let text = text(|buffer, long| (api.text)(state, code, buffer, long));
            Said { symbol, text }
        }
    }
    /// Somebody else has the keyboard now: an accent does not wait any longer.
    pub fn forget(&mut self) {
        if let Some(accent) = &self.accent {
            // SAFETY: as above.
            unsafe { (self.api.accent_reset)(accent.get()) };
        }
    }
}
/// A text of the library's: it says how long it is when there is not enough room.
fn text(read: impl Fn(*mut c_char, usize) -> c_int) -> Option<String> {
    let mut buffer = [0_u8; 64];
    let long = read(buffer.as_mut_ptr().cast(), buffer.len());
    let long = usize::try_from(long).ok().filter(|long| *long > 0)?;
    if let Some(text) = buffer.get(..long) {
        return Some(String::from_utf8_lossy(text).into_owned());
    }
    let mut buffer = vec![0_u8; long + 1];
    read(buffer.as_mut_ptr().cast(), buffer.len());
    buffer.truncate(long);
    Some(String::from_utf8_lossy(&buffer).into_owned())
}
/// The language whose accents are put on letters.
fn locale() -> CString {
    let names = ["LC_ALL", "LC_CTYPE", "LANG"];
    let mut set = names.iter().filter_map(|name| std::env::var(name).ok());
    let set = set.find(|value| !value.is_empty());
    CString::new(set.unwrap_or_else(|| "C".into())).unwrap_or_else(|_| c"C".to_owned())
}
