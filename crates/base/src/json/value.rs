//! A value of any kind, how what the program has becomes one, and how its parts are reached.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::BuildHasher;
use std::rc::Rc;
use std::sync::Arc;

use super::write::{self, Out};
use super::{Map, Number};

#[derive(Clone, Default, PartialEq)]
pub enum Value {
    #[default]
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Map<String, Value>),
}
static NULL: Value = Value::Null;

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Display::fmt(self, f)
    }
}
impl std::fmt::Debug for Map<String, Value> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_map().entries(self).finish()
    }
}

impl Value {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        self.as_number()?.as_i64()
    }
    pub fn as_u64(&self) -> Option<u64> {
        self.as_number()?.as_u64()
    }
    pub fn as_f64(&self) -> Option<f64> {
        self.as_number()?.as_f64()
    }
    pub fn as_number(&self) -> Option<&Number> {
        match self {
            Self::Number(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_array(&self) -> Option<&Vec<Self>> {
        match self {
            Self::Array(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Self>> {
        match self {
            Self::Array(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_object(&self) -> Option<&Map<String, Self>> {
        match self {
            Self::Object(v) => Some(v),
            _ => None,
        }
    }
    pub fn as_object_mut(&mut self) -> Option<&mut Map<String, Self>> {
        match self {
            Self::Object(v) => Some(v),
            _ => None,
        }
    }
    pub fn is_null(&self) -> bool {
        matches!(self, Self::Null)
    }
    pub fn is_boolean(&self) -> bool {
        matches!(self, Self::Bool(_))
    }
    pub fn is_number(&self) -> bool {
        matches!(self, Self::Number(_))
    }
    pub fn is_i64(&self) -> bool {
        self.as_i64().is_some()
    }
    pub fn is_u64(&self) -> bool {
        self.as_u64().is_some()
    }
    pub fn is_string(&self) -> bool {
        matches!(self, Self::String(_))
    }
    pub fn is_array(&self) -> bool {
        matches!(self, Self::Array(_))
    }
    pub fn is_object(&self) -> bool {
        matches!(self, Self::Object(_))
    }

    /// A field by its name, or a part of a list by its place.
    pub fn get(&self, at: impl Index) -> Option<&Self> {
        at.find(self)
    }
    pub fn get_mut(&mut self, at: impl Index) -> Option<&mut Self> {
        at.find_mut(self)
    }
    /// What `/meta/videos/0` names, for one.
    pub fn pointer(&self, path: &str) -> Option<&Self> {
        if path.is_empty() {
            return Some(self);
        }
        let names = path.strip_prefix('/')?.split('/');
        names.into_iter().try_fold(self, |v, name| match v {
            Self::Object(all) => all.get(name.replace("~1", "/").replace("~0", "~").as_str()),
            Self::Array(all) => all.get(name.parse::<usize>().ok()?),
            _ => None,
        })
    }
    /// Takes the value out, and leaves nothing.
    pub fn take(&mut self) -> Self {
        std::mem::take(self)
    }
}

/// What a part of a value is reached by.
pub trait Index {
    fn find<'v>(&self, v: &'v Value) -> Option<&'v Value>;
    fn find_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value>;
    /// The place itself, made where there was none.
    fn make<'v>(&self, v: &'v mut Value) -> &'v mut Value;
}
impl Index for str {
    fn find<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        v.as_object()?.get(self)
    }
    fn find_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        v.as_object_mut()?.get_mut(self)
    }
    fn make<'v>(&self, v: &'v mut Value) -> &'v mut Value {
        if v.is_null() {
            *v = Value::Object(Map::new());
        }
        match v {
            Value::Object(all) => all.entry(self).or_default(),
            _ => panic!("a field of something that is no object"),
        }
    }
}
impl Index for usize {
    fn find<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        v.as_array()?.get(*self)
    }
    fn find_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        v.as_array_mut()?.get_mut(*self)
    }
    fn make<'v>(&self, v: &'v mut Value) -> &'v mut Value {
        match v {
            Value::Array(all) => &mut all[*self],
            _ => panic!("a part of something that is no list"),
        }
    }
}
impl Index for String {
    fn find<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        Index::find(self.as_str(), v)
    }
    fn find_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        self.as_str().find_mut(v)
    }
    fn make<'v>(&self, v: &'v mut Value) -> &'v mut Value {
        self.as_str().make(v)
    }
}
impl<T: Index + ?Sized> Index for &T {
    fn find<'v>(&self, v: &'v Value) -> Option<&'v Value> {
        (**self).find(v)
    }
    fn find_mut<'v>(&self, v: &'v mut Value) -> Option<&'v mut Value> {
        (**self).find_mut(v)
    }
    fn make<'v>(&self, v: &'v mut Value) -> &'v mut Value {
        (**self).make(v)
    }
}
/// (What is not there is `Null`.)
impl<I: Index> std::ops::Index<I> for Value {
    type Output = Value;
    fn index(&self, at: I) -> &Value {
        at.find(self).unwrap_or(&NULL)
    }
}
impl<I: Index> std::ops::IndexMut<I> for Value {
    fn index_mut(&mut self, at: I) -> &mut Value {
        at.make(self)
    }
}

