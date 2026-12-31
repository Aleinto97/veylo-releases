//! The Mac: Core Text says which of its typefaces has a letter, and we read that one's file.

use std::ffi::{c_char, c_void, CStr};
use std::path::PathBuf;
use std::ptr::null;

use super::{Place, Wanted};
use crate::file::many;
use crate::signs::sign;
use crate::Face;

type Thing = *const c_void;
#[repr(C)]
#[derive(Clone, Copy)]
struct Range {
    from: isize,
    many: isize,
}
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(thing: Thing);
    fn CFStringCreateWithBytes(
        by: Thing,
        bytes: *const u8,
        many: isize,
        how: u32,
        is_marked: u8,
    ) -> Thing;
    fn CFStringGetLength(text: Thing) -> isize;
    fn CFStringGetCString(text: Thing, to: *mut c_char, room: isize, how: u32) -> u8;
    fn CFURLGetFileSystemRepresentation(url: Thing, whole: u8, to: *mut u8, room: isize) -> u8;
}
#[link(name = "CoreText", kind = "framework")]
unsafe extern "C" {
    static kCTFontURLAttribute: Thing;
    fn CTFontCreateWithName(name: Thing, size: f64, way: Thing) -> Thing;
    fn CTFontCreateForStringWithLanguage(
        font: Thing,
        text: Thing,
        range: Range,
        language: Thing,
    ) -> Thing;
    fn CTFontCopyAttribute(font: Thing, which: Thing) -> Thing;
    fn CTFontCopyPostScriptName(font: Thing) -> Thing;
}
const UTF8: u32 = 0x0800_0100;

/// Something of the system's, given back when this goes.
struct Held(Thing);
impl Held {
    fn new(thing: Thing) -> Option<Self> {
        (!thing.is_null()).then_some(Self(thing))
    }
    fn text(text: &str) -> Option<Self> {
        // SAFETY: so many bytes of UTF-8.
        Self::new(unsafe {
            CFStringCreateWithBytes(null(), text.as_ptr(), text.len() as isize, UTF8, 0)
        })
    }
    fn as_text(&self) -> Option<String> {
        let mut bytes = [0 as c_char; 512];
        // SAFETY: a text, and room for as many bytes as is said; it ends as it should.
        unsafe {
            let done =
                CFStringGetCString(self.0, bytes.as_mut_ptr(), bytes.len() as isize, UTF8) != 0;
            done.then(|| {
                CStr::from_ptr(bytes.as_ptr())
                    .to_string_lossy()
                    .into_owned()
            })
        }
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: it is ours, and was not given back yet.
        unsafe { CFRelease(self.0) };
    }
}

pub struct Typefaces;
impl Typefaces {
    pub fn new() -> Self {
        Self
    }
    pub fn with(&self, wanted: Wanted) -> Vec<Place> {
        let folder = |name: &str| Place::new(format!("/System/Library/Fonts/{name}"), 0);
        let first = if wanted.is_even {
            "Courier.ttc"
        } else {
            "Helvetica.ttc"
        };
        let mut places = vec![folder(first)];
        let is_chinese = sign(wanted.c).script.name() == *b"Hani";
        if sign(wanted.c).script.0 <= 2 {
            let others = [
                "SFNS.ttf",
                "Apple Color Emoji.ttc",
                "Supplemental/STIXTwoMath.otf",
                "Times.ttc",
            ];
            places.extend(others.map(folder));
        }
        places.extend(asked(wanted));
        if is_chinese {
            // (The newest one is drawn in a way that nobody else can read.)
            places.extend(["Hiragino Sans GB.ttc", "STHeiti Medium.ttc"].map(folder));
        }
        places
    }
}
fn asked(wanted: Wanted) -> Option<Place> {
    let (name, text) = (
        Held::text("Helvetica")?,
        Held::text(wanted.c.encode_utf8(&mut [0; 4]))?,
    );
    let language = Held::text(wanted.language).filter(|_| !wanted.language.is_empty());
    let language = language.as_ref().map_or(null(), |its| its.0);
    // SAFETY: things of the kinds that each function wants, which stay until they return; what they make is ours.
    let (path, name) = unsafe {
        let font = Held::new(CTFontCreateWithName(name.0, 12., null()))?;
        let all = Range {
            from: 0,
            many: CFStringGetLength(text.0),
        };
        let font = Held::new(CTFontCreateForStringWithLanguage(
            font.0, text.0, all, language,
        ))?;
        let url = Held::new(CTFontCopyAttribute(font.0, kCTFontURLAttribute))?;
        let mut bytes = [0_u8; 1024];
        if CFURLGetFileSystemRepresentation(url.0, 1, bytes.as_mut_ptr(), bytes.len() as isize) == 0
        {
            return None;
        }
        let path = CStr::from_bytes_until_nul(&bytes)
            .ok()?
            .to_str()
            .ok()?
            .to_owned();
        (
            PathBuf::from(path),
            Held::new(CTFontCopyPostScriptName(font.0))?.as_text(),
        )
    };
    // (The last one has a box for every letter there is, and for those there are not.)
    if name
        .as_ref()
        .is_some_and(|name| name.contains("LastResort"))
    {
        return None;
    }
    // Which one of those in the file, by its name.
    let data = veylo_base::mapped::Mapped::open(&path).ok()?;
    let data = std::sync::Arc::new(data);
    let count = many(data.as_ref().as_ref());
    let is_it = |i: &u32| {
        let face = Face::read(data.clone(), *i);
        face.and_then(|face| face.name(6))
            .is_some_and(|its| Some(its) == name)
    };
    let index = if count > 1 {
        (0..count).find(is_it).unwrap_or(0)
    } else {
        0
    };
    Some(Place::new(path, index))
}
