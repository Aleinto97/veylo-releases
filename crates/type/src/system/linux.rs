//! Linux: `fontconfig` knows what is there and in which order it is wanted. Where there is none, as on some
//! televisions, the usual folders are looked through.

use std::ffi::{c_char, c_int, c_void, CStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null_mut, NonNull};
use std::sync::OnceLock;

use veylo_base::library::Library;

use super::{Place, Wanted};
use crate::signs::sign;

pub struct Typefaces {
    asked: Option<Fontconfig>,
    /// In the order they are wanted, of each family that was asked for.
    lists: [OnceLock<Vec<Listed>>; FAMILIES.len()],
    found: OnceLock<Vec<Place>>,
}
/// (After the first two, those for signs of no script.)
const FAMILIES: [&CStr; 6] = [
    c"sans-serif",
    c"monospace",
    c"system-ui",
    c"emoji",
    c"math",
    c"serif",
];

/// One of the system's, and which letters it has.
struct Listed {
    place: Place,
    letters: NonNull<c_void>,
}
// SAFETY: a set of letters that stays as it is, and is asked by a function that may be called from any thread.
unsafe impl Send for Listed {}
// SAFETY: as above.
unsafe impl Sync for Listed {}

impl Typefaces {
    pub fn new() -> Self {
        let its = Self {
            asked: Fontconfig::open(),
            lists: Default::default(),
            found: OnceLock::new(),
        };
        match its.asked {
            Some(_) => drop(its.list(0)),
            None => drop(its.found()),
        }
        its
    }
    fn list(&self, family: usize) -> &[Listed] {
        let list = || self.asked.as_ref().map(|its| its.sorted(FAMILIES[family]));
        self.lists[family].get_or_init(|| list().unwrap_or_default())
    }
    fn found(&self) -> &[Place] {
        self.found.get_or_init(look_through)
    }
    pub fn with(&self, wanted: Wanted) -> Vec<Place> {
        let Some(asked) = &self.asked else {
            return self.found().to_vec();
        };
        let first = usize::from(wanted.is_even);
        let families = if sign(wanted.c).script.0 > 2 {
            vec![first]
        } else {
            vec![first, 2, 3, 4, 5, 1]
        };
        let of = |family: usize| self.list(family).iter();
        let has = |listed: &&Listed| asked.has(listed.letters, wanted.c);
        // (The first few: one that has the letter and cannot draw it is a rare thing.)
        let places = families
            .into_iter()
            .flat_map(|family| of(family).filter(has).take(3));
        places.map(|listed| listed.place.clone()).collect()
    }
}