/// What of the program's can stand in a value.
pub trait ToValue {
    fn to_value(&self) -> Value;
    /// As it is written in one line: without a value being made first, where that can be.
    fn write(&self, out: &mut impl Out) {
        write::write(out, &self.to_value());
    }
}
pub fn value(v: &(impl ToValue + ?Sized)) -> Value {
    v.to_value()
}
impl ToValue for Value {
    fn to_value(&self) -> Value {
        self.clone()
    }
    fn write(&self, out: &mut impl Out) {
        write::write(out, self);
    }
}
impl ToValue for str {
    fn to_value(&self) -> Value {
        Value::String(self.to_owned())
    }
    fn write(&self, out: &mut impl Out) {
        write::write_text(out, self);
    }
}
impl ToValue for String {
    fn to_value(&self) -> Value {
        Value::String(self.clone())
    }
    fn write(&self, out: &mut impl Out) {
        write::write_text(out, self);
    }
}
impl ToValue for char {
    fn to_value(&self) -> Value {
        Value::String(self.to_string())
    }
}
impl ToValue for bool {
    fn to_value(&self) -> Value {
        Value::Bool(*self)
    }
}
impl ToValue for () {
    fn to_value(&self) -> Value {
        Value::Null
    }
}
impl ToValue for Number {
    fn to_value(&self) -> Value {
        Value::Number(*self)
    }
}
impl ToValue for Map<String, Value> {
    fn to_value(&self) -> Value {
        Value::Object(self.clone())
    }
    fn write(&self, out: &mut impl Out) {
        write::write_fields(out, self.iter());
    }
}
impl<T: ToValue> ToValue for Option<T> {
    fn to_value(&self) -> Value {
        self.as_ref().map_or(Value::Null, T::to_value)
    }
}
impl<T: ToValue> ToValue for [T] {
    fn to_value(&self) -> Value {
        Value::Array(self.iter().map(T::to_value).collect())
    }
    fn write(&self, out: &mut impl Out) {
        write::write_list(out, self);
    }
}
impl<T: ToValue> ToValue for Vec<T> {
    fn to_value(&self) -> Value {
        self.as_slice().to_value()
    }
    fn write(&self, out: &mut impl Out) {
        write::write_list(out, self);
    }
}
impl<T: ToValue, const N: usize> ToValue for [T; N] {
    fn to_value(&self) -> Value {
        self.as_slice().to_value()
    }
}
impl<T: ToValue> ToValue for BTreeSet<T> {
    fn to_value(&self) -> Value {
        Value::Array(self.iter().map(T::to_value).collect())
    }
}
impl<T: ToValue, S: BuildHasher> ToValue for HashSet<T, S> {
    fn to_value(&self) -> Value {
        Value::Array(self.iter().map(T::to_value).collect())
    }
}
impl<K: AsRef<str>, T: ToValue> ToValue for BTreeMap<K, T> {
    fn to_value(&self) -> Value {
        let all = self
            .iter()
            .map(|(k, v)| (k.as_ref().to_owned(), v.to_value()));
        Value::Object(all.collect())
    }
}
impl<K: AsRef<str>, T: ToValue, S: BuildHasher> ToValue for HashMap<K, T, S> {
    fn to_value(&self) -> Value {
        let all = self
            .iter()
            .map(|(k, v)| (k.as_ref().to_owned(), v.to_value()));
        Value::Object(all.collect())
    }
}
macro_rules! same_as_what_it_holds {
    ($($of:ident $holder:ty),*) => {$(
        impl<$of: ToValue + ?Sized> ToValue for $holder {
            fn to_value(&self) -> Value {
                (**self).to_value()
            }
            fn write(&self, out: &mut impl Out) {
                (**self).write(out);
            }
        }
    )*};
}
same_as_what_it_holds!(T &T, T &mut T, T Box<T>, T Arc<T>, T Rc<T>);
impl<T: ToValue + ToOwned + ?Sized> ToValue for Cow<'_, T> {
    fn to_value(&self) -> Value {
        (**self).to_value()
    }
}
macro_rules! numbers {
    ($($whole:ty as $wide:ty),*) => {$(
        impl ToValue for $whole {
            fn to_value(&self) -> Value {
                Value::Number(Number::from(*self as $wide))
            }
        }
        impl From<$whole> for Value {
            fn from(v: $whole) -> Self {
                Self::Number(Number::from(v as $wide))
            }
        }
        impl PartialEq<$whole> for Value {
            fn eq(&self, other: &$whole) -> bool {
                matches!(self, Self::Number(number) if *number == Number::from(*other as $wide))
            }
        }
        impl PartialEq<Value> for $whole {
            fn eq(&self, other: &Value) -> bool {
                other == self
            }
        }
    )*};
}
numbers!(
    u8 as u64,
    u16 as u64,
    u32 as u64,
    u64 as u64,
    usize as u64,
    i8 as i64,
    i16 as i64,
    i32 as i64,
    i64 as i64,
    isize as i64
);
macro_rules! fractions {
    ($($fraction:ty),*) => {$(
        /// (What is no number, or has no end, is nothing.)
        impl ToValue for $fraction {
            fn to_value(&self) -> Value {
                Value::from(*self)
            }
        }
        impl From<$fraction> for Value {
            fn from(v: $fraction) -> Self {
                Number::from_f64(v.into()).map_or(Self::Null, Self::Number)
            }
        }
        impl PartialEq<$fraction> for Value {
            fn eq(&self, other: &$fraction) -> bool {
                self.as_f64() == Some((*other).into())
            }
        }
    )*};
}
fractions!(f32, f64);
macro_rules! tuples {
    ($(($($name:ident)+))*) => {$(
        impl<$($name: ToValue),+> ToValue for ($($name,)+) {
            #[allow(non_snake_case)]
            fn to_value(&self) -> Value {
                let ($($name,)+) = self;
                Value::Array(vec![$($name.to_value()),+])
            }
        }
    )*};
}
tuples!((A B) (A B C) (A B C D) (A B C D E) (A B C D E F));

