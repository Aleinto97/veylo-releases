//! A file of the system seen as bytes in memory: only what is looked at is read.

use std::fs::File;
use std::io;
use std::path::Path;

/// The bytes of a file. For files that nobody writes to while Veylo runs, as those that come with the system: one
/// that is cut short under us would end us.
#[derive(Debug)]
pub struct Mapped {
    at: *const u8,
    long: usize,
}
// SAFETY: the bytes are only read, and stay where they are until this goes.
unsafe impl Send for Mapped {}
// SAFETY: as above.
unsafe impl Sync for Mapped {}

impl Mapped {
    pub fn open(path: &Path) -> io::Result<Self> {
        let file = File::open(path)?;
        let long = usize::try_from(file.metadata()?.len()).unwrap_or(0);
        if long == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        let at = system::map(&file, long)?;
        Ok(Self { at, long })
    }
}
impl AsRef<[u8]> for Mapped {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: so many bytes are there, and nobody changes them.
        unsafe { std::slice::from_raw_parts(self.at, self.long) }
    }
}
impl Drop for Mapped {
    fn drop(&mut self) {
        system::unmap(self.at, self.long);
    }
}

#[cfg(unix)]
mod system {
    use std::ffi::{c_int, c_void};
    use std::fs::File;
    use std::io;
    use std::os::fd::AsRawFd;
    use std::ptr::null_mut;

    unsafe extern "C" {
        // (Where to begin is as wide as an address on all systems that Veylo is made for; it is always 0.)
        fn mmap(
            at: *mut c_void,
            long: usize,
            may: c_int,
            how: c_int,
            file: c_int,
            from: isize,
        ) -> *mut c_void;
        fn munmap(at: *mut c_void, long: usize) -> c_int;
    }
    const READ: c_int = 1;
    const OURS: c_int = 2;

    pub fn map(file: &File, long: usize) -> io::Result<*const u8> {
        // SAFETY: a new place in memory for an open file.
        let at = unsafe { mmap(null_mut(), long, READ, OURS, file.as_raw_fd(), 0) };
        match at.addr() {
            usize::MAX => Err(io::Error::last_os_error()),
            _ => Ok(at.cast()),
        }
    }
    pub fn unmap(at: *const u8, long: usize) {
        // SAFETY: what `map` gave.
        unsafe { munmap(at.cast_mut().cast(), long) };
    }
}
#[cfg(windows)]
mod system {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::io::AsRawHandle;
    use std::ptr::null;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileMappingW(
            file: *mut c_void,
            who: *const c_void,
            may: u32,
            high: u32,
            low: u32,
            name: *const u16,
        ) -> *mut c_void;
        fn MapViewOfFile(
            mapping: *mut c_void,
            may: u32,
            high: u32,
            low: u32,
            long: usize,
        ) -> *mut c_void;
        fn UnmapViewOfFile(at: *const c_void) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const PAGE_READ: u32 = 2;
    const READ: u32 = 4;

    pub fn map(file: &File, _long: usize) -> io::Result<*const u8> {
        // SAFETY: an open file; the view keeps the mapping, so that its handle can go.
        let at = unsafe {
            let mapping = CreateFileMappingW(file.as_raw_handle(), null(), PAGE_READ, 0, 0, null());
            if mapping.is_null() {
                return Err(io::Error::last_os_error());
            }
            let at = MapViewOfFile(mapping, READ, 0, 0, 0);
            CloseHandle(mapping);
            at
        };
        if at.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(at.cast_const().cast())
    }
    pub fn unmap(at: *const u8, _long: usize) {
        // SAFETY: what `map` gave.
        unsafe { UnmapViewOfFile(at.cast()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_is_seen_as_it_is() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
        let mapped = Mapped::open(&path).unwrap();
        assert_eq!(mapped.as_ref(), std::fs::read(&path).unwrap());
        assert!(Mapped::open(Path::new("there is no such file")).is_err());
    }
}
