//! JSON, held as values: what add-ons, services and our own files say.
//!
//! [`json!`](crate::json!) writes a value down in the program, [`from_str`] reads one, `to_string` writes it.
//! Reading a place that is not there gives `Null`, so that `v["meta"]["name"].as_str()` is all it takes.

mod map;
mod number;
mod read;
mod value;
mod write;

#[cfg(test)]
mod tests;

pub use map::{Entry, Map};
pub use number::Number;
pub use read::{from_slice, from_str, several, Error};
pub use value::{from_value, value, FromValue, Index, ToValue, Value};
pub use write::{long, to_string, to_string_pretty, to_vec, Out};
// (The macro. It brings this module's own name along, which does no harm.)
pub use crate::json;

/// A value as it is written in JSON, with anything of the program's in its places:
/// `json!({"id":id,"seen":[1,2,null]})`. What stands there is only looked at, and copied.
#[macro_export]
macro_rules! json {
    (null) => { $crate::json::Value::Null };
    ([]) => { $crate::json::Value::Array(::std::vec::Vec::new()) };
    ([ $($all:tt)+ ]) => { $crate::json::Value::Array($crate::json_list!([] $($all)+)) };
    ({}) => { $crate::json::Value::Object($crate::json::Map::new()) };
    ({ $($all:tt)+ }) => {{
        let mut map = $crate::json::Map::new();
        $crate::json_fields!(map $($all)+);
        $crate::json::Value::Object(map)
    }};
    ($one:expr) => { $crate::json::value(&$one) };
}
/// The parts of a list, one after the other: those that are done stand in front.
#[doc(hidden)]
#[macro_export]
macro_rules! json_list {
    ([ $($done:expr),* ]) => { ::std::vec![$($done),*] };
    ([ $($done:expr),* ] null $(, $($rest:tt)*)?) => {
        $crate::json_list!([ $($done,)* $crate::json!(null) ] $($($rest)*)?)
    };
    ([ $($done:expr),* ] [ $($in:tt)* ] $(, $($rest:tt)*)?) => {
        $crate::json_list!([ $($done,)* $crate::json!([ $($in)* ]) ] $($($rest)*)?)
    };
    ([ $($done:expr),* ] { $($in:tt)* } $(, $($rest:tt)*)?) => {
        $crate::json_list!([ $($done,)* $crate::json!({ $($in)* }) ] $($($rest)*)?)
    };
    ([ $($done:expr),* ] $one:expr $(, $($rest:tt)*)?) => {
        $crate::json_list!([ $($done,)* $crate::json!($one) ] $($($rest)*)?)
    };
}
/// The fields of an object, one after the other.
#[doc(hidden)]
#[macro_export]
macro_rules! json_fields {
    ($map:ident) => {};
    ($map:ident $key:tt : null $(, $($rest:tt)*)?) => {
        $map.insert($crate::json_key!($key), $crate::json!(null));
        $($crate::json_fields!($map $($rest)*);)?
    };
    ($map:ident $key:tt : [ $($in:tt)* ] $(, $($rest:tt)*)?) => {
        $map.insert($crate::json_key!($key), $crate::json!([ $($in)* ]));
        $($crate::json_fields!($map $($rest)*);)?
    };
    ($map:ident $key:tt : { $($in:tt)* } $(, $($rest:tt)*)?) => {
        $map.insert($crate::json_key!($key), $crate::json!({ $($in)* }));
        $($crate::json_fields!($map $($rest)*);)?
    };
    ($map:ident $key:tt : $one:expr $(, $($rest:tt)*)?) => {
        $map.insert($crate::json_key!($key), $crate::json!($one));
        $($crate::json_fields!($map $($rest)*);)?
    };
    // A name of several parts (`k.as_str(): 1`): they are gathered in brackets.
    ($map:ident @ ($($name:tt)+) : $($rest:tt)*) => {
        $crate::json_fields!($map ($($name)+) : $($rest)*);
    };
    ($map:ident @ ($($name:tt)*) $next:tt $($rest:tt)*) => {
        $crate::json_fields!($map @ ($($name)* $next) $($rest)*);
    };
    ($map:ident $($all:tt)+) => {
        $crate::json_fields!($map @ () $($all)+);
    };
}
/// The name of a field: a text, or an expression in brackets.
#[doc(hidden)]
#[macro_export]
macro_rules! json_key {
    (($key:expr)) => {
        ::std::string::String::from($key)
    };
    ($key:expr) => {
        ::std::string::String::from($key)
    };
}
