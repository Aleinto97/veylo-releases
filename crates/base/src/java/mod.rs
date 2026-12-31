//! Java, as Android has it: what a program without any of its own asks of the system by it (`<jni.h>`).

mod door;
#[cfg(target_os = "android")]
mod main_thread;
mod names;

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::marker::PhantomData;
use std::ptr::{null, null_mut, NonNull};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};

use crate::error::{Context, Result};

pub use self::door::Door;
#[cfg(target_os = "android")]
pub use self::main_thread::{on_main, on_main_after, Later};
use self::names::Name;

/// The machine Java runs in, and the activity (a global reference): both stay as long as the process.
static MACHINE: AtomicPtr<Machine> = AtomicPtr::new(null_mut());
static ACTIVITY: AtomicPtr<c_void> = AtomicPtr::new(null_mut());

/// `JavaVM`: a table of functions.
pub struct Machine(*const [*const c_void; 8]);
/// `JNIEnv`: a table of functions, for one thread.
struct Table(*const [*const c_void; 233]);
type Handle = *mut c_void;

/// `jvalue`.
#[derive(Clone, Copy)]
#[repr(C)]
union Argument {
    truth: u8,
    int: i32,
    long: i64,
    float: f32,
    object: Handle,
}
/// `JNINativeMethod`.
#[repr(C)]
struct Method {
    name: *const c_char,
    kinds: *const c_char,
    call: *const c_void,
}
macro_rules! functions {
    ($($(#[$doc:meta])* $name:ident = $at:literal ($($arg:ident: $of:ty),*) $(-> $out:ty)?;)*) => {
        impl Table {
            $(
                $(#[$doc])*
                /// # Safety
                /// On the thread this is for, and with what the function of this name expects.
                #[inline]
                unsafe fn $name(&mut self, $($arg: $of),*) $(-> $out)? {
                    // SAFETY: at this place of the table stands a function with this signature.
                    unsafe {
                        let function = std::mem::transmute::<
                            *const c_void,
                            unsafe extern "system" fn(*mut Self $(, $of)*) $(-> $out)?,
                        >((*self.0)[$at]);
                        function(self $(, $arg)*)
                    }
                }
            )*
        }
    };
}
functions! {
    find_class = 6 (name: *const c_char) -> Handle;
    exception = 15 () -> Handle;
    exception_clear = 17 ();
    push_frame = 19 (room: i32) -> i32;
    pop_frame = 20 (result: Handle) -> Handle;
    new_global = 21 (object: Handle) -> Handle;
    drop_global = 22 (object: Handle);
    is_same = 24 (one: Handle, other: Handle) -> u8;
    new_local = 25 (object: Handle) -> Handle;
    new_object = 30 (class: Handle, method: Handle, with: *const Argument) -> Handle;
    class_of = 31 (object: Handle) -> Handle;
    is_one_of = 32 (object: Handle, class: Handle) -> u8;
    method = 33 (class: Handle, name: *const c_char, kinds: *const c_char) -> Handle;
    call_object = 36 (object: Handle, method: Handle, with: *const Argument) -> Handle;
    call_truth = 39 (object: Handle, method: Handle, with: *const Argument) -> u8;
    call_int = 51 (object: Handle, method: Handle, with: *const Argument) -> i32;
    call_long = 54 (object: Handle, method: Handle, with: *const Argument) -> i64;
    call_float = 57 (object: Handle, method: Handle, with: *const Argument) -> f32;
    call_nothing = 63 (object: Handle, method: Handle, with: *const Argument);
    call_parent_truth = 69 (object: Handle, class: Handle, method: Handle, with: *const Argument) -> u8;
    call_parent_nothing = 93 (object: Handle, class: Handle, method: Handle, with: *const Argument);
    field = 94 (class: Handle, name: *const c_char, kind: *const c_char) -> Handle;
    get_object = 95 (object: Handle, field: Handle) -> Handle;
    get_int = 100 (object: Handle, field: Handle) -> i32;
    get_long = 101 (object: Handle, field: Handle) -> i64;
    set_int = 109 (object: Handle, field: Handle, to: i32);
    static_method = 113 (class: Handle, name: *const c_char, kinds: *const c_char) -> Handle;
    call_static_object = 116 (class: Handle, method: Handle, with: *const Argument) -> Handle;
    call_static_truth = 119 (class: Handle, method: Handle, with: *const Argument) -> u8;
    call_static_int = 131 (class: Handle, method: Handle, with: *const Argument) -> i32;
    call_static_long = 134 (class: Handle, method: Handle, with: *const Argument) -> i64;
    call_static_float = 137 (class: Handle, method: Handle, with: *const Argument) -> f32;
    call_static_nothing = 143 (class: Handle, method: Handle, with: *const Argument);
    static_field = 144 (class: Handle, name: *const c_char, kind: *const c_char) -> Handle;
    get_static_int = 150 (class: Handle, field: Handle) -> i32;
    new_text = 163 (letters: *const u16, long: i32) -> Handle;
    text_long = 164 (text: Handle) -> i32;
    list_long = 171 (list: Handle) -> i32;
    new_list = 172 (long: i32, class: Handle, with: Handle) -> Handle;
    get_of_list = 173 (list: Handle, at: i32) -> Handle;
    set_in_list = 174 (list: Handle, at: i32, to: Handle);
    new_bytes = 176 (long: i32) -> Handle;
    new_ints = 179 (long: i32) -> Handle;
    get_ints = 203 (ints: Handle, from: i32, long: i32, into: *mut i32);
    set_bytes = 208 (bytes: Handle, from: i32, long: i32, with: *const u8);
    register = 215 (class: Handle, methods: *const Method, many: i32) -> i32;
    read_text = 220 (text: Handle, from: i32, long: i32, into: *mut u16);
    has_exception = 228 () -> u8;
}

/// Something of Java's, for as long as one is in [`with`].
#[derive(Clone, Copy)]
pub struct Object<'a>(NonNull<c_void>, PhantomData<&'a ()>);
impl Object<'_> {
    /// Only for whoever hands it on to a function of the system's.
    pub fn as_ptr(self) -> *mut c_void {
        self.0.as_ptr()
    }
}
/// What goes to a method and what comes from it.
#[derive(Clone, Copy)]
pub enum Value<'a> {
    Nothing,
    Truth(bool),
    Int(i32),
    Long(i64),
    Float(f32),
    /// (Java may say that it is none.)
    Object(Option<Object<'a>>),
}
impl<'a> Value<'a> {
    pub fn truth(self) -> bool {
        matches!(self, Self::Truth(true))
    }
    pub fn int(self) -> i32 {
        match self {
            Self::Int(int) => int,
            _ => 0,
        }
    }
    pub fn long(self) -> i64 {
        match self {
            Self::Long(long) => long,
            _ => 0,
        }
    }
    pub fn float(self) -> f32 {
        match self {
            Self::Float(float) => float,
            _ => 0.,
        }
    }
    pub fn object(self) -> Option<Object<'a>> {
        match self {
            Self::Object(object) => object,
            _ => None,
        }
    }
    fn argument(self) -> Argument {
        match self {
            Self::Nothing => Argument { long: 0 },
            Self::Truth(truth) => Argument {
                truth: truth.into(),
            },
            Self::Int(int) => Argument { int },
            Self::Long(long) => Argument { long },
            Self::Float(float) => Argument { float },
            Self::Object(object) => Argument {
                object: object.map_or(null_mut(), Object::as_ptr),
            },
        }
    }
}
macro_rules! from {
    ($($of:ty => $value:ident)*) => { $(
        impl From<$of> for Value<'_> {
            fn from(value: $of) -> Self {
                Self::$value(value)
            }
        }
    )* };
}
from! { bool => Truth i32 => Int i64 => Long f32 => Float }
impl<'a> From<Object<'a>> for Value<'a> {
    fn from(object: Object<'a>) -> Self {
        Self::Object(Some(object))
    }
}

