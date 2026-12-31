//! The line to an X server, and the few things all the others ask of it.

use std::ffi::{c_int, c_long, c_uchar, c_ulong, c_void, CStr};
use std::os::fd::RawFd;
use std::ptr::{null, null_mut};
use std::time::Duration;

use super::library::{kind, Event, Handle, Id, MessageEvent, Xlib};

macro_rules! atoms {
    ($($field:ident $name:literal)*) => {
        /// The names of things, as numbers.
        #[derive(Clone, Copy)]
        pub struct Atoms { $(pub $field: Id,)* }
        impl Atoms {
            fn new(of: impl Fn(&CStr) -> Id) -> Self {
                Self { $($field: of($name),)* }
            }
        }
    };
}
atoms! {
    atom c"ATOM"
    cardinal c"CARDINAL"
    string c"STRING"
    text c"TEXT"
    utf8 c"UTF8_STRING"
    plain c"text/plain"
    plain_utf8 c"text/plain;charset=utf-8"
    name c"WM_NAME"
    class c"WM_CLASS"
    hints c"WM_HINTS"
    size_hints c"WM_SIZE_HINTS"
    normal_hints c"WM_NORMAL_HINTS"
    machine c"WM_CLIENT_MACHINE"
    protocols c"WM_PROTOCOLS"
    delete c"WM_DELETE_WINDOW"
    change_state c"WM_CHANGE_STATE"
    net_name c"_NET_WM_NAME"
    net_icon c"_NET_WM_ICON"
    net_pid c"_NET_WM_PID"
    net_ping c"_NET_WM_PING"
    net_type c"_NET_WM_WINDOW_TYPE"
    net_type_normal c"_NET_WM_WINDOW_TYPE_NORMAL"
    net_active c"_NET_ACTIVE_WINDOW"
    net_state c"_NET_WM_STATE"
    net_full c"_NET_WM_STATE_FULLSCREEN"
    net_large_v c"_NET_WM_STATE_MAXIMIZED_VERT"
    net_large_h c"_NET_WM_STATE_MAXIMIZED_HORZ"
    net_hidden c"_NET_WM_STATE_HIDDEN"
    startup c"_NET_STARTUP_ID"
    startup_begin c"_NET_STARTUP_INFO_BEGIN"
    startup_more c"_NET_STARTUP_INFO"
    clipboard c"CLIPBOARD"
    primary c"PRIMARY"
    targets c"TARGETS"
    incr c"INCR"
    keeper c"CLIPBOARD_MANAGER"
    keep c"SAVE_TARGETS"
    ours c"VEYLO_SELECTION"
    dnd_aware c"XdndAware"
    dnd_enter c"XdndEnter"
    dnd_position c"XdndPosition"
    dnd_status c"XdndStatus"
    dnd_leave c"XdndLeave"
    dnd_drop c"XdndDrop"
    dnd_finished c"XdndFinished"
    dnd_selection c"XdndSelection"
    dnd_types c"XdndTypeList"
    dnd_copy c"XdndActionCopy"
    files c"text/uri-list"
    resources c"RESOURCE_MANAGER"
    settings c"_XSETTINGS_SETTINGS"
    settings_owner c"_XSETTINGS_S0"
    manager c"MANAGER"
}

