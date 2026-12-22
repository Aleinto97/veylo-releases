//! A value that knows when it changed: what is built from it is rebuilt only then.

use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicU64, Ordering};

/// Every revision handed out, across all values: a value put in place of another never takes
/// the number the old one had, as a memory address can.
static REVISIONS: AtomicU64 = AtomicU64::new(1);

fn next() -> u64 {
    REVISIONS.fetch_add(1, Ordering::Relaxed)
}

/// `T` and its revision. Reading goes through `Deref`; any mutable access (`retain`, `insert`,
/// `iter_mut`, …) and any new value moves the revision, so a cache keyed on it cannot miss a
/// change, whatever the change keeps (the address, the length).
pub(crate) struct Revised<T> {
    value: T,
    revision: u64,
}

impl<T> Revised<T> {
    pub fn new(value: T) -> Self {
        Self {
            value,
            revision: next(),
        }
    }
    /// The revision: different after every change.
    pub fn revision(&self) -> u64 {
        self.revision
    }
}

impl<T: Default> Default for Revised<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

impl<T> From<T> for Revised<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

impl<T> Deref for Revised<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.value
    }
}

impl<T> DerefMut for Revised<T> {
    fn deref_mut(&mut self) -> &mut T {
        self.revision = next();
        &mut self.value
    }
}

impl<'a, T> IntoIterator for &'a Revised<T>
where
    &'a T: IntoIterator,
{
    type Item = <&'a T as IntoIterator>::Item;
    type IntoIter = <&'a T as IntoIterator>::IntoIter;
    fn into_iter(self) -> Self::IntoIter {
        (&self.value).into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: the TV Library kept a title on "Saved" after it was unsaved. The change
    /// takes the title out and puts it back first, so the list kept its address and length,
    /// which is all the old stamp looked at.
    #[test]
    fn a_change_that_keeps_address_and_length_still_moves_the_revision() {
        let mut list: Revised<Vec<u32>> = vec![1, 2, 3].into();
        let (ptr, len, was) = (list.as_ptr(), list.len(), list.revision());
        list.retain(|n| *n != 2);
        list.insert(0, 2);
        assert_eq!((list.as_ptr(), list.len()), (ptr, len));
        assert_ne!(list.revision(), was);
    }

    #[test]
    fn reading_keeps_the_revision_and_a_new_value_never_reuses_one() {
        let mut list: Revised<Vec<u32>> = vec![1].into();
        let was = list.revision();
        let _ = (list.len(), list.iter().sum::<u32>(), list.first());
        assert_eq!(list.revision(), was);
        list = vec![1].into();
        assert_ne!(list.revision(), was);
        let again = list.revision();
        *list = vec![1];
        assert_ne!(list.revision(), again);
    }
}
