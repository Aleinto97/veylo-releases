//! Reads JSON as its standard has it (RFC 8259), and nothing that is only nearly so.

use std::fmt;

use super::number::Kind;
use super::{FromValue, Map, Number, Value};

/// Why a text is no JSON, and where.
#[derive(Clone, Debug, PartialEq)]
pub struct Error {
    what: &'static str,
    line: usize,
    column: usize,
}
impl Error {
    pub(super) fn of(what: &'static str) -> Self {
        let (line, column) = (0, 0);
        Self { what, line, column }
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            0 => f.write_str(self.what),
            line => write!(f, "{} at line {line} column {}", self.what, self.column),
        }
    }
}
impl std::error::Error for Error {}

/// Reads a value, or what is made of one.
pub fn from_str<T: FromValue>(text: &str) -> Result<T, Error> {
    let mut reader = Reader::of(text);
    let value = reader.value()?;
    reader.space();
    if reader.at < text.len() {
        return Err(reader.error("more behind the value"));
    }
    T::from_value(value).ok_or(Error::of("a value of another kind"))
}
pub fn from_slice<T: FromValue>(bytes: &[u8]) -> Result<T, Error> {
    let text = std::str::from_utf8(bytes);
    from_str(text.map_err(|_| Error::of("letters that are none"))?)
}
/// Values that stand one behind the other, as far as they can be read.
pub fn several(text: &str) -> impl Iterator<Item = Result<Value, Error>> + '_ {
    let mut reader = Reader::of(text);
    std::iter::from_fn(move || {
        reader.space();
        (reader.at < text.len()).then(|| {
            let value = reader.value();
            if value.is_err() {
                reader.at = text.len();
            }
            value
        })
    })
}