/// From now on this is where Java is. On its main thread.
///
/// # Safety
/// The machine of this process, and a global reference to its activity.
pub unsafe fn begin(machine: *mut c_void, activity: *mut c_void) -> Result<()> {
    MACHINE.store(machine.cast(), Ordering::Release);
    ACTIVITY.store(activity, Ordering::Release);
    #[cfg(target_os = "android")]
    main_thread::listen()?;
    with(door::register)
}
/// Whether there is anything to ask yet.
pub fn is_there() -> bool {
    !ACTIVITY.load(Ordering::Acquire).is_null()
}
/// Which Android this is (26 is Android 8).
pub fn sdk() -> i32 {
    static SDK: OnceLock<i32> = OnceLock::new();
    let ask = || with(|java| java.static_number("android/os/Build$VERSION.SDK_INT:I"));
    if let Some(sdk) = SDK.get() {
        return *sdk;
    }
    // (Asked before there is anybody to ask, it is not the answer for ever.)
    ask().map_or(0, |sdk| *SDK.get_or_init(|| sdk))
}

/// A thread of ours has to say good-bye before it ends.
struct Guest;
impl Drop for Guest {
    fn drop(&mut self) {
        let machine = MACHINE.load(Ordering::Acquire);
        // SAFETY: `DetachCurrentThread`, on a thread that was attached.
        unsafe {
            let leave = std::mem::transmute::<
                *const c_void,
                unsafe extern "system" fn(*mut Machine) -> i32,
            >((*(*machine).0)[5]);
            leave(machine);
        }
    }
}
/// This thread's table.
fn table() -> Result<*mut Table> {
    thread_local! {
        static GUEST: std::cell::OnceCell<Guest> = const { std::cell::OnceCell::new() };
    }
    /// `JNI_VERSION_1_6`
    const VERSION: c_int = 0x0001_0006;
    let machine = NonNull::new(MACHINE.load(Ordering::Acquire));
    let machine = machine.context("there is no Java here")?.as_ptr();
    let mut table: *mut Table = null_mut();
    // SAFETY: `GetEnv`, and `AttachCurrentThread` with no wishes, of the process's own machine.
    unsafe {
        let functions = &*(*machine).0;
        let here = std::mem::transmute::<
            *const c_void,
            unsafe extern "system" fn(*mut Machine, *mut *mut Table, c_int) -> i32,
        >(functions[6]);
        if here(machine, &mut table, VERSION) == 0 && !table.is_null() {
            return Ok(table);
        }
        let come = std::mem::transmute::<
            *const c_void,
            unsafe extern "system" fn(*mut Machine, *mut *mut Table, *const c_void) -> i32,
        >(functions[4]);
        if come(machine, &mut table, null()) != 0 || table.is_null() {
            crate::bail!("Java does not let this thread in");
        }
    }
    GUEST.with(|guest| {
        guest.get_or_init(|| Guest);
    });
    Ok(table)
}

