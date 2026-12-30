//! Windows' objects (COM): each begins with a table of functions, and whoever holds one says when they are done with
//! it.

use std::ffi::c_void;
use std::fmt;
use std::ptr::NonNull;

/// The name of a kind of object, or of what makes it.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Guid(u32, u16, u16, [u8; 8]);
impl Guid {
    /// As it is written, without its dashes.
    pub const fn new(id: u128) -> Self {
        Self(
            (id >> 96) as u32,
            (id >> 80) as u16,
            (id >> 64) as u16,
            (id as u64).to_be_bytes(),
        )
    }
}
/// The kind that every object is.
pub const UNKNOWN: Guid = Guid::new(0x00000000_0000_0000_c000_000000000046);

/// What the table of every object begins with.
#[repr(C)]
pub struct Unknown {
    pub query: unsafe extern "system" fn(*mut c_void, *const Guid, *mut *mut c_void) -> i32,
    pub add: unsafe extern "system" fn(*mut c_void) -> u32,
    pub release: unsafe extern "system" fn(*mut c_void) -> u32,
}

/// A kind of object.
///
/// # Safety
/// `Table` is `repr(C)`, begins with an [`Unknown`], and has the functions of the kind with this name in their order.
pub unsafe trait Kind {
    const ID: Guid;
    type Table;
}

/// An object, given back when this goes.
pub struct Held<K: Kind>(NonNull<*const K::Table>);
impl<K: Kind> Held<K> {
    /// What a function says that makes one: whether it could, and where it is.
    ///
    /// # Safety
    /// Where `said` is no error, `made` is an object of this kind, and it is ours.
    pub unsafe fn made(said: i32, made: *mut c_void) -> Result<Self, Failed> {
        check(said)?;
        NonNull::new(made.cast()).map(Self).ok_or(Failed(POINTER))
    }
    /// Its functions, each of which wants [`Self::raw`] first.
    pub fn table(&self) -> &K::Table {
        // SAFETY: it is there as long as it is held, and begins with where its table is.
        unsafe { &**self.0.as_ptr() }
    }
    pub fn raw(&self) -> *mut c_void {
        self.0.as_ptr().cast()
    }
}
impl<K: Kind> Drop for Held<K> {
    fn drop(&mut self) {
        // SAFETY: every table begins with these three, and this one was not given back yet.
        unsafe {
            let table = *self.0.as_ptr().cast::<*const Unknown>();
            ((*table).release)(self.raw());
        }
    }
}

/// A call that did not do what it was asked for, by its number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failed(pub i32);
impl fmt::Display for Failed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#010x}", self.0)
    }
}
impl std::error::Error for Failed {}
/// "This is no place for an answer."
const POINTER: i32 = 0x8000_4003_u32 as i32;
/// Whether it could.
pub fn check(said: i32) -> Result<(), Failed> {
    if said < 0 {
        Err(Failed(said))
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_laid_out_as_the_system_has_it() {
        let id = Guid::new(0x1cb9ad4c_dbfa_4c32_b178_c2f568a703b2);
        assert_eq!(
            id,
            Guid(
                0x1cb9_ad4c,
                0xdbfa,
                0x4c32,
                [0xb1, 0x78, 0xc2, 0xf5, 0x68, 0xa7, 0x03, 0xb2]
            )
        );
        assert_eq!(size_of::<Guid>(), 16);
        assert_eq!(Failed(0x8889_0004_u32 as i32).to_string(), "0x88890004");
    }
}
