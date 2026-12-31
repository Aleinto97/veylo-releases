//! Java, as Android has it: what a program without any of its own asks of the system by it (`<jni.h>`).

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::marker::PhantomData;
use std::ptr::{null, null_mut, NonNull};
use std::sync::atomic::{AtomicPtr, Ordering};

use crate::error::{Context, Result};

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
    new_local = 25 (object: Handle) -> Handle;
    new_object = 30 (class: Handle, method: Handle, with: *const Argument) -> Handle;
    class_of = 31 (object: Handle) -> Handle;
    method = 33 (class: Handle, name: *const c_char, kinds: *const c_char) -> Handle;
    call_object = 36 (object: Handle, method: Handle, with: *const Argument) -> Handle;
    call_truth = 39 (object: Handle, method: Handle, with: *const Argument) -> u8;
    call_int = 51 (object: Handle, method: Handle, with: *const Argument) -> i32;
    call_long = 54 (object: Handle, method: Handle, with: *const Argument) -> i64;
    call_float = 57 (object: Handle, method: Handle, with: *const Argument) -> f32;
    call_nothing = 63 (object: Handle, method: Handle, with: *const Argument);
    field = 94 (class: Handle, name: *const c_char, kind: *const c_char) -> Handle;
    get_int = 100 (object: Handle, field: Handle) -> i32;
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
    new_bytes = 176 (long: i32) -> Handle;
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