/// Asks Java for something, from any thread. What it says no to is an error, and nothing more.
pub fn with<T>(ask: impl for<'a> FnOnce(Java<'a>) -> Result<T>) -> Result<T> {
    let table = table()?;
    // SAFETY: this thread's own table; all that is made in here goes with the frame.
    unsafe {
        if (*table).push_frame(32) != 0 {
            (*table).exception_clear();
            crate::bail!("Java has no room");
        }
        let java = Java(table, PhantomData);
        // (The frame goes, whatever happens.)
        struct Frame(*mut Table);
        impl Drop for Frame {
            fn drop(&mut self) {
                // SAFETY: the frame that was pushed above.
                unsafe {
                    if (*self.0).has_exception() != 0 {
                        (*self.0).exception_clear();
                    }
                    (*self.0).pop_frame(null_mut());
                }
            }
        }
        let _frame = Frame(table);
        ask(java)
    }
}
/// For whom Java calls something of ours: what is asked and handed over is there for as long as the call takes.
/// Nothing that goes wrong in it goes back to Java, which could not do anything about it either: it gets `or`.
///
/// # Safety
/// `table` is what came with the call, and `'a` no longer than that.
pub unsafe fn called<'a, T>(
    table: *mut c_void,
    or: T,
    answer: impl FnOnce(Java<'a>) -> Result<T>,
) -> T {
    let java = Java(table.cast(), PhantomData);
    let answer = std::panic::AssertUnwindSafe(|| answer(java));
    // (Whoever falls over has said why.)
    let said = std::panic::catch_unwind(answer).unwrap_or_else(|_| Err(crate::error!("")));
    // SAFETY: plain calls on this thread's table.
    unsafe {
        if java.table().has_exception() != 0 {
            java.table().exception_clear();
        }
    }
    said.unwrap_or_else(|why| {
        let why = format!("{why:#}");
        if !why.is_empty() {
            eprintln!("What Java called: {why}");
        }
        or
    })
}
/// What came with a call, if it is something.
///
/// # Safety
/// What came with a call, and `'a` no longer than that.
pub unsafe fn came<'a>(object: *mut c_void) -> Option<Object<'a>> {
    NonNull::new(object).map(|object| Object(object, PhantomData))
}

