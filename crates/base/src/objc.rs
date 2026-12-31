//! The Mac's objects (Objective-C): each is sent messages by their names.

use std::ffi::{c_char, c_void, CStr};
use std::fmt;

/// An object, or none: whoever sends a message to none gets nothing for an answer.
pub type Id = *mut c_void;
/// The name of a message.
pub type Sel = *mut c_void;
/// Any function, as the runtime takes it.
pub type Body = unsafe extern "C" fn();

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: *const c_char) -> Id;
    fn objc_getProtocol(name: *const c_char) -> Id;
    fn sel_registerName(name: *const c_char) -> Sel;
    fn objc_msgSend();
    fn objc_msgSendSuper();
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(pool: *mut c_void);
    fn objc_retain(object: Id) -> Id;
    fn objc_release(object: Id);
    fn objc_allocateClassPair(parent: Id, name: *const c_char, extra: usize) -> Id;
    fn class_addMethod(class: Id, name: Sel, body: Body, kinds: *const c_char) -> i8;
    fn class_addIvar(
        class: Id,
        name: *const c_char,
        size: usize,
        alignment: u8,
        kind: *const c_char,
    ) -> i8;
    fn class_addProtocol(class: Id, protocol: Id) -> i8;
    fn objc_registerClassPair(class: Id);
    fn object_setInstanceVariable(
        object: Id,
        name: *const c_char,
        value: *mut c_void,
    ) -> *mut c_void;
    fn object_getInstanceVariable(
        object: Id,
        name: *const c_char,
        value: *mut *mut c_void,
    ) -> *mut c_void;
}
// (The kinds of texts and lists are Foundation's.)
#[link(name = "Foundation", kind = "framework")]
unsafe extern "C" {}

/// What `msg!` sends with, and what it sends to the class above.
#[doc(hidden)]
pub const SEND: Body = objc_msgSend;
#[doc(hidden)]
pub const SEND_ABOVE: Body = objc_msgSendSuper;
/// `struct objc_super`
#[doc(hidden)]
#[repr(C)]
pub struct Above {
    pub object: Id,
    pub class: Id,
}

/// Sends a message: what it answers, to whom, its name, and what goes with it, each with its kind.
///
/// `msg!(f64, window, c"backingScaleFactor")`; `msg!((), view, c"setWantsLayer:", i8: 1)`
///
/// Unsafe: the object has to know such a message, with these kinds. (A structure of more than two registers is
/// answered in another way on Intel's Macs, which Veylo is not made for.)
#[macro_export]
macro_rules! msg {
    ($answer:ty, $to:expr, $name:literal $(, $kind:ty : $with:expr)* $(,)?) => {{
        let send = ::std::mem::transmute::<
            $crate::objc::Body,
            unsafe extern "C" fn($crate::objc::Id, $crate::objc::Sel $(, $kind)*) -> $answer,
        >($crate::objc::SEND);
        static NAME: $crate::objc::Name = $crate::objc::Name::new($name);
        send($to, NAME.get() $(, $with)*)
    }};
}
/// The same to what an object of our own would be without us: the class above the one of this name.
#[macro_export]
macro_rules! msg_above {
    ($answer:ty, $to:expr, $class:expr, $name:literal $(, $kind:ty : $with:expr)* $(,)?) => {{
        let send = ::std::mem::transmute::<
            $crate::objc::Body,
            unsafe extern "C" fn(*const $crate::objc::Above, $crate::objc::Sel $(, $kind)*) -> $answer,
        >($crate::objc::SEND_ABOVE);
        static NAME: $crate::objc::Name = $crate::objc::Name::new($name);
        let above = $crate::objc::Above { object: $to, class: $class };
        send(&above, NAME.get() $(, $with)*)
    }};
}