impl From<bool> for Value {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<String> for Value {
    fn from(v: String) -> Self {
        Self::String(v)
    }
}
impl From<&str> for Value {
    fn from(v: &str) -> Self {
        Self::String(v.to_owned())
    }
}
impl From<Cow<'_, str>> for Value {
    fn from(v: Cow<'_, str>) -> Self {
        Self::String(v.into_owned())
    }
}
impl From<Map<String, Value>> for Value {
    fn from(v: Map<String, Value>) -> Self {
        Self::Object(v)
    }
}
impl From<()> for Value {
    fn from((): ()) -> Self {
        Self::Null
    }
}
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(all: Vec<T>) -> Self {
        all.into_iter().collect()
    }
}
impl<T: Into<Value>> From<Option<T>> for Value {
    fn from(v: Option<T>) -> Self {
        v.map_or(Self::Null, T::into)
    }
}
impl<T: Into<Value>> FromIterator<T> for Value {
    fn from_iter<I: IntoIterator<Item = T>>(all: I) -> Self {
        Self::Array(all.into_iter().map(T::into).collect())
    }
}
impl FromIterator<(String, Value)> for Value {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(all: I) -> Self {
        Self::Object(all.into_iter().collect())
    }
}

impl PartialEq<str> for Value {
    fn eq(&self, other: &str) -> bool {
        self.as_str() == Some(other)
    }
}
impl PartialEq<&str> for Value {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(*other)
    }
}
impl PartialEq<String> for Value {
    fn eq(&self, other: &String) -> bool {
        self.as_str() == Some(other)
    }
}
impl PartialEq<bool> for Value {
    fn eq(&self, other: &bool) -> bool {
        self.as_bool() == Some(*other)
    }
}
impl PartialEq<Value> for str {
    fn eq(&self, other: &Value) -> bool {
        other == self
    }
}
impl PartialEq<Value> for &str {
    fn eq(&self, other: &Value) -> bool {
        other == self
    }
}
impl PartialEq<Value> for String {
    fn eq(&self, other: &Value) -> bool {
        other == self
    }
}

/// What can be made of a value that was read; nothing if it is of another kind.
pub trait FromValue: Sized {
    fn from_value(v: Value) -> Option<Self>;
}
pub fn from_value<T: FromValue>(v: Value) -> Option<T> {
    T::from_value(v)
}
impl FromValue for Value {
    fn from_value(v: Value) -> Option<Self> {
        Some(v)
    }
}
impl FromValue for String {
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::String(v) => Some(v),
            _ => None,
        }
    }
}
impl FromValue for bool {
    fn from_value(v: Value) -> Option<Self> {
        v.as_bool()
    }
}
impl FromValue for i64 {
    fn from_value(v: Value) -> Option<Self> {
        v.as_i64()
    }
}
impl FromValue for u64 {
    fn from_value(v: Value) -> Option<Self> {
        v.as_u64()
    }
}
impl FromValue for f64 {
    fn from_value(v: Value) -> Option<Self> {
        v.as_f64()
    }
}
impl FromValue for Map<String, Value> {
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Object(v) => Some(v),
            _ => None,
        }
    }
}
impl<T: FromValue> FromValue for Vec<T> {
    fn from_value(v: Value) -> Option<Self> {
        match v {
            Value::Array(all) => all.into_iter().map(T::from_value).collect(),
            _ => None,
        }
    }
}
impl<T: FromValue, const N: usize> FromValue for [T; N] {
    fn from_value(v: Value) -> Option<Self> {
        Vec::from_value(v)?.try_into().ok()
    }
}
impl<A: FromValue, B: FromValue> FromValue for (A, B) {
    fn from_value(v: Value) -> Option<Self> {
        let [a, b] = FromValue::from_value(v)?;
        Some((A::from_value(a)?, B::from_value(b)?))
    }
}
impl<T: FromValue> FromValue for HashMap<String, T> {
    fn from_value(v: Value) -> Option<Self> {
        let all = Map::from_value(v)?.into_iter();
        all.map(|(name, v)| Some((name, T::from_value(v)?)))
            .collect()
    }
}