pub struct Server {
    pub x: &'static Xlib,
    pub display: Handle,
    pub root: Id,
    pub screen: c_int,
    pub atoms: Atoms,
}
/// Something was asked of a window that went in the meantime, or the like: nothing to stop for.
extern "C" fn no_matter(_: Handle, _: *const c_void) -> c_int {
    0
}
impl Server {
    /// The one the environment names.
    pub fn open() -> Result<Self, String> {
        let x = Xlib::get()?;
        // SAFETY: plain calls, in the order the library asks for; no name is the one in the environment.
        unsafe {
            (x.init_threads)();
            let display = (x.open)(null());
            if display.is_null() {
                return Err("no X server answers".into());
            }
            (x.on_error)(no_matter);
            Ok(Self {
                x,
                display,
                root: (x.root)(display),
                screen: (x.screen)(display),
                atoms: Atoms::new(|name| (x.atom)(display, name.as_ptr(), 0)),
            })
        }
    }
    pub fn file(&self) -> RawFd {
        // SAFETY: an open line.
        unsafe { (self.x.file)(self.display) }
    }
    /// Says something of a window: numbers of 32 bits.
    pub fn say(&self, window: Id, what: Id, of: Id, numbers: &[c_ulong]) {
        // SAFETY: (they are as wide as a `long` here, however wide that is.)
        unsafe { self.set(window, what, of, 32, numbers.as_ptr().cast(), numbers.len()) };
    }
    pub fn say_text(&self, window: Id, what: Id, of: Id, text: &[u8]) {
        // SAFETY: as many bytes as it says.
        unsafe { self.set(window, what, of, 8, text.as_ptr(), text.len()) };
    }
    unsafe fn set(
        &self,
        window: Id,
        what: Id,
        of: Id,
        bits: c_int,
        at: *const c_uchar,
        many: usize,
    ) {
        let many = c_int::try_from(many).unwrap_or(0);
        // SAFETY: the caller's. (0: in place of what was there.)
        unsafe { (self.x.set)(self.display, window, what, of, bits, 0, at, many) };
    }
    /// What is said of a window, and of what kind it is. `takes`: it is said no longer.
    pub fn read(&self, window: Id, what: Id, takes: bool) -> Option<(Id, Said)> {
        let (mut of, mut bits, mut many, mut left) = (0, 0, 0, 0);
        let mut at = null_mut();
        // SAFETY: places for all that is answered; what comes is copied and given back.
        unsafe {
            // (So many times four bytes, which nobody reaches.)
            let most: c_long = 8 << 20;
            let is_told = (self.x.read)(
                self.display,
                window,
                what,
                0,
                most,
                takes.into(),
                0,
                &mut of,
                &mut bits,
                &mut many,
                &mut left,
                &mut at,
            ) == 0;
            if at.is_null() {
                return None;
            }
            let many = usize::try_from(many).unwrap_or(0);
            let said = match bits {
                8 => Said::Bytes(std::slice::from_raw_parts(at, many).to_vec()),
                32 => {
                    Said::Numbers(std::slice::from_raw_parts(at.cast::<c_ulong>(), many).to_vec())
                }
                _ => Said::Bytes(Vec::new()),
            };
            (self.x.free)(at.cast());
            (is_told && of != 0).then_some((of, said))
        }
    }
    pub fn numbers(&self, window: Id, what: Id) -> Vec<c_ulong> {
        match self.read(window, what, false) {
            Some((_, Said::Numbers(numbers))) => numbers,
            _ => Vec::new(),
        }
    }
    /// A message to a window, or about one of ours to whoever manages all of them.
    pub fn tell(&self, to: Id, window: Id, what: Id, with: [c_ulong; 5]) {
        let mut event = Event::new();
        event.message = MessageEvent {
            kind: kind::CLIENT_MESSAGE,
            serial: 0,
            is_sent: 1,
            display: self.display,
            window,
            what,
            format: 32,
            with: with.map(|number| number as c_long),
        };
        let mask = if to == self.root {
            kind::WANTS_CHILDREN
        } else {
            0
        };
        // SAFETY: an event of this kind.
        unsafe { (self.x.send)(self.display, to, 0, mask, &mut event) };
    }
    pub fn flush(&self) {
        // SAFETY: an open line.
        unsafe { (self.x.flush)(self.display) };
    }
    /// The next event, if there is one.
    pub fn next(&self) -> Option<Event> {
        let mut event = Event::new();
        // SAFETY: room for an event of any kind.
        unsafe {
            if (self.x.pending)(self.display) == 0 {
                return None;
            }
            (self.x.next)(self.display, &mut event);
        }
        Some(event)
    }
    /// Waits until something comes, from the server or into one of `files`, at most for `time`.
    pub fn wait(&self, files: &[RawFd], time: Option<Duration>) {
        // SAFETY: an open line; and as many files as it says.
        unsafe {
            // (What was sent, and what somebody else read from the line for us.)
            if (self.x.pending)(self.display) > 0 {
                return;
            }
            let files = std::iter::once(self.file()).chain(files.iter().copied());
            let mut looks: Vec<_> = files
                .map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            let time = time.map_or(-1, |time| {
                let up = time.as_micros().div_ceil(1000);
                c_int::try_from(up).unwrap_or(c_int::MAX)
            });
            libc::poll(looks.as_mut_ptr(), looks.len() as _, time);
        }
    }
}
impl Drop for Server {
    fn drop(&mut self) {
        // SAFETY: nobody asks for anything any more.
        unsafe { (self.x.close)(self.display) };
    }
}
/// What was said of a window.
pub enum Said {
    Bytes(Vec<u8>),
    Numbers(Vec<c_ulong>),
}
