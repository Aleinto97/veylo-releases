//! Typefaces of the system, for letters that Veylo's own do not have. Each system is asked in its own way which of
//! its typefaces has a letter; the files are read by us.

/// (Its list is read on all systems, to see that it is read right.)
#[cfg(all(test, not(target_os = "android")))]
#[allow(dead_code)]
mod android;
#[cfg_attr(target_os = "android", path = "android.rs")]
#[cfg_attr(target_os = "macos", path = "mac.rs")]
#[cfg_attr(windows, path = "windows.rs")]
#[cfg_attr(
    not(any(target_os = "android", target_os = "macos", windows)),
    path = "linux.rs"
)]
mod its;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use veylo_base::mapped::Mapped;

use crate::signs;
use crate::Face;

/// Where a typeface is: its file, and which of those in it.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub struct Place {
    pub path: PathBuf,
    pub index: u32,
}
impl Place {
    #[allow(dead_code)]
    fn new(path: impl Into<PathBuf>, index: u32) -> Self {
        Self {
            path: path.into(),
            index,
        }
    }
}
/// What is looked for: a typeface with this letter.
#[derive(Clone, Copy, Debug)]
pub struct Wanted<'a> {
    pub c: char,
    /// All letters as wide as each other.
    pub is_even: bool,
    /// The language of the system, as `it` or `zh-TW`: Chinese signs are drawn otherwise in Japan.
    pub language: &'a str,
}

/// The system's typefaces.
pub struct System {
    its: Arc<OnceLock<its::Typefaces>>,
    language: String,
    open: Mutex<HashMap<Place, Option<Arc<Face>>>>,
}
impl System {
    /// (What the system has is listed aside: that can take a while.)
    pub fn new(language: &str) -> Self {
        let its = Arc::new(OnceLock::new());
        let there = Arc::clone(&its);
        let list = move || {
            there.get_or_init(its::Typefaces::new);
        };
        // (Where no thread can be had it is done when it is needed.)
        let _ = std::thread::Builder::new()
            .name("typefaces".into())
            .spawn(list);
        Self {
            its,
            language: language.to_owned(),
            open: Mutex::default(),
        }
    }
    /// A typeface that can draw a letter, and where it is.
    pub fn with(&self, c: char, is_even: bool) -> Option<(Place, Arc<Face>)> {
        let wanted = Wanted {
            c,
            is_even,
            language: &self.language,
        };
        let its = self.its.get_or_init(its::Typefaces::new);
        its.with(wanted).into_iter().find_map(|place| {
            let face = self.open(&place)?;
            can_draw(&face, c).then_some((place, face))
        })
    }
    fn open(&self, place: &Place) -> Option<Arc<Face>> {
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        let read = || read(&place.path, place.index);
        open.entry(place.clone()).or_insert_with(read).clone()
    }
}
fn read(path: &Path, index: u32) -> Option<Arc<Face>> {
    let data = Arc::new(Mapped::open(path).ok()?);
    Face::read(data, index).map(Arc::new)
}
fn can_draw(face: &Face, c: char) -> bool {
    let Some(glyph) = face.glyph(c) else {
        return false;
    };
    let has_shape = || {
        face.outline(glyph)
            .is_some_and(|outline| !outline.is_empty())
    };
    face.is_coloured(glyph) || has_shape() || signs::sign(c).is_blank()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On any computer there is a typeface with Latin letters, and none with a sign that means nothing.
    #[test]
    fn a_typeface_is_found_for_a_letter() {
        let system = System::new("en");
        let Some((place, face)) = system.with('a', false) else {
            // (A bare machine may have none at all.)
            return;
        };
        assert!(can_draw(&face, 'a'), "{place:?}");
        assert!(system.with('\u{10fffe}', false).is_none());
        // The same one again.
        assert_eq!(system.with('a', false).map(|found| found.0), Some(place));
    }
}
