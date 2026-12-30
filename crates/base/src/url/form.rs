//! Names and values as a form sends them: `a=b&c=d+e`.

use super::percent;

/// The names and values in a text.
pub fn read(text: &str) -> impl Iterator<Item = (String, String)> + '_ {
    let said = |part: &str| {
        let bytes = percent::read(&part.replace('+', " "));
        String::from_utf8_lossy(&bytes).into_owned()
    };
    let parts = text.split('&').filter(|part| !part.is_empty());
    parts.map(move |part| {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        (said(name), said(value))
    })
}
/// The text for some names and values.
pub fn written<K: AsRef<str>, V: AsRef<str>>(pairs: impl IntoIterator<Item = (K, V)>) -> String {
    let mut out = String::new();
    let put = |out: &mut String, text: &str| {
        for b in text.bytes() {
            match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'*' | b'-' | b'.' | b'_' => {
                    out.push(char::from(b))
                }
                b' ' => out.push('+'),
                _ => percent::push(out, b),
            }
        }
    };
    for (name, value) in pairs {
        if !out.is_empty() {
            out.push('&');
        }
        put(&mut out, name.as_ref());
        out.push('=');
        put(&mut out, value.as_ref());
    }
    out
}
