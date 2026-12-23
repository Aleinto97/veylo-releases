//! `libplayerAPIs.so.1`, the television's media library: the few methods of
//! its C++ class `StarfishMediaAPIs` used here, resolved at run time by their
//! mangled names (webOS 5; the library is part of the system, not of Veylo).

use std::alloc::{alloc_zeroed, dealloc, Layout};
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::OnceLock;

/// The library's callback: an event number, a value and a text.
pub type Callback = unsafe extern "C" fn(c_int, i64, *const c_char, *mut c_void);

type Construct = unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void;
type Plain = unsafe extern "C" fn(*mut c_void) -> bool;
type WithText = unsafe extern "C" fn(*mut c_void, *const c_char) -> bool;
type LoadFn = unsafe extern "C" fn(*mut c_void, *const c_char, Callback, *mut c_void) -> bool;
/// Returns a `std::string` by value: its address comes first, then `this`.
type FeedFn = unsafe extern "C" fn(*mut CxxString, *mut c_void, *const c_char);

/// libstdc++'s `std::string` (the C++11 one).
#[repr(C)]
struct CxxString {
    data: *mut c_char,
    len: usize,
    /// Short texts live here; `data` points at it then.
    local: [u8; 16],
}

impl CxxString {
    const fn new() -> Self {
        Self {
            data: std::ptr::null_mut(),
            len: 0,
            local: [0; 16],
        }
    }

    /// The text, letting go of what the library allocated for it.
    ///
    /// # Safety
    /// `self` was filled by the library and is read once, where it was filled
    /// (short texts point into it).
    unsafe fn take(&mut self) -> String {
        if self.data.is_null() {
            return String::new();
        }
        let bytes = std::slice::from_raw_parts(self.data.cast::<u8>(), self.len.min(4096));
        let text = String::from_utf8_lossy(bytes).into_owned();
        if self.data.cast::<u8>() != self.local.as_mut_ptr() {
            // `operator delete` is `free` in the system's libstdc++.
            libc::free(self.data.cast());
        }
        self.data = std::ptr::null_mut();
        text
    }
}

struct Api {
    construct: Construct,
    destroy: unsafe extern "C" fn(*mut c_void),
    load: LoadFn,
    unload: Plain,
    play: Plain,
    pause: Plain,
    flush: Plain,
    feed: FeedFn,
    time_to_decode: WithText,
    hdr_info: WithText,
    foreground: Plain,
    load_completed: Plain,
}

fn api() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: a system library; each symbol is cast to the signature its
        // mangled name spells out. The handle is never closed.
        unsafe {
            let lib = libloading::Library::new("libplayerAPIs.so.1").map_err(|e| e.to_string())?;
            let lib: &'static libloading::Library = Box::leak(Box::new(lib));
            macro_rules! sym {
                ($name:literal) => {
                    *lib.get($name).map_err(|e| e.to_string())?
                };
            }
            Ok(Api {
                construct: sym!(b"_ZN17StarfishMediaAPIsC1EPKc\0"),
                destroy: sym!(b"_ZN17StarfishMediaAPIsD1Ev\0"),
                load: sym!(b"_ZN17StarfishMediaAPIs4LoadEPKcPFvixS1_PvES2_\0"),
                unload: sym!(b"_ZN17StarfishMediaAPIs6UnloadEv\0"),
                play: sym!(b"_ZN17StarfishMediaAPIs4PlayEv\0"),
                pause: sym!(b"_ZN17StarfishMediaAPIs5PauseEv\0"),
                flush: sym!(b"_ZN17StarfishMediaAPIs5flushEv\0"),
                feed: sym!(b"_ZN17StarfishMediaAPIs4FeedB5cxx11EPKc\0"),
                time_to_decode: sym!(b"_ZN17StarfishMediaAPIs15setTimeToDecodeEPKc\0"),
                hdr_info: sym!(b"_ZN17StarfishMediaAPIs10setHdrInfoEPKc\0"),
                foreground: sym!(b"_ZN17StarfishMediaAPIs16notifyForegroundEv\0"),
                load_completed: sym!(b"_ZN17StarfishMediaAPIs15isLoadCompletedEv\0"),
            })
        }
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// Whether this system has the library.
pub fn available() -> Result<(), String> {
    api().map(|_| ())
}

/// Room for the C++ object. Its size is not in any header; it holds little
/// more than a pointer to its private part.
const OBJECT: Layout = match Layout::from_size_align(16 * 1024, 16) {
    Ok(l) => l,
    Err(_) => panic!("a valid layout"),
};

/// What `Feed` answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fed {
    Taken,
    /// No room, or not ready for data yet.
    Later,
    Refused,
}

