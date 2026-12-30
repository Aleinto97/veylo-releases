//! Libraries of the system that are opened while Veylo runs: one that is not there is no reason not to start.

use std::ffi::{c_void, CString};
use std::ptr::NonNull;

/// A library of the system. It is never closed: what was found in it stays good.
#[derive(Clone, Copy, Debug)]
pub struct Library(NonNull<c_void>);
// SAFETY: only the name the system knows it by; all it can be asked may be asked from any thread.
unsafe impl Send for Library {}
// SAFETY: as above.
unsafe impl Sync for Library {}

impl Library {
    /// Opens one by its name (on Windows from the system's own folder only).
    ///
    /// # Safety
    /// What the library does when it is opened is done.
    pub unsafe fn open(name: &str) -> Result<Self, String> {
        let opened = CString::new(name).ok().and_then(|c| system::open(&c));
        opened.map(Self).ok_or_else(|| why(name))
    }
    /// A function or a variable of it, by its name.
    ///
    /// # Safety
    /// It has to be a `T`: a pointer to a function of the same signature, or to a variable.
    pub unsafe fn get<T: Copy>(self, name: &str) -> Result<T, String> {
        const { assert!(size_of::<T>() == size_of::<*mut c_void>()) }
        let found = CString::new(name)
            .ok()
            .and_then(|c| system::find(self.0, &c));
        let found = found.ok_or_else(|| why(name))?;
        // SAFETY: both are pointers, and that it is one to such a thing is the caller's promise.
        Ok(unsafe { std::mem::transmute_copy(&found) })
    }
}
/// What was wrong with the last one.
fn why(name: &str) -> String {
    match system::why() {
        Some(why) if why.contains(name) => why,
        Some(why) => format!("{name}: {why}"),
        None => format!("{name} is not there"),
    }
}

#[cfg(unix)]
mod system {
    use std::ffi::{c_char, c_int, c_void, CStr};
    use std::ptr::NonNull;

    #[cfg_attr(any(target_os = "linux", target_os = "android"), link(name = "dl"))]
    unsafe extern "C" {
        fn dlopen(name: *const c_char, how: c_int) -> *mut c_void;
        fn dlsym(library: *mut c_void, name: *const c_char) -> *mut c_void;
        fn dlerror() -> *const c_char;
    }
    /// Each function is looked for when it is first called; what is in it is for us alone.
    const LAZY: c_int = 1;

    pub fn open(name: &CStr) -> Option<NonNull<c_void>> {
        // SAFETY: a name that ends as it should.
        NonNull::new(unsafe { dlopen(name.as_ptr(), LAZY) })
    }
    pub fn find(library: NonNull<c_void>, name: &CStr) -> Option<NonNull<c_void>> {
        // SAFETY: a library that is open, and a name that ends as it should.
        NonNull::new(unsafe { dlsym(library.as_ptr(), name.as_ptr()) })
    }
    pub fn why() -> Option<String> {
        // SAFETY: a text of the system's, or none, which stays until this thread asks for something else.
        unsafe {
            let why = dlerror();
            (!why.is_null()).then(|| CStr::from_ptr(why).to_string_lossy().into_owned())
        }
    }
}
#[cfg(windows)]
mod system {
    use std::ffi::{c_char, c_void, CStr};
    use std::ptr::{null_mut, NonNull};

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryExA(name: *const c_char, file: *mut c_void, how: u32) -> *mut c_void;
        fn GetProcAddress(library: *mut c_void, name: *const c_char) -> *mut c_void;
    }
    const FROM_SYSTEM32: u32 = 0x800;

    pub fn open(name: &CStr) -> Option<NonNull<c_void>> {
        // SAFETY: a name that ends as it should.
        NonNull::new(unsafe { LoadLibraryExA(name.as_ptr(), null_mut(), FROM_SYSTEM32) })
    }
    pub fn find(library: NonNull<c_void>, name: &CStr) -> Option<NonNull<c_void>> {
        // SAFETY: a library that is open, and a name that ends as it should.
        NonNull::new(unsafe { GetProcAddress(library.as_ptr(), name.as_ptr()) })
    }
    pub fn why() -> Option<String> {
        let last = std::io::Error::last_os_error();
        (last.raw_os_error() != Some(0)).then(|| last.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_in_a_library_is_found_and_the_rest_is_not() {
        let (library, function) = match () {
            _ if cfg!(windows) => ("kernel32.dll", "GetCurrentProcessId"),
            _ if cfg!(target_os = "macos") => ("/usr/lib/libSystem.B.dylib", "getpid"),
            _ if cfg!(target_os = "android") => ("libc.so", "getpid"),
            _ => ("libc.so.6", "getpid"),
        };
        // SAFETY: open already, and a function that takes nothing and gives a number.
        unsafe {
            let library = Library::open(library).unwrap();
            let id: unsafe extern "system" fn() -> u32 = library.get(function).unwrap();
            assert_eq!(id(), std::process::id());
            let none = library.get::<*const u8>("veylo_has_no_such_function");
            assert!(none.unwrap_err().contains("veylo_has_no_such_function"));
            let none = Library::open("veylo-has-no-such-library.so").unwrap_err();
            assert!(none.contains("veylo-has-no-such-library.so"), "{none}");
            assert!(Library::open("a\0b").is_err());
        }
    }
}
