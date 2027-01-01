//! Android's main thread, on which everything that is seen of its own has to be asked for: what is to be done there
//! waits in a line, and a bell in that thread's own loop (`<android/looper.h>`) says that there is something.

use std::collections::VecDeque;
use std::ffi::{c_int, c_void};
use std::io::{PipeReader, PipeWriter, Read, Write};
use std::os::fd::AsRawFd;
use std::sync::mpsc::{channel, RecvTimeoutError, Sender};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::error::{Context, Result};

type Task = Box<dyn FnOnce() + Send>;
static WAITING: Mutex<VecDeque<Task>> = Mutex::new(VecDeque::new());
static BELL: OnceLock<(PipeReader, PipeWriter)> = OnceLock::new();

#[link(name = "android")]
unsafe extern "C" {
    fn ALooper_forThread() -> *mut c_void;
    fn ALooper_addFd(
        looper: *mut c_void,
        file: c_int,
        name: c_int,
        events: c_int,
        call: unsafe extern "C" fn(c_int, c_int, *mut c_void) -> c_int,
        data: *mut c_void,
    ) -> c_int;
}

/// From now on this thread, which is the main one, does what it is asked to.
pub fn listen() -> Result<()> {
    /// `ALOOPER_POLL_CALLBACK`
    const BY_CALL: c_int = -2;
    /// `ALOOPER_EVENT_INPUT`
    const COMES: c_int = 1;
    let pipe = std::io::pipe().context("no bell for the main thread")?;
    let (bell, _) = BELL.get_or_init(|| pipe);
    // SAFETY: this thread's own loop, a file that is never closed, and a function that is always there.
    let done = unsafe {
        let looper = ALooper_forThread();
        crate::ensure!(!looper.is_null(), "the main thread has no loop");
        ALooper_addFd(
            looper,
            bell.as_raw_fd(),
            BY_CALL,
            COMES,
            rung,
            std::ptr::null_mut(),
        )
    };
    crate::ensure!(done == 1, "the main thread does not listen");
    Ok(())
}
unsafe extern "C" fn rung(_file: c_int, _events: c_int, _data: *mut c_void) -> c_int {
    if let Some((bell, _)) = BELL.get() {
        let _ = { bell }.read(&mut [0; 64]);
    }
    // (What is asked for meanwhile rings again.)
    let tasks = std::mem::take(&mut *WAITING.lock().unwrap_or_else(PoisonError::into_inner));
    for task in tasks {
        // (Whoever falls over has said why; the others are done all the same.)
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
    }
    1
}
/// Has this done on the main thread, after all that was asked for before.
pub fn on_main(what: impl FnOnce() + Send + 'static) {
    let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
    waiting.push_back(Box::new(what));
    if let (1, Some((_, bell))) = (waiting.len(), BELL.get()) {
        let _ = (&*bell).write(&[1]);
    }
}

/// Something that is to be done later. Dropped before that, it is not.
#[derive(Debug)]
pub struct Later {
    _is_wanted: Sender<()>,
}
/// Has this done on the main thread in so long (of the time in which the device is awake).
pub fn on_main_after(time: Duration, what: impl FnOnce() + Send + 'static) -> Later {
    let (is_wanted, over) = channel();
    let wait = move || {
        if over.recv_timeout(time) == Err(RecvTimeoutError::Timeout) {
            on_main(what);
        }
    };
    let _ = std::thread::Builder::new()
        .name("veylo-later".into())
        .spawn(wait);
    Later {
        _is_wanted: is_wanted,
    }
}