/// The name of a message, looked up once.
pub struct Name(&'static CStr, std::sync::atomic::AtomicPtr<c_void>);
impl Name {
    pub const fn new(name: &'static CStr) -> Self {
        Self(
            name,
            std::sync::atomic::AtomicPtr::new(std::ptr::null_mut()),
        )
    }
    pub fn get(&self) -> Sel {
        use std::sync::atomic::Ordering::Relaxed;
        let known = self.1.load(Relaxed);
        if !known.is_null() {
            return known;
        }
        let name = sel(self.0);
        self.1.store(name, Relaxed);
        name
    }
}
pub fn sel(name: &CStr) -> Sel {
    // SAFETY: a name that ends as it should.
    unsafe { sel_registerName(name.as_ptr()) }
}
/// A class by its name (none, if there is no such class here).
pub fn class(name: &CStr) -> Id {
    // SAFETY: as above.
    unsafe { objc_getClass(name.as_ptr()) }
}

/// An object that is held, and let go of when this goes.
pub struct Held(Id);
// SAFETY: only the holding of it may be done from anywhere; what it is asked is its user's to see to.
unsafe impl Send for Held {}
impl Held {
    /// One that is ours already: from `alloc`, `new`, `copy` or a function that says so.
    ///
    /// # Safety
    /// It is one of those, or none.
    pub unsafe fn ours(object: Id) -> Option<Self> {
        (!object.is_null()).then_some(Self(object))
    }
    /// One that somebody else holds.
    ///
    /// # Safety
    /// It is an object, or none.
    pub unsafe fn new(object: Id) -> Option<Self> {
        // SAFETY: the caller's.
        unsafe { Self::ours(objc_retain(object)) }
    }
    pub fn id(&self) -> Id {
        self.0
    }
}
impl Clone for Held {
    fn clone(&self) -> Self {
        // SAFETY: it is held.
        Self(unsafe { objc_retain(self.0) })
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: it was held once by this.
        unsafe { objc_release(self.0) };
    }
}
impl fmt::Debug for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:p}", self.0)
    }
}

/// What nobody holds any more goes when this goes: around whatever is done without an event of the system's.
pub struct Pool(*mut c_void);
impl Pool {
    #[expect(clippy::new_without_default, reason = "it does something")]
    pub fn new() -> Self {
        // SAFETY: a plain call; each goes before the one around it, as they are on one thread's stack.
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        // SAFETY: the one that was made here.
        unsafe { objc_autoreleasePoolPop(self.0) };
    }
}

/// A text as the Mac has it. (Nobody holds it: it goes with the [`Pool`].)
pub fn text(text: &str) -> Id {
    /// `NSUTF8StringEncoding`
    const UTF8: usize = 4;
    // SAFETY: as many bytes as it is said there are, which are copied.
    unsafe {
        let made = crate::msg!(Id, class(c"NSString"), c"alloc");
        let made = crate::msg!(
            Id, made, c"initWithBytes:length:encoding:",
            *const u8: text.as_ptr(), usize: text.len(), usize: UTF8,
        );
        crate::msg!(Id, made, c"autorelease")
    }
}
/// What a text says (nothing, if it is none).
///
/// # Safety
/// It is an `NSString`, or none.
pub unsafe fn read(text: Id) -> Option<String> {
    // SAFETY: the caller's; the bytes stay for as long as the text, and are copied.
    unsafe {
        let bytes = crate::msg!(*const c_char, text, c"UTF8String");
        (!bytes.is_null()).then(|| CStr::from_ptr(bytes).to_string_lossy().into_owned())
    }
}

