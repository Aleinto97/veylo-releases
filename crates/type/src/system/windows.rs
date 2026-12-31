//! Windows: DirectWrite says which typeface has a letter, and we read that one's file.

use std::ffi::c_void;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr::null_mut;

use veylo_base::com::{Guid, Object, UNKNOWN};
use veylo_base::objects;

use super::{Place, Wanted};
use crate::signs::sign;

objects! {
    Factory 0xb859ee5a_d838_4b5b_a2e8_1adc7d93db48 {
        collection = 3 (to: *mut *mut c_void, is_new: i32) -> i32;
    }
    Factory2 0x0439fc60_ca44_4994_8dee_3a9af7b732ec {
        fallback = 26 (to: *mut *mut c_void) -> i32;
    }
    Fallback 0xefa008f9_f7a1_48bf_b05c_f224713cc0ff {
        map = 3 (text: *mut c_void, from: u32, many: u32, collection: *mut c_void, family: *const u16, weight: i32,
            style: i32, width: i32, done: *mut u32, font: *mut *mut c_void, scale: *mut f32) -> i32;
    }
    Font 0xacd16696_8c14_4f5d_877e_fe3fc1d32737 {
        face = 13 (to: *mut *mut c_void) -> i32;
    }
    FontFace 0x5f49804d_7024_4d43_bfa9_d25984f53849 {
        files = 4 (many: *mut u32, to: *mut *mut c_void) -> i32;
        index = 5 () -> u32;
    }
    FontFile 0x739d886a_cef5_47dc_8769_1a8b41bebbb0 {
        key = 3 (to: *mut *const c_void, long: *mut u32) -> i32;
        loader = 4 (to: *mut *mut c_void) -> i32;
    }
    Loader 0xb2d9f3ec_c9fe_4a11_a2ec_d86208f7c0a2 {
        long = 4 (key: *const c_void, key_long: u32, to: *mut u32) -> i32;
        path = 5 (key: *const c_void, key_long: u32, to: *mut u16, room: u32) -> i32;
    }
}
#[link(name = "dwrite", kind = "raw-dylib")]
unsafe extern "system" {
    fn DWriteCreateFactory(how: i32, id: *const Guid, to: *mut *mut c_void) -> i32;
}

/// The text that a typeface is wanted for, as DirectWrite asks for it.
#[repr(C)]
struct Text {
    table: *const TextTable,
    text: Vec<u16>,
    /// Ends with a zero.
    language: Vec<u16>,
}
#[repr(C)]
struct TextTable {
    query: unsafe extern "system" fn(*mut Text, *const Guid, *mut *mut c_void) -> i32,
    add: unsafe extern "system" fn(*mut Text) -> u32,
    release: unsafe extern "system" fn(*mut Text) -> u32,
    text: unsafe extern "system" fn(*mut Text, u32, *mut *const u16, *mut u32) -> i32,
    before: unsafe extern "system" fn(*mut Text, u32, *mut *const u16, *mut u32) -> i32,
    way: unsafe extern "system" fn(*mut Text) -> i32,
    language: unsafe extern "system" fn(*mut Text, u32, *mut u32, *mut *const u16) -> i32,
    numbers: unsafe extern "system" fn(*mut Text, u32, *mut u32, *mut *mut c_void) -> i32,
}
const TEXT: Guid = Guid::new(0x688e1a58_5094_47c8_adc8_fbcea60ae92b);
const NO_SUCH: i32 = 0x8000_4002_u32 as i32;
static TABLE: TextTable = TextTable {
    query: text_query,
    add: text_count,
    release: text_count,
    text: text_at,
    before: text_before,
    way: text_way,
    language: text_language,
    numbers: text_numbers,
};
// (It stands on the stack while it is asked, so nobody can keep it, and nobody counts.)
unsafe extern "system" fn text_query(its: *mut Text, id: *const Guid, to: *mut *mut c_void) -> i32 {
    // SAFETY: DirectWrite asks with a name and a place for the answer.
    unsafe {
        let is_known = *id == TEXT || *id == UNKNOWN;
        *to = if is_known { its.cast() } else { null_mut() };
        if is_known {
            0
        } else {
            NO_SUCH
        }
    }
}
unsafe extern "system" fn text_count(_: *mut Text) -> u32 {
    1
}
unsafe extern "system" fn text_at(
    its: *mut Text,
    at: u32,
    to: *mut *const u16,
    long: *mut u32,
) -> i32 {
    // SAFETY: `its` is a `Text` that is there; both places are for the answer.
    unsafe {
        let its = &*its;
        let rest = its.text.get(at as usize..).filter(|rest| !rest.is_empty());
        *to = rest.map_or(std::ptr::null(), <[u16]>::as_ptr);
        *long = rest.map_or(0, |rest| rest.len() as u32);
    }
    0
}
unsafe extern "system" fn text_before(
    its: *mut Text,
    at: u32,
    to: *mut *const u16,
    long: *mut u32,
) -> i32 {
    // SAFETY: as above.
    unsafe {
        let its = &*its;
        let before = its
            .text
            .get(..at as usize)
            .filter(|before| !before.is_empty());
        *to = before.map_or(std::ptr::null(), <[u16]>::as_ptr);
        *long = before.map_or(0, |before| before.len() as u32);
    }
    0
}
unsafe extern "system" fn text_way(_: *mut Text) -> i32 {
    0
}
unsafe extern "system" fn text_language(
    its: *mut Text,
    at: u32,
    long: *mut u32,
    to: *mut *const u16,
) -> i32 {
    // SAFETY: as above.
    unsafe {
        *long = ((*its).text.len() as u32).saturating_sub(at);
        *to = (*its).language.as_ptr();
    }
    0
}
unsafe extern "system" fn text_numbers(
    its: *mut Text,
    at: u32,
    long: *mut u32,
    to: *mut *mut c_void,
) -> i32 {
    // SAFETY: as above.
    unsafe {
        *long = ((*its).text.len() as u32).saturating_sub(at);
        *to = null_mut();
    }
    0
}

