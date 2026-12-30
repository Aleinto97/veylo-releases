//! Values as text.

use std::fmt;

use super::read::plain;
use super::{ToValue, Value};

/// Where a value goes that is written: into a text, or only its length into a count.
pub trait Out {
    fn push(&mut self, text: &str);
    /// So much more is to come.
    fn room(&mut self, _more: usize) {}
}
impl Out for String {
    fn push(&mut self, text: &str) {
        self.push_str(text);
    }
    fn room(&mut self, more: usize) {
        self.reserve(more);
    }
}
struct Long(usize);
impl Out for Long {
    fn push(&mut self, text: &str) {
        self.0 += text.len();
    }
}

/// A value in one line, without a space.
pub fn to_string(v: &(impl ToValue + ?Sized)) -> String {
    // (Most are no longer.)
    let mut out = String::with_capacity(128);
    v.write(&mut out);
    out
}
pub fn to_vec(v: &(impl ToValue + ?Sized)) -> Vec<u8> {
    to_string(v).into_bytes()
}
/// How many bytes [`to_string`] makes of it.
pub fn long(v: &(impl ToValue + ?Sized)) -> usize {
    let mut long = Long(0);
    v.write(&mut long);
    long.0
}
/// A value as people read it: each field in a line of its own.
pub fn to_string_pretty(v: &(impl ToValue + ?Sized)) -> String {
    let mut out = String::new();
    write_pretty(&mut out, &v.to_value(), 0);
    out
}
impl fmt::Display for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if f.alternate() {
            let mut out = String::new();
            write_pretty(&mut out, self, 0);
            return f.write_str(&out);
        }
        f.write_str(&to_string(self))
    }
}

pub(super) fn write(out: &mut impl Out, v: &Value) {
    match v {
        Value::Null => out.push("null"),
        Value::Bool(true) => out.push("true"),
        Value::Bool(false) => out.push("false"),
        Value::Number(v) => v.write(out),
        Value::String(v) => write_text(out, v),
        Value::Array(all) => write_list(out, all),
        Value::Object(all) => write_fields(out, all.iter()),
    }
}
pub(super) fn write_list<'v>(
    out: &mut impl Out,
    all: impl IntoIterator<Item = &'v (impl ToValue + 'v)>,
) {
    out.push("[");
    for (i, v) in all.into_iter().enumerate() {
        if i > 0 {
            out.push(",");
        }
        v.write(out);
    }
    out.push("]");
}
/// (In the order they come.)
pub(super) fn write_fields<'v>(
    out: &mut impl Out,
    all: impl Iterator<Item = (&'v (impl AsRef<str> + 'v), &'v (impl ToValue + 'v))>,
) {
    out.push("{");
    for (i, (name, v)) in all.enumerate() {
        if i > 0 {
            out.push(",");
        }
        write_text(out, name.as_ref());
        out.push(":");
        v.write(out);
    }
    out.push("}");
}
fn write_pretty(out: &mut String, v: &Value, deep: usize) {
    let line = |out: &mut String, deep: usize| {
        out.push('\n');
        (0..deep).for_each(|_| out.push_str("  "));
    };
    match v {
        Value::Array(all) if !all.is_empty() => {
            out.push('[');
            for (i, v) in all.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(out, deep + 1);
                write_pretty(out, v, deep + 1);
            }
            line(out, deep);
            out.push(']');
        }
        Value::Object(all) if !all.is_empty() => {
            out.push('{');
            for (i, (name, v)) in all.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                line(out, deep + 1);
                write_text(out, name);
                out.push_str(": ");
                write_pretty(out, v, deep + 1);
            }
            line(out, deep);
            out.push('}');
        }
        v => write(out, v),
    }
}
/// A text between its quotes. What JSON has no letter for, or another meaning, is told by a name or a number.
pub(super) fn write_text(out: &mut impl Out, mut text: &str) {
    out.room(text.len() + 2);
    out.push("\"");
    loop {
        let (some, rest) = text.split_at(plain(text.as_bytes()));
        out.push(some);
        let Some(b) = rest.bytes().next() else {
            break;
        };
        match b {
            b'"' => out.push("\\\""),
            b'\\' => out.push("\\\\"),
            b'\n' => out.push("\\n"),
            b'\r' => out.push("\\r"),
            b'\t' => out.push("\\t"),
            8 => out.push("\\b"),
            12 => out.push("\\f"),
            b => out.push(&format!("\\u{b:04x}")),
        }
        text = &rest[1..];
    }
    out.push("\"");
}
