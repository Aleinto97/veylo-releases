//! The line to a Wayland compositor (`libwayland-client`, opened at run time: OpenGL's library speaks through the same
//! one). What the compositor says is laid in a row and looked at one after the other, when nothing of the library is on
//! the way any more.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use veylo_base::library::Library;

use super::protocol::{wl_registry, Interface, Kind, Message};

type Handle = *mut c_void;
type Dispatch =
    unsafe extern "C" fn(*const c_void, Handle, u32, *const Message, *const Argument) -> c_int;
/// The functions of `<wayland-client-core.h>` that are used here.
struct Api {
    connect: unsafe extern "C" fn(*const c_char) -> Handle,
    disconnect: unsafe extern "C" fn(Handle),
    file: unsafe extern "C" fn(Handle) -> c_int,
    flush: unsafe extern "C" fn(Handle) -> c_int,
    error: unsafe extern "C" fn(Handle) -> c_int,
    dispatch: unsafe extern "C" fn(Handle) -> c_int,
    round: unsafe extern "C" fn(Handle) -> c_int,
    prepare: unsafe extern "C" fn(Handle) -> c_int,
    read: unsafe extern "C" fn(Handle) -> c_int,
    cancel: unsafe extern "C" fn(Handle),
    ask: unsafe extern "C" fn(Handle, u32, *mut Argument),
    make: unsafe extern "C" fn(Handle, u32, *mut Argument, *const Interface, u32) -> Option<Proxy>,
    listen: unsafe extern "C" fn(Handle, Dispatch, *const c_void, *const c_void) -> c_int,
    listener: unsafe extern "C" fn(Handle) -> *const c_void,
    version: unsafe extern "C" fn(Handle) -> u32,
    destroy: unsafe extern "C" fn(Handle),
}
impl Api {
    fn get() -> Result<&'static Self, String> {
        static API: OnceLock<Result<Api, String>> = OnceLock::new();
        API.get_or_init(Self::load).as_ref().map_err(String::clone)
    }
    fn load() -> Result<Self, String> {
        // SAFETY: a library of the system; each function is taken for what `<wayland-client-core.h>` says it is.
        unsafe {
            let library = Library::open("libwayland-client.so.0")?;
            Ok(Self {
                connect: library.get("wl_display_connect")?,
                disconnect: library.get("wl_display_disconnect")?,
                file: library.get("wl_display_get_fd")?,
                flush: library.get("wl_display_flush")?,
                error: library.get("wl_display_get_error")?,
                dispatch: library.get("wl_display_dispatch_pending")?,
                round: library.get("wl_display_roundtrip")?,
                prepare: library.get("wl_display_prepare_read")?,
                read: library.get("wl_display_read_events")?,
                cancel: library.get("wl_display_cancel_read")?,
                ask: library.get("wl_proxy_marshal_array")?,
                make: library.get("wl_proxy_marshal_array_constructor_versioned")?,
                listen: library.get("wl_proxy_add_dispatcher")?,
                listener: library.get("wl_proxy_get_user_data")?,
                version: library.get("wl_proxy_get_version")?,
                destroy: library.get("wl_proxy_destroy")?,
            })
        }
    }
}

/// An object of the compositor's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(transparent)]
pub struct Proxy(NonNull<c_void>);
impl Proxy {
    pub fn as_ptr(self) -> *mut c_void {
        self.0.as_ptr()
    }
}
/// `wl_argument`: something that goes with a message.
#[derive(Clone, Copy)]
#[repr(C)]
pub union Argument {
    number: i32,
    size: u32,
    text: *const c_char,
    object: *mut c_void,
    bytes: *const Bytes,
    file: c_int,
}
/// `wl_array`.
#[repr(C)]
struct Bytes {
    long: usize,
    room: usize,
    at: *const c_void,
}
pub fn number(number: i32) -> Argument {
    Argument { number }
}
pub fn size(size: u32) -> Argument {
    Argument { size }
}
/// (It has to stay until it is said.)
pub fn text(text: &CStr) -> Argument {
    Argument {
        text: text.as_ptr(),
    }
}
pub fn object(object: impl Into<Option<Proxy>>) -> Argument {
    let object = object.into().map_or(std::ptr::null_mut(), Proxy::as_ptr);
    Argument { object }
}
pub fn file(file: &impl AsRawFd) -> Argument {
    Argument {
        file: file.as_raw_fd(),
    }
}
/// The place of an object that is made.
pub fn new() -> Argument {
    object(None)
}

