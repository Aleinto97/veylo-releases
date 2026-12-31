//! What is copied and pasted.

use std::io::Error;
use std::time::Duration;

use veylo_base::log;

use super::system::{self, Handle};

/// `CF_UNICODETEXT`
const TEXT: u32 = 13;
/// `GMEM_MOVEABLE`
const MOVABLE: u32 = 2;

/// The clipboard, closed again when this goes.
struct Open;
impl Open {
    /// (Another program may have it open just now; none has it for long.)
    fn new(window: Handle) -> Result<Self, Error> {
        for _ in 0..10 {
            // SAFETY: a window of ours, on whose behalf it is opened.
            if unsafe { system::open_clipboard(window) } != 0 {
                return Ok(Self);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err(Error::last_os_error())
    }
}
impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: it is open.
        unsafe { system::close_clipboard() };
    }
}

pub fn copy(window: Handle, text: &str) {
    if let Err(why) = put(window, text) {
        log::warn!("the clipboard takes nothing: {why}");
    }
}
fn put(window: Handle, text: &str) -> Result<(), Error> {
    let _open = Open::new(window)?;
    let text = system::wide(text);
    // SAFETY: as much room as the text needs, which is the system's once it has taken it, and ours to give back else.
    unsafe {
        if system::empty_clipboard() == 0 {
            return Err(Error::last_os_error());
        }
        let memory = system::memory(MOVABLE, size_of_val(&text[..]));
        if memory.is_null() {
            return Err(Error::last_os_error());
        }
        let there = system::memory_lock(memory).cast::<u16>();
        if !there.is_null() {
            std::ptr::copy_nonoverlapping(text.as_ptr(), there, text.len());
            system::memory_unlock(memory);
            if !system::put_clipboard(TEXT, memory).is_null() {
                return Ok(());
            }
        }
        let why = Error::last_os_error();
        system::memory_free(memory);
        Err(why)
    }
}
pub fn paste(window: Handle) -> Option<String> {
    let _open = Open::new(window).ok()?;
    // SAFETY: the memory is the clipboard's, and stays while that is open; it is read as far as it goes.
    unsafe {
        let memory = Some(system::get_clipboard(TEXT)).filter(|memory| !memory.is_null())?;
        let there = system::memory_lock(memory).cast::<u16>();
        if there.is_null() {
            return None;
        }
        let long = system::memory_size(memory) / 2;
        let text = std::slice::from_raw_parts(there, long);
        let text = text.split(|c| *c == 0).next().unwrap_or_default();
        let text = String::from_utf16_lossy(text);
        system::memory_unlock(memory);
        Some(text)
    }
}
