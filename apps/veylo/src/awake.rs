//! Keeps the screen on while a film plays: without a key pressed for some minutes the system would
//! dim it, lock it or put its screen saver over the picture, the sound going on underneath.
//!
//! Paused, or with the player closed, the system does as it likes: a still picture is what screen
//! savers are for. Android hears more than that: whose sound is to be heard ([`crate::android::film`]).

/// A film on the screen, as the thread that shows its pictures has it: whatever ends that thread
/// lets the screen go. The interface cannot tell, it draws nothing while its window is hidden.
#[derive(Default)]
pub struct Film(Option<system::Hold>, system::Open);

impl Film {
    /// Whether it plays now. Cheap: told with every picture.
    pub fn plays(&mut self, on: bool) {
        if on != self.0.is_some() && !cfg!(test) {
            self.0 = on.then(system::Hold::new);
        }
    }

    /// Where it is, for the headphones' button and the like.
    #[cfg(target_os = "android")]
    pub fn is_at(&mut self, title: &str, s: &veylo_player::engine::EngineState) {
        self.1.is_at(title, s);
    }
}

#[cfg(feature = "webos")]
use crate::webos::awake as system;

/// Linux: `org.freedesktop.ScreenSaver`, which GNOME, KDE, hypridle and the others answer.
#[cfg(all(target_os = "linux", not(feature = "webos")))]
#[path = "awake/linux.rs"]
mod system;

#[cfg(target_os = "android")]
use crate::android::film as system;

#[cfg(windows)]
mod system {
    use windows::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED,
    };

    pub type Open = ();

    /// Counts for the thread that asked, as long as it runs.
    pub struct Hold(std::marker::PhantomData<*const ()>);

    impl Hold {
        pub fn new() -> Self {
            // SAFETY: a plain system call.
            unsafe {
                SetThreadExecutionState(ES_CONTINUOUS | ES_DISPLAY_REQUIRED | ES_SYSTEM_REQUIRED)
            };
            Self(std::marker::PhantomData)
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            // SAFETY: as above; not `Send`, so on the same thread.
            unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
        }
    }
}

#[cfg(target_os = "macos")]
mod system {
    use std::ffi::{c_char, c_void};

    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPMAssertionCreateWithName(
            kind: *const c_void,
            level: u32,
            name: *const c_void,
            id: *mut u32,
        ) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            text: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFRelease(object: *const c_void);
    }
    pub type Open = ();
    const UTF8: u32 = 0x0800_0100;
    const LEVEL_ON: u32 = 255;

    /// The assertion under which the display stays on, if there is one.
    pub struct Hold(Option<u32>);

    impl Hold {
        pub fn new() -> Self {
            let mut held = None;
            // SAFETY: Core Foundation strings made here and released here; the call copies them.
            unsafe {
                let text = |t: &std::ffi::CStr| {
                    CFStringCreateWithCString(std::ptr::null(), t.as_ptr(), UTF8)
                };
                let kind = text(c"PreventUserIdleDisplaySleep");
                let name = text(c"Veylo plays a film");
                let mut id = 0;
                if !kind.is_null()
                    && !name.is_null()
                    && IOPMAssertionCreateWithName(kind, LEVEL_ON, name, &mut id) == 0
                {
                    held = Some(id);
                }
                for made in [kind, name] {
                    if !made.is_null() {
                        CFRelease(made);
                    }
                }
            }
            Self(held)
        }
    }

    impl Drop for Hold {
        fn drop(&mut self) {
            if let Some(id) = self.0 {
                // SAFETY: an assertion made above, released once.
                unsafe { IOPMAssertionRelease(id) };
            }
        }
    }
}