/// Something the compositor said.
#[derive(Debug)]
pub struct Told {
    pub who: Proxy,
    pub kind: Kind,
    /// Which of the messages of this kind.
    pub code: u32,
    with: VecDeque<Value>,
}
#[derive(Debug)]
enum Value {
    Number(i32),
    Text(Option<String>),
    Object(Option<Proxy>),
    Bytes(Vec<u8>),
    File(OwnedFd),
}
/// What goes with it, one after the other. (Each is of the kind the protocol says.)
impl Told {
    pub fn number(&mut self) -> i32 {
        match self.with.pop_front() {
            Some(Value::Number(number)) => number,
            _ => 0,
        }
    }
    pub fn size(&mut self) -> u32 {
        self.number().cast_unsigned()
    }
    /// One with a fraction.
    pub fn part(&mut self) -> f32 {
        self.number() as f32 / 256.0
    }
    pub fn text(&mut self) -> Option<String> {
        match self.with.pop_front() {
            Some(Value::Text(text)) => text,
            _ => None,
        }
    }
    pub fn object(&mut self) -> Option<Proxy> {
        match self.with.pop_front() {
            Some(Value::Object(object)) => object,
            _ => None,
        }
    }
    pub fn file(&mut self) -> Option<OwnedFd> {
        match self.with.pop_front() {
            Some(Value::File(file)) => Some(file),
            _ => None,
        }
    }
    pub fn numbers(&mut self) -> Vec<u32> {
        match self.with.pop_front() {
            Some(Value::Bytes(bytes)) => {
                let (numbers, _) = bytes.as_chunks();
                numbers.iter().map(|n| u32::from_ne_bytes(*n)).collect()
            }
            _ => Vec::new(),
        }
    }
}
type Row = RefCell<VecDeque<Told>>;

/// The compositor says something to an object: into the row with it.
unsafe extern "C" fn hear(
    kind: *const c_void,
    who: Handle,
    code: u32,
    message: *const Message,
    with: *const Argument,
) -> c_int {
    let (Ok(api), Some(kind)) = (Api::get(), Kind::from_number(kind.addr())) else {
        return 0;
    };
    // SAFETY: what [`Link::listen`] gave with it; the row stays as long as anything can be said. The message says of
    // what kind each thing is that goes with it.
    unsafe {
        let row = &*(api.listener)(who).cast::<Row>();
        let kinds = CStr::from_ptr((*message).kinds).to_bytes();
        let kinds = kinds.iter().filter(|kind| kind.is_ascii_lowercase());
        let mut values = VecDeque::new();
        for (at, of) in kinds.enumerate() {
            let given = *with.add(at);
            values.push_back(match of {
                b's' => Value::Text((!given.text.is_null()).then(|| {
                    let text = CStr::from_ptr(given.text);
                    text.to_string_lossy().into_owned()
                })),
                b'o' => Value::Object(NonNull::new(given.object).map(Proxy)),
                b'n' => {
                    let made = NonNull::new(given.object).map(Proxy);
                    // (It may have been spoken to already: from here on somebody listens.)
                    if let Some(made) = made {
                        let kind = made_by(kind);
                        (api.listen)(
                            made.as_ptr(),
                            hear,
                            number_of(kind),
                            (&raw const *row).cast(),
                        );
                    }
                    Value::Object(made)
                }
                b'a' => {
                    let bytes = given.bytes.as_ref();
                    let bytes = bytes.filter(|bytes| bytes.long > 0 && !bytes.at.is_null());
                    let copied = bytes
                        .map(|bytes| std::slice::from_raw_parts(bytes.at.cast::<u8>(), bytes.long));
                    Value::Bytes(copied.unwrap_or_default().to_vec())
                }
                b'h' => Value::File(OwnedFd::from_raw_fd(given.file)),
                _ => Value::Number(given.number),
            });
        }
        let who = Proxy(NonNull::new_unchecked(who));
        let with = values;
        row.borrow_mut().push_back(Told {
            who,
            kind,
            code,
            with,
        });
    }
    0
}
/// The only objects the compositor makes: what somebody else holds ready for whoever wants it.
fn made_by(kind: Kind) -> Kind {
    match kind {
        Kind::zwp_primary_selection_device_v1 => Kind::zwp_primary_selection_offer_v1,
        _ => Kind::wl_data_offer,
    }
}
fn number_of(kind: Kind) -> *const c_void {
    std::ptr::without_provenance(kind as usize)
}

/// The line itself.
pub struct Link {
    api: &'static Api,
    display: Proxy,
    row: Rc<Row>,
}
impl Link {
    /// To the compositor the environment names.
    pub fn open() -> Result<Self, String> {
        let api = Api::get()?;
        // SAFETY: no name: the one in the environment.
        let display = NonNull::new(unsafe { (api.connect)(std::ptr::null()) });
        let display = display.ok_or("no Wayland compositor answers")?;
        Ok(Self {
            api,
            display: Proxy(display),
            row: Rc::default(),
        })
    }
    pub fn display(&self) -> *mut c_void {
        self.display.as_ptr()
    }
    fn listen(&self, who: Proxy, kind: Kind) {
        let row: *const Row = &raw const *self.row;
        // SAFETY: an object nobody listens to yet; the row goes after all objects (`drop`).
        unsafe { (self.api.listen)(who.as_ptr(), hear, number_of(kind), row.cast()) };
    }

