//! The fields of an object, in the order of their names.

use std::borrow::Borrow;
use std::ops::{Index, IndexMut};

use super::Value;

/// Names, each with a value; walked through in the order of the names. (They lie one behind the other: an object
/// has a few fields, and there are thousands of objects.)
#[derive(Clone, Default, PartialEq)]
pub struct Map<K = String, V = Value>(Vec<(K, V)>);

impl<K: Ord, V> Map<K, V> {
    pub const fn new() -> Self {
        Self(Vec::new())
    }
    /// From fields in any order. Of two with the same name the last one counts.
    pub(super) fn of(mut all: Vec<(K, V)>) -> Self {
        if !all.is_sorted_by(|(one, _), (two, _)| one < two) {
            all.reverse();
            all.sort_by(|(one, _), (two, _)| one.cmp(two));
            all.dedup_by(|(one, _), (two, _)| one == two);
        }
        Self(all)
    }
    fn place<Q: Ord + ?Sized>(&self, key: &Q) -> Result<usize, usize>
    where
        K: Borrow<Q>,
    {
        self.0
            .binary_search_by(|(known, _)| known.borrow().cmp(key))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }
    pub fn get<Q: Ord + ?Sized>(&self, key: &Q) -> Option<&V>
    where
        K: Borrow<Q>,
    {
        self.place(key).ok().map(|i| &self.0[i].1)
    }
    pub fn get_mut<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<&mut V>
    where
        K: Borrow<Q>,
    {
        self.place(key).ok().map(|i| &mut self.0[i].1)
    }
    pub fn contains_key<Q: Ord + ?Sized>(&self, key: &Q) -> bool
    where
        K: Borrow<Q>,
    {
        self.place(key).is_ok()
    }
    /// Puts a value there, and hands back the one that was.
    pub fn insert(&mut self, key: K, value: V) -> Option<V> {
        match self.place(&key) {
            Ok(i) => Some(std::mem::replace(&mut self.0[i].1, value)),
            Err(i) => {
                self.0.insert(i, (key, value));
                None
            }
        }
    }
    pub fn remove<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<V>
    where
        K: Borrow<Q>,
    {
        self.remove_entry(key).map(|(_, value)| value)
    }
    pub fn remove_entry<Q: Ord + ?Sized>(&mut self, key: &Q) -> Option<(K, V)>
    where
        K: Borrow<Q>,
    {
        self.place(key).ok().map(|i| self.0.remove(i))
    }
    /// The place of a name, whether something is there or not.
    pub fn entry(&mut self, key: impl Into<K>) -> Entry<'_, K, V> {
        let key = key.into();
        match self.place(&key) {
            Ok(i) => Entry::Occupied(&mut self.0[i].1),
            Err(i) => Entry::Vacant(self, i, key),
        }
    }
    /// Only those fields stay that are so.
    pub fn retain(&mut self, mut so: impl FnMut(&K, &mut V) -> bool) {
        self.0.retain_mut(|(key, value)| so(key, value));
    }
    /// All fields of another one come over.
    pub fn append(&mut self, other: &mut Self) {
        self.extend(std::mem::take(&mut other.0));
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = (&K, &V)> + ExactSizeIterator + Clone {
        self.0.iter().map(|(key, value)| (key, value))
    }
    pub fn iter_mut(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = (&K, &mut V)> + ExactSizeIterator {
        self.0.iter_mut().map(|(key, value)| (&*key, value))
    }
    pub fn keys(&self) -> impl DoubleEndedIterator<Item = &K> + ExactSizeIterator + Clone {
        self.0.iter().map(|(key, _)| key)
    }
    pub fn values(&self) -> impl DoubleEndedIterator<Item = &V> + ExactSizeIterator + Clone {
        self.0.iter().map(|(_, value)| value)
    }
    pub fn values_mut(&mut self) -> impl DoubleEndedIterator<Item = &mut V> + ExactSizeIterator {
        self.0.iter_mut().map(|(_, value)| value)
    }
}
impl<K: Ord, V> Extend<(K, V)> for Map<K, V> {
    fn extend<T: IntoIterator<Item = (K, V)>>(&mut self, more: T) {
        let mut all = std::mem::take(&mut self.0);
        all.extend(more);
        *self = Self::of(all);
    }
}
impl<K: Ord, V> FromIterator<(K, V)> for Map<K, V> {
    fn from_iter<T: IntoIterator<Item = (K, V)>>(all: T) -> Self {
        Self::of(all.into_iter().collect())
    }
}
impl<K, V> IntoIterator for Map<K, V> {
    type Item = (K, V);
    type IntoIter = std::vec::IntoIter<(K, V)>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}
type Both<'a, K, V> = fn(&'a (K, V)) -> (&'a K, &'a V);
impl<'a, K, V> IntoIterator for &'a Map<K, V> {
    type Item = (&'a K, &'a V);
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (K, V)>, Both<'a, K, V>>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter().map(|(key, value)| (key, value))
    }
}
type BothMut<'a, K, V> = fn(&'a mut (K, V)) -> (&'a K, &'a mut V);
impl<'a, K, V> IntoIterator for &'a mut Map<K, V> {
    type Item = (&'a K, &'a mut V);
    type IntoIter = std::iter::Map<std::slice::IterMut<'a, (K, V)>, BothMut<'a, K, V>>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter_mut().map(|(key, value)| (&*key, value))
    }
}
/// (A field that is not there is a mistake here: ask [`Map::get`] where it may not be.)
impl<K: Ord + Borrow<Q>, Q: Ord + ?Sized, V> Index<&Q> for Map<K, V> {
    type Output = V;
    fn index(&self, key: &Q) -> &V {
        self.get(key).expect("an object without this field")
    }
}
impl<K: Ord + Borrow<Q>, Q: Ord + ?Sized, V> IndexMut<&Q> for Map<K, V> {
    fn index_mut(&mut self, key: &Q) -> &mut V {
        self.get_mut(key).expect("an object without this field")
    }
}

/// The place of a name in a [`Map`].
pub enum Entry<'m, K, V> {
    Occupied(&'m mut V),
    /// Nothing is there: it would stand at this place.
    Vacant(&'m mut Map<K, V>, usize, K),
}
impl<'m, K, V> Entry<'m, K, V> {
    pub fn or_insert(self, value: V) -> &'m mut V {
        self.or_insert_with(|| value)
    }
    pub fn or_insert_with(self, value: impl FnOnce() -> V) -> &'m mut V {
        match self {
            Self::Occupied(there) => there,
            Self::Vacant(map, i, key) => {
                map.0.insert(i, (key, value()));
                &mut map.0[i].1
            }
        }
    }
    pub fn or_default(self) -> &'m mut V
    where
        V: Default,
    {
        self.or_insert_with(V::default)
    }
    /// Changes what is there, if anything is.
    pub fn and_modify(mut self, with: impl FnOnce(&mut V)) -> Self {
        if let Self::Occupied(there) = &mut self {
            with(there);
        }
        self
    }
}