/// The few of its functions that are needed.
struct Fontconfig {
    new_pattern: unsafe extern "C" fn() -> *mut c_void,
    add_text: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> c_int,
    add_number: unsafe extern "C" fn(*mut c_void, *const c_char, c_int) -> c_int,
    fill_in: unsafe extern "C" fn(*mut c_void, *mut c_void, c_int) -> c_int,
    sort: unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        c_int,
        *mut *mut c_void,
        *mut c_int,
    ) -> *mut Set,
    text: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *const c_char) -> c_int,
    number: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut c_int) -> c_int,
    letters: unsafe extern "C" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void) -> c_int,
    has: unsafe extern "C" fn(*mut c_void, u32) -> c_int,
}
/// `FcFontSet`.
#[repr(C)]
struct Set {
    many: c_int,
    room: c_int,
    patterns: *mut *mut c_void,
}
impl Fontconfig {
    fn open() -> Option<Self> {
        // SAFETY: fontconfig's own library, and its functions with the signatures of its header.
        unsafe {
            let library = Library::open("libfontconfig.so.1").ok()?;
            Some(Self {
                new_pattern: library.get("FcPatternCreate").ok()?,
                add_text: library.get("FcPatternAddString").ok()?,
                add_number: library.get("FcPatternAddInteger").ok()?,
                fill_in: library.get("FcConfigSubstitute").ok()?,
                sort: library.get("FcFontSort").ok()?,
                text: library.get("FcPatternGetString").ok()?,
                number: library.get("FcPatternGetInteger").ok()?,
                letters: library.get("FcPatternGetCharSet").ok()?,
                has: library.get("FcCharSetHasChar").ok()?,
            })
        }
    }
    /// All typefaces that add a letter to those before them, the one that suits a family best first: upright, neither
    /// light nor bold, neither narrow nor wide. (The list is kept for good: sets of letters are part of it.)
    fn sorted(&self, family: &CStr) -> Vec<Listed> {
        // SAFETY: a pattern of ours with values of the kinds these names have; what comes back is a list, or null.
        unsafe {
            let pattern = (self.new_pattern)();
            if pattern.is_null() {
                return Vec::new();
            }
            (self.add_text)(pattern, c"family".as_ptr(), family.as_ptr());
            for (name, value) in [(c"weight", 80), (c"slant", 0), (c"width", 100)] {
                (self.add_number)(pattern, name.as_ptr(), value);
            }
            (self.fill_in)(null_mut(), pattern, 0);
            let mut said = 0;
            let set = (self.sort)(null_mut(), pattern, 1, null_mut(), &raw mut said);
            let Some(set) = set.as_ref().filter(|set| set.many > 0) else {
                return Vec::new();
            };
            let patterns = std::slice::from_raw_parts(set.patterns, set.many as usize);
            patterns
                .iter()
                .filter_map(|pattern| self.listed(*pattern))
                .collect()
        }
    }
    /// # Safety
    /// A pattern of the system's list.
    unsafe fn listed(&self, pattern: *mut c_void) -> Option<Listed> {
        let (mut path, mut index, mut letters) = (std::ptr::null(), 0, null_mut());
        // SAFETY: each asks for a value of the kind that its name has; what it gives belongs to the list.
        unsafe {
            let said = (self.text)(pattern, c"file".as_ptr(), 0, &raw mut path);
            let path = (said == 0 && !path.is_null()).then(|| CStr::from_ptr(path))?;
            (self.number)(pattern, c"index".as_ptr(), 0, &raw mut index);
            (self.letters)(pattern, c"charset".as_ptr(), 0, &raw mut letters);
            let path = Path::new(std::ffi::OsStr::from_bytes(path.to_bytes()));
            Some(Listed {
                // (The upper half says which of its named variations is meant.)
                place: Place::new(path, index as u32 & 0xffff),
                letters: NonNull::new(letters)?,
            })
        }
    }
    fn has(&self, letters: NonNull<c_void>, c: char) -> bool {
        // SAFETY: a set of letters of a list that is kept.
        unsafe { (self.has)(letters.as_ptr(), c as u32) != 0 }
    }
}

/// All typefaces in the usual folders: upright ones that are neither light nor bold, sans-serif first.
fn look_through() -> Vec<Place> {
    let mut paths = Vec::new();
    let mut folders = vec![
        (PathBuf::from("/usr/share/fonts"), 0),
        (PathBuf::from("/usr/lib/fonts"), 0),
    ];
    while let Some((folder, deep)) = folders.pop() {
        for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
            let path = entry.path();
            let is_one = |ends: &str| {
                path.extension()
                    .is_some_and(|its| its.eq_ignore_ascii_case(ends))
            };
            if path.is_dir() {
                if deep < 4 {
                    folders.push((path, deep + 1));
                }
            } else if ["ttf", "otf", "ttc"].into_iter().any(is_one) {
                paths.push(path);
            }
        }
    }
    let rank = |path: &PathBuf| {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase();
        let is_odd = [
            "bold",
            "light",
            "thin",
            "black",
            "italic",
            "oblique",
            "medium",
            "condensed",
            "mono",
        ];
        let is_odd = is_odd.iter().filter(|word| name.contains(*word)).count();
        (is_odd, !name.contains("sans"), name)
    };
    paths.sort_by_cached_key(rank);
    paths.truncate(200);
    paths.into_iter().map(|path| Place::new(path, 0)).collect()
}