    /// Says something to an object.
    pub fn ask(&self, who: Proxy, code: u32, with: &[Argument]) {
        let mut with: [Argument; 8] = std::array::from_fn(|at| *with.get(at).unwrap_or(&new()));
        // SAFETY: what goes with it is what the protocol says, as every caller here sees to.
        unsafe { (self.api.ask)(who.as_ptr(), code, with.as_mut_ptr()) };
    }
    /// The same, and it makes another object.
    pub fn make(&self, who: Proxy, code: u32, with: &[Argument], kind: Kind) -> Proxy {
        // SAFETY: as above.
        let version = unsafe { (self.api.version)(who.as_ptr()) };
        self.make_version(who, code, with, kind, version)
    }
    fn make_version(
        &self,
        who: Proxy,
        code: u32,
        with: &[Argument],
        kind: Kind,
        version: u32,
    ) -> Proxy {
        let mut with: [Argument; 8] = std::array::from_fn(|at| *with.get(at).unwrap_or(&new()));
        // SAFETY: as above.
        let made = unsafe {
            (self.api.make)(
                who.as_ptr(),
                code,
                with.as_mut_ptr(),
                kind.interface(),
                version,
            )
        };
        // (It is out of memory otherwise.)
        let made = made.expect("room for an object of Wayland's");
        self.listen(made, kind);
        made
    }
    /// Asks for all the compositor has.
    pub fn registry(&self) -> Proxy {
        // `wl_display.get_registry`.
        self.make_version(self.display, 1, &[new()], Kind::wl_registry, 1)
    }
    /// One of the things in the registry, as new as both know it.
    pub fn bind(&self, registry: Proxy, name: u32, kind: Kind, version: u32) -> Proxy {
        let known = CString::new(format!("{kind:?}")).unwrap_or_default();
        let version = version.min(kind.interface().version.cast_unsigned());
        let with = [size(name), text(&known), size(version), new()];
        self.make_version(registry, wl_registry::ask::bind, &with, kind, version)
    }
    pub fn version(&self, who: Proxy) -> u32 {
        // SAFETY: a plain question.
        unsafe { (self.api.version)(who.as_ptr()) }
    }
    /// The end of an object, with the word for it if there is one. What it still said is not looked at.
    pub fn end(&self, who: Proxy, code: Option<u32>) {
        if let Some(code) = code {
            self.ask(who, code, &[]);
        }
        self.row.borrow_mut().retain(|told| told.who != who);
        // SAFETY: nothing here knows it any more.
        unsafe { (self.api.destroy)(who.as_ptr()) };
    }

    pub fn next(&self) -> Option<Told> {
        self.row.borrow_mut().pop_front()
    }
    /// Waits until the compositor has heard all and answered.
    pub fn round(&self) -> Result<(), String> {
        // SAFETY: an open line.
        match unsafe { (self.api.round)(self.display()) } {
            -1 => Err(self.why()),
            _ => Ok(()),
        }
    }
    /// Sends what was said, and waits until something comes, from the compositor or into one of `files`, at most for
    /// `time`.
    pub fn wait(&self, files: &[RawFd], time: Option<Duration>) -> Result<(), String> {
        let (api, display) = (self.api, self.display());
        // SAFETY: an open line, and the order the library asks for: whoever says that they will read reads or says that
        // they will not.
        unsafe {
            while (api.prepare)(display) != 0 {
                if (api.dispatch)(display) < 0 {
                    return Err(self.why());
                }
            }
            let is_all_sent = (api.flush)(display) >= 0;
            let is_gone = !is_all_sent
                && std::io::Error::last_os_error().kind() != std::io::ErrorKind::WouldBlock;
            let mut looks: Vec<libc::pollfd> = std::iter::once((api.file)(display))
                .chain(files.iter().copied())
                .map(|fd| libc::pollfd {
                    fd,
                    events: libc::POLLIN,
                    revents: 0,
                })
                .collect();
            if !is_all_sent {
                looks[0].events |= libc::POLLOUT;
            }
            // (What is in the row already is looked at first.)
            let time = match self.row.borrow().is_empty() && !is_gone {
                true => time.map_or(-1, |time| {
                    // (A little too late is better than again and again.)
                    let up = time.as_micros().div_ceil(1000);
                    c_int::try_from(up).unwrap_or(c_int::MAX)
                }),
                false => 0,
            };
            let many = libc::poll(looks.as_mut_ptr(), looks.len() as _, time);
            let is_here = many > 0 && looks[0].revents & !libc::POLLOUT != 0;
            let is_read = match is_here {
                true => (api.read)(display),
                false => {
                    (api.cancel)(display);
                    0
                }
            };
            if is_read < 0 || (api.dispatch)(display) < 0 || (api.error)(display) != 0 {
                return Err(self.why());
            }
        }
        Ok(())
    }
    /// Sends what was said.
    pub fn flush(&self) {
        // SAFETY: an open line. (What does not go now goes with the next one.)
        unsafe { (self.api.flush)(self.display()) };
    }
    fn why(&self) -> String {
        // SAFETY: a plain question.
        let code = unsafe { (self.api.error)(self.display()) };
        let why = std::io::Error::from_raw_os_error(code);
        format!("the line to the Wayland compositor is gone: {why}")
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        // SAFETY: nobody asks for anything any more.
        unsafe { (self.api.disconnect)(self.display()) };
    }
}