/// From now on this is where Java is.
///
/// # Safety
/// The machine of this process, and a global reference to its activity.
pub unsafe fn begin(machine: *mut c_void, activity: *mut c_void) {
    MACHINE.store(machine.cast(), Ordering::Release);
    ACTIVITY.store(activity, Ordering::Release);
}
/// Whether there is anything to ask yet.
pub fn is_there() -> bool {
    !ACTIVITY.load(Ordering::Acquire).is_null()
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
/// For whom Java calls something of ours: what it hands over is there for as long as the call takes.
///
/// # Safety
/// `table` and `object` are what came with a call of Java's.
pub unsafe fn read_argument(table: *mut c_void, text: *mut c_void) -> String {
    let java = Java(table.cast(), PhantomData);
    let text = NonNull::new(text).map(|text| Object(text, PhantomData));
    text.map(|text| java.read(text)).unwrap_or_default()
}

/// Java, for this thread, now.
#[derive(Clone, Copy)]
pub struct Java<'a>(*mut Table, PhantomData<&'a ()>);
impl<'a> Java<'a> {
    #[allow(clippy::mut_from_ref)]
    fn table(&self) -> &mut Table {
        // SAFETY: this thread's own, and nothing holds on to it.
        unsafe { &mut *self.0 }
    }
    /// What Java said no to is told by the name of its complaint.
    fn check(&self, doing: &CStr) -> Result<()> {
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
            Err(crate::error!("Java: {}: {said}", doing.to_string_lossy()))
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
    /// A class of the system's, `android/net/Uri`.
    pub fn class(&self, name: &CStr) -> Result<Object<'a>> {
        // SAFETY: a name that ends as it should.
        let class = unsafe { self.table().find_class(name.as_ptr()) };
        self.check(name)?;
        self.object(class).context("no such class")
    }
    /// A class of the app's, `dev.veylo.nativeapp.VeyloFiles`: only the activity knows where these are.
    pub fn own_class(&self, name: &str) -> Result<Object<'a>> {
        let activity = self.activity()?;
        let kinds = c"()Ljava/lang/ClassLoader;";
        let loader = self.call(activity, c"getClassLoader", kinds, &[])?.object();
        let kinds = c"(Ljava/lang/String;)Ljava/lang/Class;";
        let name = self.text(name)?.into();
        let class = self.call(loader.context("no classes")?, c"loadClass", kinds, &[name])?;
        class.object().context("no such class")
    }
    /// One of the system's services, `clipboard`.
    pub fn service(&self, name: &str) -> Result<Object<'a>> {
        let kinds = c"(Ljava/lang/String;)Ljava/lang/Object;";
        let name = self.text(name)?.into();
        let service = self.call(self.activity()?, c"getSystemService", kinds, &[name])?;
        service.object().context("no such service")
    }

    /// Calls a method. `kinds`: what goes to it and what comes from it, as Java writes that.
    pub fn call(
        &self,
        object: Object<'_>,
        name: &CStr,
        kinds: &CStr,
        with: &[Value<'_>],
    ) -> Result<Value<'a>> {
        let table = self.table();
        // SAFETY: a method of this name that takes these kinds of things, which are there.
        let method = unsafe {
            let class = table.class_of(object.as_ptr());
            table.method(class, name.as_ptr(), kinds.as_ptr())
        };
        self.check(name)?;
        let with = arguments(kinds, with)?;
        let (object, with) = (object.as_ptr(), with.as_ptr());
        // SAFETY: as above, and what comes from it is of the kind that is asked for.
        let value = unsafe {
            match comes_from(kinds) {
                b'V' => {
                    table.call_nothing(object, method, with);
                    Value::Nothing
                }
                b'Z' => Value::Truth(table.call_truth(object, method, with) != 0),
                b'I' => Value::Int(table.call_int(object, method, with)),
                b'J' => Value::Long(table.call_long(object, method, with)),
                b'F' => Value::Float(table.call_float(object, method, with)),
                _ => Value::Object(self.object(table.call_object(object, method, with))),
            }
        };
        self.check(name)?;
        Ok(value)
    }
    /// The same, of a class itself.
    pub fn call_static(
        &self,
        class: Object<'_>,
        name: &CStr,
        kinds: &CStr,
        with: &[Value<'_>],
    ) -> Result<Value<'a>> {
        let table = self.table();
        // SAFETY: as in `call`.
        let method = unsafe { table.static_method(class.as_ptr(), name.as_ptr(), kinds.as_ptr()) };
        self.check(name)?;
        let with = arguments(kinds, with)?;
        let (class, with) = (class.as_ptr(), with.as_ptr());
        // SAFETY: as in `call`.
        let value = unsafe {
            match comes_from(kinds) {
                b'V' => {
                    table.call_static_nothing(class, method, with);
                    Value::Nothing
                }
                b'Z' => Value::Truth(table.call_static_truth(class, method, with) != 0),
                b'I' => Value::Int(table.call_static_int(class, method, with)),
                b'J' => Value::Long(table.call_static_long(class, method, with)),
                b'F' => Value::Float(table.call_static_float(class, method, with)),
                _ => Value::Object(self.object(table.call_static_object(class, method, with))),
            }
        };
        self.check(name)?;
        Ok(value)
    }
    /// Makes one of a class. `kinds`: what goes to it.
    pub fn make(&self, class: Object<'_>, kinds: &CStr, with: &[Value<'_>]) -> Result<Object<'a>> {
        let table = self.table();
        let name = c"<init>";
        // SAFETY: as in `call`.
        let method = unsafe { table.method(class.as_ptr(), name.as_ptr(), kinds.as_ptr()) };
        self.check(name)?;
        let with = arguments(kinds, with)?;
        // SAFETY: as in `call`.
        let made = unsafe { table.new_object(class.as_ptr(), method, with.as_ptr()) };
        self.check(name)?;
        self.object(made).context("Java made nothing")
    }
    /// A number that is part of something.
    pub fn number(&self, object: Object<'_>, name: &CStr) -> Result<i32> {
        let table = self.table();
        // SAFETY: a field of this name that is a number.
        let number = unsafe {
            let class = table.class_of(object.as_ptr());
            let field = table.field(class, name.as_ptr(), c"I".as_ptr());
            self.check(name)?;
            table.get_int(object.as_ptr(), field)
        };
        self.check(name)?;
        Ok(number)
    }
    /// A number of a class itself.
    pub fn static_number(&self, class: Object<'_>, name: &CStr) -> Result<i32> {
        let table = self.table();
        // SAFETY: as above.
        let number = unsafe {
            let field = table.static_field(class.as_ptr(), name.as_ptr(), c"I".as_ptr());
            self.check(name)?;
            table.get_static_int(class.as_ptr(), field)
        };
        self.check(name)?;
        Ok(number)
    }

    pub fn text(&self, text: &str) -> Result<Object<'a>> {
        let letters: Vec<u16> = text.encode_utf16().collect();
        let long = i32::try_from(letters.len())
            .ok()
            .context("too long for Java")?;
        // SAFETY: as many letters as it says.
        let text = unsafe { self.table().new_text(letters.as_ptr(), long) };
        self.check(c"a text")?;
        self.object(text).context("Java has no room for a text")
    }
    /// What a text of Java's says.
    pub fn read(&self, text: Object<'_>) -> String {
        let table = self.table();
        // SAFETY: a text, and room for as many letters as it has.
        unsafe {
            let long = table.text_long(text.as_ptr()).max(0);
            let mut letters = vec![0_u16; long as usize];
            table.read_text(text.as_ptr(), 0, long, letters.as_mut_ptr());
            String::from_utf16_lossy(&letters)
        }
    }
    /// What a method that gives a text said.
    pub fn read_value(&self, value: Value<'_>) -> Option<String> {
        value.object().map(|text| self.read(text))
    }
    pub fn bytes(&self, bytes: &[u8]) -> Result<Object<'a>> {
        let long = i32::try_from(bytes.len())
            .ok()
            .context("too long for Java")?;
        let table = self.table();
        // SAFETY: as many bytes as it says.
        let made = unsafe {
            let made = table.new_bytes(long);
            if !made.is_null() {
                table.set_bytes(made, 0, long, bytes.as_ptr());
            }
            made
        };
        self.check(c"bytes")?;
        self.object(made).context("Java has no room for bytes")
    }
    /// From now on these are the `native` methods of a class: their names, what goes to them and comes from them, and
    /// the functions.
    ///
    /// # Safety
    /// Each function takes the table of its thread, the class or the object, and what its kinds say; it gives back what
    /// they say.
    pub unsafe fn register(
        &self,
        class: Object<'_>,
        methods: &[(&CStr, &CStr, *const c_void)],
    ) -> Result<()> {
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
        self.check(c"native methods")?;
        crate::ensure!(done == 0, "Java does not take them");
        Ok(())
    }
}
/// What comes from a method of these kinds.
fn comes_from(kinds: &CStr) -> u8 {
    let kinds = kinds.to_bytes();
    let end = kinds.iter().position(|byte| *byte == b')');
    end.and_then(|end| kinds.get(end + 1))
        .copied()
        .unwrap_or(b'V')
}
/// What goes to it, if that is as much as its kinds say.
fn arguments(kinds: &CStr, with: &[Value<'_>]) -> Result<Vec<Argument>> {
    let mut kinds = kinds.to_bytes().iter().copied().skip(1);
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

/// A text of Java's own that is kept (`Global`), from one time to the next.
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

/// Names that end as Java wants them.
pub fn name(text: &str) -> CString {
    CString::new(text).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_goes_to_a_method_is_what_it_takes() {
        let kinds = c"(Landroid/app/Activity;Ljava/lang/String;JZF[B)V";
        let fits = [
            Value::Object(None),
            Value::Object(None),
            7_i64.into(),
            true.into(),
            1_f32.into(),
            Value::Object(None),
        ];
        assert!(arguments(kinds, &fits).is_ok_and(|all| all.len() == 6));
        assert!(arguments(kinds, &fits[..5]).is_err());
        assert!(arguments(c"(I)I", &[7_i64.into()]).is_err());
        assert!(arguments(c"()V", &[]).is_ok() && arguments(c"()V", &[1.into()]).is_err());
        assert_eq!(
            (comes_from(kinds), comes_from(c"()[B"), comes_from(c"(I)J")),
            (b'V', b'[', b'J')
        );
    }
}
