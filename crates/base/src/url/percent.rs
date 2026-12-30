//! Letters that would mean something else where they stand are written as `%` and a number.

/// Which part of an address something is written into: what may stand in it as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// Nearly everything.
    Opaque,
    Fragment,
    Query,
    SpecialQuery,
    Path,
    /// A name or a password.
    Who,
    /// One step of a path, whatever is in it.
    Step,
}
impl Keep {
    fn keeps(self, b: u8) -> bool {
        if !(0x20..0x7f).contains(&b) {
            return false;
        }
        let not: &[u8] = match self {
            Self::Opaque => b"",
            Self::Fragment => b" \"<>`",
            Self::Query => b" \"#<>",
            Self::SpecialQuery => b" \"#<>'",
            Self::Path => b" \"#<>?^`{}",
            Self::Who => b" \"#<>?`{}/:;=@[\\]^|",
            Self::Step => b" \"#<>?^`{}/%",
        };
        !not.contains(&b)
    }
}
pub fn written(text: &str, keep: Keep) -> String {
    written_bytes(text.as_bytes(), keep)
}
pub fn written_bytes(bytes: &[u8], keep: Keep) -> String {
    let mut out = String::with_capacity(bytes.len());
    for b in bytes {
        match keep.keeps(*b) {
            true => out.push(char::from(*b)),
            false => push(&mut out, *b),
        }
    }
    out
}
/// One step of a path, without breaks; where a stroke the other way divides steps too, it is written out as well.
pub fn step(text: &str, is_special: bool) -> String {
    let step = written(&text.replace(['\t', '\n', '\r'], ""), Keep::Step);
    if is_special {
        step.replace('\\', "%5C")
    } else {
        step
    }
}
/// A byte as `%` and its number.
pub fn push(out: &mut String, b: u8) {
    out.push('%');
    for half in [b >> 4, b & 15] {
        out.push(char::from(b"0123456789ABCDEF"[usize::from(half)]));
    }
}
/// The bytes that a text with `%20` and the like in it stands for.
pub fn read(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    let digit = |at: usize| bytes.get(at).and_then(|b| char::from(*b).to_digit(16));
    while at < bytes.len() {
        match (bytes[at], digit(at + 1), digit(at + 2)) {
            (b'%', Some(a), Some(b)) => {
                out.push((a * 16 + b) as u8);
                at += 3;
            }
            (b, ..) => {
                out.push(b);
                at += 1;
            }
        }
    }
    out
}