/// A class of our own, until it is given to the runtime.
pub struct Making(Id);
/// The variable of its objects that says where what is ours lies.
const OURS: &CStr = c"veylo";
impl Making {
    /// None: there is one of this name already.
    pub fn new(name: &CStr, above: &CStr) -> Option<Self> {
        // SAFETY: names that end as they should; the variable is a pointer (its alignment is told as a power of two).
        unsafe {
            let made = objc_allocateClassPair(class(above), name.as_ptr(), 0);
            if made.is_null() {
                return None;
            }
            let size = size_of::<*mut c_void>();
            class_addIvar(
                made,
                OURS.as_ptr(),
                size,
                size.trailing_zeros() as u8,
                c"^v".as_ptr(),
            );
            Some(Self(made))
        }
    }
    /// # Safety
    /// The function takes an object, a name and what the kinds say, and answers with what they say.
    pub unsafe fn hears(self, name: &CStr, kinds: &CStr, body: Body) -> Self {
        // SAFETY: the caller's.
        unsafe { class_addMethod(self.0, sel(name), body, kinds.as_ptr()) };
        self
    }
    pub fn is_a(self, protocol: &CStr) -> Self {
        // SAFETY: a name that ends as it should. (One that is not known here is left out.)
        unsafe {
            let protocol = objc_getProtocol(protocol.as_ptr());
            if !protocol.is_null() {
                class_addProtocol(self.0, protocol);
            }
        }
        self
    }
    pub fn done(self) -> Id {
        // SAFETY: made here, and not given to the runtime yet.
        unsafe { objc_registerClassPair(self.0) };
        self.0
    }
}
/// Tells an object of a class of ours where what is ours lies.
///
/// # Safety
/// It is of such a class, and there it lies for as long as the object is asked for it.
pub unsafe fn set_ours<T>(object: Id, ours: *const T) {
    // SAFETY: the caller's.
    unsafe { object_setInstanceVariable(object, OURS.as_ptr(), ours.cast_mut().cast()) };
}
/// Where that is.
///
/// # Safety
/// It is of such a class, and what was told it is a `T`, or nothing.
pub unsafe fn ours<'a, T>(object: Id) -> Option<&'a T> {
    let mut ours = std::ptr::null_mut();
    // SAFETY: the caller's.
    unsafe {
        object_getInstanceVariable(object, OURS.as_ptr(), &mut ours);
        ours.cast::<T>().as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_goes_there_and_back() {
        let _pool = Pool::new();
        // SAFETY: a text.
        let back = |said: &str| unsafe { read(text(said)) };
        assert_eq!(back("città 😀").as_deref(), Some("città 😀"));
        assert_eq!(back("").as_deref(), Some(""));
        // SAFETY: none.
        assert_eq!(unsafe { read(std::ptr::null_mut()) }, None);
        assert!(class(c"VeyloHasNoSuchClass").is_null());
    }

    #[test]
    fn an_object_of_our_own_hears_and_knows_what_is_ours() {
        unsafe extern "C" fn add(this: Id, _: Sel, more: isize) -> isize {
            // SAFETY: what was told it below.
            unsafe { ours::<isize>(this) }.map_or(-1, |ours| ours + more)
        }
        unsafe extern "C" fn hash(this: Id, _: Sel) -> usize {
            // SAFETY: every object has one.
            unsafe { crate::msg_above!(usize, this, class(c"NSObject"), c"hash") }.min(1)
        }
        let _pool = Pool::new();
        let own = 40_isize;
        // SAFETY: functions with these kinds; the number outlives the object.
        unsafe {
            let add: unsafe extern "C" fn(Id, Sel, isize) -> isize = add;
            let hash: unsafe extern "C" fn(Id, Sel) -> usize = hash;
            let made = Making::new(c"VeyloTestObject", c"NSObject").unwrap();
            let made = made
                .hears(
                    c"add:",
                    c"q@:q",
                    std::mem::transmute::<unsafe extern "C" fn(Id, Sel, isize) -> isize, Body>(add),
                )
                .hears(
                    c"hash",
                    c"Q@:",
                    std::mem::transmute::<unsafe extern "C" fn(Id, Sel) -> usize, Body>(hash),
                )
                .done();
            assert!(Making::new(c"VeyloTestObject", c"NSObject").is_none());
            let object = Held::ours(crate::msg!(Id, made, c"new")).unwrap();
            assert_eq!(crate::msg!(isize, object.id(), c"add:", isize: 2), -1);
            set_ours(object.id(), &own);
            assert_eq!(crate::msg!(isize, object.id(), c"add:", isize: 2), 42);
            assert_eq!(crate::msg!(usize, object.id(), c"hash"), 1);
            let again = object.clone();
            assert!(crate::msg!(usize, again.id(), c"retainCount") >= 2);
        }
    }
}