pub struct Typefaces {
    folder: PathBuf,
    asked: Option<(Fallback, Object)>,
}
// SAFETY: DirectWrite's shared objects may be used from any thread.
unsafe impl Send for Typefaces {}
// SAFETY: as above.
unsafe impl Sync for Typefaces {}
impl Typefaces {
    pub fn new() -> Self {
        let folder =
            std::env::var_os("SystemRoot").map_or_else(|| "C:\\Windows".into(), PathBuf::from);
        Self {
            folder: folder.join("Fonts"),
            asked: open(),
        }
    }
    pub fn with(&self, wanted: Wanted) -> Vec<Place> {
        let folder = |name: &str| Place::new(self.folder.join(name), 0);
        let first = if wanted.is_even {
            "consola.ttf"
        } else {
            "arial.ttf"
        };
        let mut places = vec![folder(first)];
        if sign(wanted.c).script.0 <= 2 {
            places.extend(["segoeui.ttf", "seguiemj.ttf", "cambria.ttc", "times.ttf"].map(folder));
        }
        places.extend(self.ask(wanted));
        places
    }
    fn ask(&self, wanted: Wanted) -> Option<Place> {
        let (fallback, collection) = self.asked.as_ref()?;
        let mut text = Text {
            table: &raw const TABLE,
            text: wanted.c.encode_utf16(&mut [0; 2]).to_vec(),
            language: wanted.language.encode_utf16().chain([0]).collect(),
        };
        let many = text.text.len() as u32;
        let (mut done, mut scale, mut font) = (0, 1_f32, null_mut());
        // SAFETY: objects of the kinds their functions give, and `text` stays until they return.
        unsafe {
            let said = fallback.map(
                (&raw mut text).cast(),
                0,
                many,
                collection.raw(),
                std::ptr::null(),
                400,
                0,
                5,
                &raw mut done,
                &raw mut font,
                &raw mut scale,
            );
            let font = Font::made(said, font).ok()?;
            let mut face = null_mut();
            let face = FontFace::made(font.face(&raw mut face), face).ok()?;
            let (mut many, mut file) = (1, null_mut());
            let file = FontFile::made(face.files(&raw mut many, &raw mut file), file).ok()?;
            let (mut key, mut key_long) = (std::ptr::null(), 0);
            if file.key(&raw mut key, &raw mut key_long) < 0 {
                return None;
            }
            let mut loader = null_mut();
            let loader = Object::made(file.loader(&raw mut loader), loader).ok()?;
            let loader = Loader::from(&loader).ok()?;
            let mut long = 0;
            if loader.long(key, key_long, &raw mut long) < 0 {
                return None;
            }
            let mut path = vec![0_u16; long as usize + 1];
            if loader.path(key, key_long, path.as_mut_ptr(), long + 1) < 0 {
                return None;
            }
            let path = std::ffi::OsString::from_wide(&path[..long as usize]);
            Some(Place::new(PathBuf::from(path), face.index()))
        }
    }
}
fn open() -> Option<(Fallback, Object)> {
    let (mut factory, mut collection, mut fallback) = (null_mut(), null_mut(), null_mut());
    // SAFETY: the factory by its name, and what its functions make.
    unsafe {
        let factory = Factory::made(
            DWriteCreateFactory(0, &Factory::ID, &raw mut factory),
            factory,
        )
        .ok()?;
        let collection =
            Object::made(factory.collection(&raw mut collection, 0), collection).ok()?;
        let factory = Factory2::from(factory.object()).ok()?;
        let fallback = Fallback::made(factory.fallback(&raw mut fallback), fallback).ok()?;
        Some((fallback, collection))
    }
}