/// What is known of a name once it has been looked for: its class (kept for ever), and the method or the field.
#[derive(Clone, Copy)]
struct Known {
    class: NonNull<c_void>,
    part: Handle,
}
// SAFETY: a global reference and an identity, which are every thread's.
unsafe impl Send for Known {}

/// Java, for this thread, now.
///
/// Whatever is asked for is said in one line, as Java's own tools write it: the class, the name, and the kinds of what
/// goes to it and comes from it. Before it may stand the Android it came with, where that is a later one than Veylo
/// needs. `tools/do.sh android-names` holds every such line against the lists of the SDK, for each APK that is built.
#[derive(Clone, Copy)]
pub struct Java<'a>(*mut Table, PhantomData<&'a ()>);
impl<'a> Java<'a> {
    #[allow(clippy::mut_from_ref)]
    fn table(&self) -> &mut Table {
        // SAFETY: this thread's own, and nothing holds on to it.
        unsafe { &mut *self.0 }
    }
    /// What Java said no to is told by the name of its complaint.
    fn check(&self, doing: &str) -> Result<()> {
        let table = self.table();
        // SAFETY: plain calls; the complaint is put away before anything else is asked.
        unsafe {
            if table.has_exception() == 0 {
                return Ok(());
            }
            let exception = table.exception();
            table.exception_clear();
            let class = table.class_of(exception);
            let about = table.class_of(class);
            let name = table.method(about, c"getName".as_ptr(), c"()Ljava/lang/String;".as_ptr());
            let said = match name.is_null() {
                true => null_mut(),
                false => table.call_object(class, name, null()),
            };
            table.exception_clear();
            let said = NonNull::new(said).map(|said| self.read(Object(said, PhantomData)));
            let said = said.unwrap_or_else(|| "no".into());
            Err(crate::error!("Java: {doing}: {said}"))
        }
    }
    fn object(&self, found: Handle) -> Option<Object<'a>> {
        NonNull::new(found).map(|found| Object(found, PhantomData))
    }

    /// The activity.
    pub fn activity(&self) -> Result<Object<'a>> {
        // SAFETY: a global reference, or none.
        let activity = unsafe { self.table().new_local(ACTIVITY.load(Ordering::Acquire)) };
        self.object(activity).context("there is no activity")
    }
    /// A class of the system's, `android/net/Uri`, or of the app's: only the activity knows where those are.
    pub fn class(&self, name: &str) -> Result<Object<'a>> {
        // (Since when it is there is for whoever looks the name up: `tools/do.sh android-names`.)
        let name = name.split_once(' ').map_or(name, |(_, name)| name);
        if name.starts_with(OURS) {
            let loader = "android/content/Context.getClassLoader()Ljava/lang/ClassLoader;";
            let loader = self.call(self.activity()?, loader, &[])?.object();
            let load = "java/lang/ClassLoader.loadClass(Ljava/lang/String;)Ljava/lang/Class;";
            let name = self.text(&name.replace('/', "."))?.into();
            let class = self.call(loader.context("no classes")?, load, &[name])?;
            return class.object().context("no such class");
        }
        // SAFETY: a name that ends as it should.
        let class = unsafe { self.table().find_class(names::c(name).as_ptr()) };
        self.check(name)?;
        self.object(class).context("no such class")
    }
    /// What a line means here. It is looked for once.
    fn known(&self, line: &'static str, kind: Part) -> Result<(Name, Known)> {
        static KNOWN: Mutex<Option<HashMap<&'static str, Known>>> = Mutex::new(None);
        let name = names::parse(line).context("not a name of Java's")?;
        let known = || KNOWN.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(known) = known().as_ref().and_then(|all| all.get(line)) {
            return Ok((name, *known));
        }
        crate::ensure!(
            name.since == 0 || name.since <= sdk(),
            "{line}: not on this Android"
        );
        let class = self.class(name.class)?;
        let table = self.table();
        let (called, kinds) = (names::c(name.name), names::c(name.kinds));
        let (class, called, kinds) = (class.as_ptr(), called.as_ptr(), kinds.as_ptr());
        // SAFETY: a class, and names that end as they should.
        let part = unsafe {
            match kind {
                Part::Method => table.method(class, called, kinds),
                Part::Static => table.static_method(class, called, kinds),
                Part::Field => table.field(class, called, kinds),
                Part::StaticField => table.static_field(class, called, kinds),
            }
        };
        self.check(line)?;
        // SAFETY: a class that is there.
        let class = NonNull::new(unsafe { table.new_global(class) }).context("Java has no room")?;
        let one = Known { class, part };
        known().get_or_insert_default().insert(line, one);
        Ok((name, one))
    }
    /// The same for something that is asked of an object, which has to be one of that class.
    fn known_of(
        &self,
        object: Object<'_>,
        line: &'static str,
        kind: Part,
    ) -> Result<(Name, Known)> {
        let (name, known) = self.known(line, kind)?;
        // SAFETY: an object and a class.
        let is_one = unsafe {
            self.table()
                .is_one_of(object.as_ptr(), known.class.as_ptr())
        };
        crate::ensure!(is_one != 0, "{line}: of something else");
        Ok((name, known))
    }

    /// One of the system's services, `clipboard`.
    pub fn service(&self, name: &str) -> Result<Object<'a>> {
        let get = "android/content/Context.getSystemService(Ljava/lang/String;)Ljava/lang/Object;";
        let name = self.text(name)?.into();
        let service = self.call(self.activity()?, get, &[name])?;
        service.object().context("no such service")
    }

    /// Calls a method.
    pub fn call(
        &self,
        object: Object<'_>,
        line: &'static str,
        with: &[Value<'_>],
    ) -> Result<Value<'a>> {
        let (name, Known { part, .. }) = self.known_of(object, line, Part::Method)?;
        let with = arguments(name.kinds, with)?;
        let (object, with, table) = (object.as_ptr(), with.as_ptr(), self.table());
        // SAFETY: a method of the object's class that takes these kinds of things, which are there; and what comes from
        // it is of the kind that is asked for.
        let value = unsafe {
            match comes_from(name.kinds) {
                b'V' => {
                    table.call_nothing(object, part, with);
                    Value::Nothing
                }
                b'Z' => Value::Truth(table.call_truth(object, part, with) != 0),
                b'I' => Value::Int(table.call_int(object, part, with)),
                b'J' => Value::Long(table.call_long(object, part, with)),
                b'F' => Value::Float(table.call_float(object, part, with)),
                _ => Value::Object(self.object(table.call_object(object, part, with))),
            }
        };
        self.check(line)?;
        Ok(value)
    }
    /// Calls the method of the class the line names, though the object's own class has another one in its place: what
    /// `super.` is to Java.
    pub fn call_parent(
        &self,
        object: Object<'_>,
        line: &'static str,
        with: &[Value<'_>],
    ) -> Result<Value<'a>> {
        let (name, Known { part, class }) = self.known_of(object, line, Part::Method)?;
        let with = arguments(name.kinds, with)?;
        let (object, class) = (object.as_ptr(), class.as_ptr());
        let (with, table) = (with.as_ptr(), self.table());
        // SAFETY: as in `call`.
        let value = unsafe {
            match comes_from(name.kinds) {
                b'V' => {
                    table.call_parent_nothing(object, class, part, with);
                    Value::Nothing
                }
                b'Z' => Value::Truth(table.call_parent_truth(object, class, part, with) != 0),
                _ => crate::bail!("{line}: of a kind nobody asked for yet"),
            }
        };
        self.check(line)?;
        Ok(value)
    }
    /// Calls a method of a class itself.
    pub fn call_static(&self, line: &'static str, with: &[Value<'_>]) -> Result<Value<'a>> {
        let (name, Known { part, class }) = self.known(line, Part::Static)?;
        let with = arguments(name.kinds, with)?;
        let (class, with, table) = (class.as_ptr(), with.as_ptr(), self.table());
        // SAFETY: as in `call`.
        let value = unsafe {
            match comes_from(name.kinds) {
                b'V' => {
                    table.call_static_nothing(class, part, with);
                    Value::Nothing
                }
                b'Z' => Value::Truth(table.call_static_truth(class, part, with) != 0),
                b'I' => Value::Int(table.call_static_int(class, part, with)),
                b'J' => Value::Long(table.call_static_long(class, part, with)),
                b'F' => Value::Float(table.call_static_float(class, part, with)),
                _ => Value::Object(self.object(table.call_static_object(class, part, with))),
            }
        };
        self.check(line)?;
        Ok(value)
    }
    /// Makes one of a class: `android/os/Bundle.<init>()V`.
    pub fn make(&self, line: &'static str, with: &[Value<'_>]) -> Result<Object<'a>> {
        let (name, Known { part, class }) = self.known(line, Part::Method)?;
        crate::ensure!(name.name == "<init>", "{line}: makes nothing");
        let with = arguments(name.kinds, with)?;
        // SAFETY: as in `call`.
        let made = unsafe { self.table().new_object(class.as_ptr(), part, with.as_ptr()) };
        self.check(line)?;
        self.object(made).context("Java made nothing")
    }
    /// For whoever has a function of the system's that wants it (`JNIEnv*`).
    pub fn as_ptr(&self) -> *mut c_void {
        self.0.cast()
    }
    /// Something that is part of something else.
    pub fn part(&self, object: Object<'_>, line: &'static str) -> Result<Option<Object<'a>>> {
        let (name, Known { part, .. }) = self.known_of(object, line, Part::Field)?;
        crate::ensure!(name.kinds.starts_with(['L', '[']), "{line}: a number");
        // SAFETY: a field of its class that is an object.
        Ok(self.object(unsafe { self.table().get_object(object.as_ptr(), part) }))
    }
    /// A number that is part of something: `android/graphics/Insets.top:I`.
    pub fn number(&self, object: Object<'_>, line: &'static str) -> Result<i32> {
        let (name, Known { part, .. }) = self.known_of(object, line, Part::Field)?;
        crate::ensure!(name.kinds == "I", "{line}: not such a number");
        // SAFETY: a field of its class that is a number.
        Ok(unsafe { self.table().get_int(object.as_ptr(), part) })
    }
    pub fn set_number(&self, object: Object<'_>, line: &'static str, to: i32) -> Result<()> {
        let (name, Known { part, .. }) = self.known_of(object, line, Part::Field)?;
        crate::ensure!(name.kinds == "I", "{line}: not such a number");
        // SAFETY: as above.
        unsafe { self.table().set_int(object.as_ptr(), part, to) };
        Ok(())
    }
    pub fn long_number(&self, object: Object<'_>, line: &'static str) -> Result<i64> {
        let (name, Known { part, .. }) = self.known_of(object, line, Part::Field)?;
        crate::ensure!(name.kinds == "J", "{line}: not such a number");
        // SAFETY: as above.
        Ok(unsafe { self.table().get_long(object.as_ptr(), part) })
    }
    /// A number of a class itself.
    pub fn static_number(&self, line: &'static str) -> Result<i32> {
        let (name, Known { part, class }) = self.known(line, Part::StaticField)?;
        crate::ensure!(name.kinds == "I", "{line}: not such a number");
        // SAFETY: as above.
        Ok(unsafe { self.table().get_static_int(class.as_ptr(), part) })
    }
    pub fn is_same(&self, one: Object<'_>, other: Object<'_>) -> bool {
        // SAFETY: two that are there.
        unsafe { self.table().is_same(one.as_ptr(), other.as_ptr()) != 0 }
    }

    pub fn text(&self, text: &str) -> Result<Object<'a>> {
        let letters: Vec<u16> = text.encode_utf16().collect();
        let long = long(&letters)?;
        // SAFETY: as many letters as it says.
        let text = unsafe { self.table().new_text(letters.as_ptr(), long) };
        self.check("a text")?;
        self.object(text).context("Java has no room for a text")
    }
    /// The letters of a text of Java's, as Java counts them.
    pub fn letters(&self, text: Object<'_>) -> Vec<u16> {
        let table = self.table();
        // SAFETY: a text, and room for as many letters as it has.
        unsafe {
            let long = table.text_long(text.as_ptr()).max(0);
            let mut letters = vec![0_u16; long as usize];
            table.read_text(text.as_ptr(), 0, long, letters.as_mut_ptr());
            letters
        }
    }
    /// What a text of Java's says.
    pub fn read(&self, text: Object<'_>) -> String {
        String::from_utf16_lossy(&self.letters(text))
    }
    /// What a method that gives a text said.
    pub fn read_value(&self, value: Value<'_>) -> Option<String> {
        value.object().map(|text| self.read(text))
    }
    /// A `byte[]`.
    pub fn bytes(&self, bytes: &[u8]) -> Result<Object<'a>> {
        let long = long(bytes)?;
        let table = self.table();
        // SAFETY: as many bytes as it says.
        let made = unsafe {
            let made = table.new_bytes(long);
            if !made.is_null() {
                table.set_bytes(made, 0, long, bytes.as_ptr());
            }
            made
        };
        self.check("bytes")?;
        self.object(made).context("Java has no room for bytes")
    }
    /// An `int[]` with room for so many.
    pub fn new_numbers(&self, many: i32) -> Result<Object<'a>> {
        // SAFETY: a plain call.
        let made = unsafe { self.table().new_ints(many) };
        self.check("numbers")?;
        self.object(made).context("Java has no room for numbers")
    }
    /// What is in an `int[]`.
    pub fn numbers(&self, numbers: Object<'_>) -> Vec<i32> {
        let table = self.table();
        // SAFETY: such a list, and room for as many as it has.
        unsafe {
            let long = table.list_long(numbers.as_ptr()).max(0);
            let mut all = vec![0; long as usize];
            table.get_ints(numbers.as_ptr(), 0, long, all.as_mut_ptr());
            all
        }
    }
    /// An `Object[]` of a class, with these in it.
    pub fn list(&self, class: &str, of: &[Object<'_>]) -> Result<Object<'a>> {
        let class = self.class(class)?;
        let table = self.table();
        // SAFETY: a class, and as many as there is room for.
        let made = unsafe {
            let made = table.new_list(long(of)?, class.as_ptr(), null_mut());
            self.check("a list")?;
            for (at, one) in of.iter().enumerate() {
                table.set_in_list(made, at as i32, one.as_ptr());
            }
            made
        };
        self.check("a list")?;
        self.object(made).context("Java has no room for a list")
    }
    /// How many an `Object[]` has.
    pub fn many(&self, list: Object<'_>) -> i32 {
        // SAFETY: a list.
        unsafe { self.table().list_long(list.as_ptr()) }
    }
    /// One of an `Object[]`.
    pub fn one_of(&self, list: Object<'_>, at: i32) -> Result<Option<Object<'a>>> {
        // SAFETY: a list; Java says no where it is too short.
        let one = unsafe { self.table().get_of_list(list.as_ptr(), at) };
        self.check("one of a list")?;
        Ok(self.object(one))
    }
    /// From now on these are the `native` methods of a class: their names, what goes to them and comes from them, and
    /// the functions.
    ///
    /// # Safety
    /// Each function takes the table of its thread, the class or the object, and what its kinds say; it gives back what
    /// they say.
    pub unsafe fn register(
        &self,
        class: &str,
        methods: &[(&CStr, &CStr, *const c_void)],
    ) -> Result<()> {
        let class = self.class(class)?;
        let methods = methods.iter().map(|(name, kinds, call)| Method {
            name: name.as_ptr(),
            kinds: kinds.as_ptr(),
            call: *call,
        });
        let methods: Vec<Method> = methods.collect();
        let many = methods.len() as i32;
        // SAFETY: the caller's, and names that end as they should.
        let done = unsafe {
            self.table()
                .register(class.as_ptr(), methods.as_ptr(), many)
        };
        self.check("native methods")?;
        crate::ensure!(done == 0, "Java does not take them");
        Ok(())
    }
}
/// Where the app's own classes are.
const OURS: &str = "dev/veylo/";
#[derive(Clone, Copy)]
enum Part {
    Method,
    Static,
    Field,
    StaticField,
}
fn long<T>(list: &[T]) -> Result<i32> {
    i32::try_from(list.len()).ok().context("too long for Java")
}
/// What comes from a method of these kinds.
fn comes_from(kinds: &str) -> u8 {
    let from = kinds.split_once(')').map(|(_, from)| from);
    from.and_then(|from| from.bytes().next()).unwrap_or(b'V')
}
/// What goes to it, if that is as much as its kinds say.
fn arguments(kinds: &str, with: &[Value<'_>]) -> Result<Vec<Argument>> {
    let mut kinds = kinds.bytes().skip(1);
    let mut values = with.iter();
    loop {
        let mut kind = kinds.next().unwrap_or(b')');
        let is_list = kind == b'[';
        while kind == b'[' {
            kind = kinds.next().unwrap_or(b')');
        }
        if kind == b')' {
            break;
        }
        if kind == b'L' {
            kinds.by_ref().find(|byte| *byte == b';');
        }
        let fits = match (values.next(), kind) {
            (Some(Value::Object(_)), kind) => is_list || kind == b'L',
            (Some(Value::Truth(_)), b'Z')
            | (Some(Value::Int(_)), b'I')
            | (Some(Value::Long(_)), b'J')
            | (Some(Value::Float(_)), b'F') => !is_list,
            _ => false,
        };
        crate::ensure!(fits, "not what Java is to be given");
    }
    crate::ensure!(values.next().is_none(), "more than Java is to be given");
    Ok(with.iter().map(|value| value.argument()).collect())
}

/// Something of Java's that is kept, from one time to the next.
#[derive(Debug)]
pub struct Global(NonNull<c_void>);
// SAFETY: a global reference is every thread's.
unsafe impl Send for Global {}
// SAFETY: as above.
unsafe impl Sync for Global {}
impl Global {
    pub fn new(java: Java<'_>, object: Object<'_>) -> Result<Self> {
        // SAFETY: an object that is there.
        let kept = unsafe { java.table().new_global(object.as_ptr()) };
        NonNull::new(kept).map(Self).context("Java has no room")
    }
    pub fn get<'a>(&self, java: Java<'a>) -> Result<Object<'a>> {
        // SAFETY: a global reference.
        let object = unsafe { java.table().new_local(self.0.as_ptr()) };
        java.object(object).context("Java has no room")
    }
}
impl Drop for Global {
    fn drop(&mut self) {
        if let Ok(table) = table() {
            // SAFETY: its own reference, once.
            unsafe { (*table).drop_global(self.0.as_ptr()) };
        }
    }
}

#[cfg(test)]
mod tests;