/// One `StarfishMediaAPIs` object.
pub struct Player {
    api: &'static Api,
    object: *mut c_void,
    loaded: bool,
}

// SAFETY: the object is used under its owner's lock, one call at a time; the
// library has threads of its own and expects calls from any.
unsafe impl Send for Player {}

impl Player {
    pub fn new() -> Result<Self, String> {
        let api = api()?;
        // SAFETY: zeroed room far larger than the object, freed in `drop`.
        unsafe {
            let object = alloc_zeroed(OBJECT).cast::<c_void>();
            if object.is_null() {
                return Err("out of memory".into());
            }
            (api.construct)(object, std::ptr::null());
            Ok(Self {
                api,
                object,
                loaded: false,
            })
        }
    }

    /// Starts loading; `user` is handed to `callback` until [`Self::unload`]
    /// returned and must stay valid that long.
    pub fn load(&mut self, message: &str, callback: Callback, user: *mut c_void) -> bool {
        let Ok(message) = CString::new(message) else {
            return false;
        };
        self.loaded = true;
        // The television's resources go to the app in front: it says so itself.
        // SAFETY: a live object.
        let front = unsafe { (self.api.foreground)(self.object) };
        log::debug!("starfish: in front ok={front}");
        // SAFETY: a live object, a NUL-terminated message, the declared callback.
        unsafe { (self.api.load)(self.object, message.as_ptr(), callback, user) }
    }

    /// Whether the pipeline that was loaded takes data.
    pub fn load_completed(&self) -> bool {
        // SAFETY: a live object.
        unsafe { (self.api.load_completed)(self.object) }
    }

    pub fn unload(&mut self) {
        if std::mem::take(&mut self.loaded) {
            // SAFETY: a live object.
            unsafe { (self.api.unload)(self.object) };
        }
    }

    pub fn play(&mut self) -> bool {
        // SAFETY: a live object (here and below).
        unsafe { (self.api.play)(self.object) }
    }

    pub fn pause(&mut self) -> bool {
        // SAFETY: see `play`.
        unsafe { (self.api.pause)(self.object) }
    }

    pub fn flush(&mut self) -> bool {
        // SAFETY: see `play`.
        unsafe { (self.api.flush)(self.object) }
    }

    pub fn set_time_to_decode(&mut self, message: &str) -> bool {
        self.with_text(self.api.time_to_decode, message)
    }

    pub fn set_hdr_info(&mut self, message: &str) -> bool {
        self.with_text(self.api.hdr_info, message)
    }

    fn with_text(&self, f: WithText, message: &str) -> bool {
        CString::new(message).is_ok_and(|m| {
            // SAFETY: a live object and a NUL-terminated message.
            unsafe { f(self.object, m.as_ptr()) }
        })
    }

    /// Hands over the bytes `message` points at (copied before this returns).
    pub fn feed(&mut self, message: &str) -> Fed {
        let Ok(message) = CString::new(message) else {
            return Fed::Refused;
        };
        let mut answer = CxxString::new();
        // SAFETY: the string is constructed in `answer` by the callee and
        // read in place; the message outlives the call.
        let text = unsafe {
            (self.api.feed)(&mut answer, self.object, message.as_ptr());
            answer.take()
        };
        if text.contains("Ok") {
            Fed::Taken
        } else if text.contains("BufferFull") || text.contains("NotReady") {
            Fed::Later
        } else {
            log::warn!("starfish: data refused: {text}");
            Fed::Refused
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.unload();
        // SAFETY: the object was constructed in `new` and goes exactly once.
        unsafe {
            (self.api.destroy)(self.object);
            dealloc(self.object.cast(), OBJECT);
        }
    }
}

/// A callback's text.
///
/// # Safety
/// `text` is null or NUL-terminated.
pub unsafe fn text(text: *const c_char) -> String {
    if text.is_null() {
        String::new()
    } else {
        CStr::from_ptr(text).to_string_lossy().into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_string_is_read_in_place() {
        let mut s = CxxString::new();
        s.local[..2].copy_from_slice(b"Ok");
        s.data = s.local.as_mut_ptr().cast();
        s.len = 2;
        // SAFETY: laid out as libstdc++ does.
        assert_eq!(unsafe { s.take() }, "Ok");
        assert_eq!(unsafe { CxxString::new().take() }, "");
        // A long one owns its memory.
        let text = CString::new("a text of more than fifteen bytes").unwrap();
        let mut s = CxxString::new();
        // SAFETY: strdup's copy is freed by `take`.
        unsafe {
            s.data = libc::strdup(text.as_ptr());
            s.len = text.as_bytes().len();
            assert_eq!(s.take(), text.to_str().unwrap());
        }
    }
}