/// Deeper than anybody writes.
const DEEPEST: usize = 128;
/// Most have no more parts than that.
const FEW: usize = 16;
struct Reader<'t> {
    text: &'t str,
    at: usize,
    deep: usize,
    /// The parts of the lists and the objects it is inside of, one behind the other: each becomes one piece of
    /// memory, and just as long as it has to be, when its end is there.
    parts: Vec<Value>,
    fields: Vec<(String, Value)>,
    /// A text that is told in pieces.
    told: String,
}
impl<'t> Reader<'t> {
    fn of(text: &'t str) -> Self {
        // (Some put a mark before the first letter that says how the letters are written.)
        let at = if text.starts_with('\u{feff}') { 3 } else { 0 };
        let (parts, fields) = (Vec::new(), Vec::new());
        Self {
            text,
            at,
            deep: 0,
            parts,
            fields,
            told: String::new(),
        }
    }
    fn error(&self, what: &'static str) -> Error {
        let before = &self.text.as_bytes()[..self.at.min(self.text.len())];
        let line = before.iter().filter(|b| **b == b'\n').count() + 1;
        let column = before.iter().rev().take_while(|b| **b != b'\n').count() + 1;
        Error { what, line, column }
    }
    fn rest(&self) -> &'t [u8] {
        &self.text.as_bytes()[self.at..]
    }
    fn next(&self) -> Option<u8> {
        self.text.as_bytes().get(self.at).copied()
    }
    fn space(&mut self) {
        while matches!(self.next(), Some(b' ' | b'\n' | b'\t' | b'\r')) {
            self.at += 1;
        }
    }

    fn value(&mut self) -> Result<Value, Error> {
        self.space();
        match self.next() {
            Some(b'"') => Ok(Value::String(self.text()?)),
            Some(b'{') => self.inside(Self::object),
            Some(b'[') => self.inside(Self::list),
            Some(b'-' | b'0'..=b'9') => Ok(Value::Number(self.number()?)),
            Some(b't') => self.word("true", Value::Bool(true)),
            Some(b'f') => self.word("false", Value::Bool(false)),
            Some(b'n') => self.word("null", Value::Null),
            Some(_) => Err(self.error("something that is no value")),
            None => Err(self.error("an end where a value is expected")),
        }
    }
    fn word(&mut self, word: &str, value: Value) -> Result<Value, Error> {
        if !self.rest().starts_with(word.as_bytes()) {
            return Err(self.error("something that is no value"));
        }
        self.at += word.len();
        Ok(value)
    }
    fn inside(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<Value, Error>,
    ) -> Result<Value, Error> {
        if self.deep == DEEPEST {
            return Err(self.error("values in too many others"));
        }
        self.at += 1;
        self.deep += 1;
        let value = read(self)?;
        self.deep -= 1;
        Ok(value)
    }
    /// The next part of a list or an object, if this is not its end.
    fn more(&mut self, first: bool, end: u8) -> Result<bool, Error> {
        self.space();
        match self.next() {
            Some(b) if b == end => {
                self.at += 1;
                Ok(false)
            }
            Some(_) if first => Ok(true),
            Some(b',') => {
                self.at += 1;
                self.space();
                if self.next() == Some(end) {
                    return Err(self.error("a comma with nothing behind it"));
                }
                Ok(true)
            }
            Some(_) => Err(self.error("no comma between two parts")),
            None => Err(self.error("an end inside of a value")),
        }
    }
    fn list(&mut self) -> Result<Value, Error> {
        let first = self.parts.len();
        while self.more(self.parts.len() == first, b']')? {
            let part = self.value()?;
            if self.parts.capacity() == 0 {
                self.parts.reserve(FEW);
            }
            self.parts.push(part);
        }
        Ok(Value::Array(self.parts.drain(first..).collect()))
    }
    fn object(&mut self) -> Result<Value, Error> {
        let first = self.fields.len();
        while self.more(self.fields.len() == first, b'}')? {
            if self.next() != Some(b'"') {
                return Err(self.error("a field without a name"));
            }
            let name = self.text()?;
            self.space();
            if self.next() != Some(b':') {
                return Err(self.error("a name without a value"));
            }
            self.at += 1;
            let value = self.value()?;
            if self.fields.capacity() == 0 {
                self.fields.reserve(FEW);
            }
            self.fields.push((name, value));
        }
        Ok(Value::Object(Map::of(self.fields.drain(first..).collect())))
    }

    fn number(&mut self) -> Result<Number, Error> {
        let from = self.at;
        let below = self.next() == Some(b'-');
        self.at += usize::from(below);
        let digits = |reader: &mut Self| {
            let many = reader.rest().iter().take_while(|b| b.is_ascii_digit());
            let many = many.count();
            reader.at += many;
            many
        };
        let nothing_first = self.next() == Some(b'0');
        let many = digits(self);
        if many == 0 || nothing_first && many > 1 {
            return Err(self.error("something that is no number"));
        }
        let mut whole = true;
        if self.next() == Some(b'.') {
            self.at += 1;
            whole = false;
            if digits(self) == 0 {
                return Err(self.error("something that is no number"));
            }
        }
        if matches!(self.next(), Some(b'e' | b'E')) {
            self.at += 1;
            whole = false;
            self.at += usize::from(matches!(self.next(), Some(b'+' | b'-')));
            if digits(self) == 0 {
                return Err(self.error("something that is no number"));
            }
        }
        let text = &self.text[from..self.at];
        let kind = match (whole, below) {
            (true, false) => text.parse().ok().map(Kind::Whole),
            // (Nothing below nothing is a fraction: a whole one has no sign.)
            (true, true) => text.parse().ok().filter(|v| *v < 0).map(Kind::Below),
            _ => None,
        };
        if let Some(kind) = kind {
            return Ok(Number(kind));
        }
        let fraction = text.parse().ok().and_then(Number::from_f64);
        fraction.ok_or_else(|| self.error("a number that is too large"))
    }

    /// The text whose first quote is next.
    fn text(&mut self) -> Result<String, Error> {
        self.at += 1;
        let from = self.at;
        self.at += plain(self.rest());
        if self.next() == Some(b'"') {
            self.at += 1;
            return Ok(self.text[from..self.at - 1].to_owned());
        }
        // (Put together in one place, and then as long as it is.)
        self.told.clear();
        self.told.push_str(&self.text[from..self.at]);
        loop {
            match self.next() {
                Some(b'"') => {
                    self.at += 1;
                    return Ok(self.told.clone());
                }
                Some(b'\\') => {
                    self.at += 1;
                    let letter = self.told_letter()?;
                    self.told.push(letter);
                }
                Some(_) => return Err(self.error("a sign in a text that is no letter")),
                None => return Err(self.error("a text without its end")),
            }
            let from = self.at;
            self.at += plain(self.rest());
            self.told.push_str(&self.text[from..self.at]);
        }
    }
    /// The letter that is told behind a backslash.
    fn told_letter(&mut self) -> Result<char, Error> {
        let letter = match self.next() {
            Some(b'n') => '\n',
            Some(b't') => '\t',
            Some(b'r') => '\r',
            Some(b'b') => '\u{8}',
            Some(b'f') => '\u{c}',
            Some(b @ (b'"' | b'\\' | b'/')) => char::from(b),
            Some(b'u') => {
                self.at += 1;
                return self.numbered_letter();
            }
            _ => return Err(self.error("a backslash before nothing it is for")),
        };
        self.at += 1;
        Ok(letter)
    }
    fn numbered_letter(&mut self) -> Result<char, Error> {
        let four = |reader: &mut Self| {
            let digits = reader.rest().first_chunk::<4>()?;
            let four = digits
                .iter()
                .try_fold(0, |all, b| Some(all << 4 | char::from(*b).to_digit(16)?))?;
            reader.at += 4;
            Some(four)
        };
        let error = |reader: &Self| reader.error("a letter by a number that is none's");
        let first = four(self).ok_or_else(|| error(self))?;
        let mut number = first;
        if (0xd800..0xdc00).contains(&first) {
            // (Letters beyond the first 65,536 are told in two halves.)
            if !self.rest().starts_with(b"\\u") {
                return Err(error(self));
            }
            self.at += 2;
            let second = four(self).ok_or_else(|| error(self))?;
            if !(0xdc00..0xe000).contains(&second) {
                return Err(error(self));
            }
            number = 0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00);
        }
        char::from_u32(number).ok_or_else(|| error(self))
    }
}

/// How many bytes from the beginning are letters that stand for themselves.
pub(super) fn plain(bytes: &[u8]) -> usize {
    /// The upper bit of the first byte in eight that is a sign below the space, a quote or a backslash, and of
    /// some behind it.
    fn others(eight: u64) -> u64 {
        const EACH: u64 = 0x0101_0101_0101_0101;
        let is = |b: u8| {
            let same = eight ^ (EACH * u64::from(b));
            same.wrapping_sub(EACH) & !same
        };
        let below = eight.wrapping_sub(EACH * 0x20) & !eight;
        (below | is(b'"') | is(b'\\')) & (EACH << 7)
    }
    let mut at = 0;
    while let Some(eight) = bytes[at..].first_chunk() {
        let others = others(u64::from_le_bytes(*eight));
        if others != 0 {
            return at + others.trailing_zeros() as usize / 8;
        }
        at += 8;
    }
    let rest = bytes[at..].iter();
    at + rest
        .take_while(|b| **b >= b' ' && **b != b'"' && **b != b'\\')
        .count()
}
