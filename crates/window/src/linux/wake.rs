//! A bell that any thread can ring to wake the one that waits at the window's line.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::Arc;

#[derive(Clone)]
pub struct Bell(Arc<OwnedFd>);
impl Bell {
    pub fn new() -> Result<Self, String> {
        // SAFETY: a plain call; what it gives is ours alone.
        let made = unsafe {
            let file = libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK);
            (file >= 0).then(|| OwnedFd::from_raw_fd(file))
        };
        let made = made.ok_or_else(|| std::io::Error::last_os_error().to_string())?;
        Ok(Self(Arc::new(made)))
    }
    pub fn ring(&self) {
        let one = 1_u64;
        // SAFETY: eight bytes, as it wants them. (It is full only when it rings already.)
        unsafe { libc::write(self.0.as_raw_fd(), (&raw const one).cast(), 8) };
    }
    /// Heard.
    pub fn hush(&self) {
        let mut count = 0_u64;
        // SAFETY: room for eight bytes. (Nothing to read is no error here.)
        unsafe { libc::read(self.0.as_raw_fd(), (&raw mut count).cast(), 8) };
    }
    pub fn file(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}
