//! The room that is left on a disk.

#[cfg(windows)]
use std::path::Path;

/// Left free on every disk that is written to: a full one stops settings,
/// history and everything else on the device from being saved.
pub const KEEP_FREE: u64 = 500 << 20;

/// Bytes this user can still write to the disk `dir` is on.
#[cfg(unix)]
pub use veylo_base::unix::free_space;

/// Bytes this user can still write to the disk `dir` is on.
#[cfg(windows)]
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: a NUL-terminated UTF-16 path and one u64 to fill, both alive for
    // the call.
    let done = unsafe {
        let null = std::ptr::null_mut;
        crate::system_windows::GetDiskFreeSpaceExW(path.as_ptr(), &mut free, null(), null())
    };
    (done != 0).then_some(free)
}
