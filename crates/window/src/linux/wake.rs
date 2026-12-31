//! A bell that any thread can ring to wake the one that waits at the window's line.

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;

#[derive(Clone)]
pub struct Bell(Arc<File>);
impl Bell {
    pub fn new() -> Result<Self, String> {
        let bell = veylo_base::unix::bell().map_err(|why| why.to_string())?;
        Ok(Self(Arc::new(bell)))
    }
    pub fn ring(&self) {
        // (It is full only when it rings already.)
        let _ = (&*self.0).write(&1_u64.to_ne_bytes());
    }
    /// Heard.
    pub fn hush(&self) {
        // (Nothing to read is no error here.)
        let _ = (&*self.0).read(&mut [0; 8]);
    }
    pub fn file(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}
