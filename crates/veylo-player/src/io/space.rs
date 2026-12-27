//! The room that is left on a disk.

use std::path::Path;

/// Left free on every disk that is written to: a full one stops settings,
/// history and everything else on the device from being saved.
pub const KEEP_FREE: u64 = 500 << 20;

/// Bytes this user can still write to the disk `dir` is on.
#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // The fields are 32 bits wide on some targets.
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: a valid NUL-terminated path and a buffer of the right type, read
    // only once the call says it filled it.
    let info = unsafe {
        if libc::statvfs(path.as_ptr(), info.as_mut_ptr()) != 0 {
            return None;
        }
        info.assume_init()
    };
    Some((info.f_bavail as u64).saturating_mul(info.f_frsize as u64))
}

/// Bytes this user can still write to the disk `dir` is on.
#[cfg(windows)]
pub fn free_space(dir: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0u64;
    // SAFETY: a NUL-terminated UTF-16 path and one u64 to fill, both alive for
    // the call.
    unsafe {
        windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW(
            windows::core::PCWSTR(path.as_ptr()),
            Some(&mut free),
            None,
            None,
        )
    }
    .ok()?;
    Some(free)
}
