//! What a server answers, byte by byte (RFC 9112), as leniently as browsers read it.

use crate::header::{
    HeaderMap, HeaderName, HeaderValue, CONNECTION, CONTENT_LENGTH, TRANSFER_ENCODING,
};
use crate::{Method, StatusCode};
use std::io::{self, ErrorKind};

/// No honest answer has more before its body.
const HEAD_LIMIT: usize = 256 << 10;
const HEADERS_LIMIT: usize = 1000;
/// In front of a piece of a body stands how long it is, and nobody has more to say there.
const LINE_LIMIT: usize = 8 << 10;

/// Where an answer comes from.
pub(crate) trait Incoming {
    /// What came already and nobody took.
    fn here(&self) -> &[u8];
    /// So much of [`Self::here`] was taken.
    fn took(&mut self, count: usize);
    /// Waits for more to come here. None: that was all.
    fn more(&mut self) -> io::Result<usize>;
    /// The next bytes. None: that was all.
    fn read(&mut self, into: &mut [u8]) -> io::Result<usize>;
}

/// What stands before the body.
#[derive(Debug)]
pub(crate) struct Head {
    pub status: StatusCode,
    pub headers: HeaderMap,
    /// Whether the server speaks HTTP/1.1, and not an older one.
    is_new: bool,
}
fn bad(why: &'static str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, why)
}

/// Reads up to the body. (Nothing came at all: an error of the kind `ConnectionAborted`.)
pub(crate) fn read_head(from: &mut impl Incoming) -> io::Result<Head> {
    let (mut looked, mut skipped) = (0, 0);
    loop {
        // (Empty lines in front of all are nothing.)
        let here = from.here();
        let empty = here.iter().take_while(|b| matches!(b, b'\r' | b'\n'));
        let empty = if looked == 0 { empty.count() } else { 0 };
        from.took(empty);
        skipped += empty;
        let here = from.here();
        if let Some(end) = end_of_head(here, looked) {
            let head = Head::read(&here[..end])?;
            from.took(end);
            // (A server may say that the answer is on its way.)
            match head.status.as_u16() {
                101 => return Err(bad("the server speaks something else")),
                100..=199 => {}
                _ => return Ok(head),
            }
            (looked, skipped) = (0, skipped + end);
            continue;
        }
        looked = here.len();
        if looked + skipped > HEAD_LIMIT {
            return Err(bad("too much in front of the answer"));
        }
        if from.more()? == 0 {
            return Err(match looked + skipped {
                0 => ErrorKind::ConnectionAborted.into(),
                _ => ErrorKind::UnexpectedEof.into(),
            });
        }
    }
}
/// Behind the empty line that ends it, if that is there. (What was looked at already has none.)
fn end_of_head(bytes: &[u8], looked: usize) -> Option<usize> {
    let is_end = |at: &usize| {
        let before = &bytes[..*at];
        let before = before.strip_suffix(b"\r").unwrap_or(before);
        bytes[*at] == b'\n' && before.ends_with(b"\n")
    };
    (looked.saturating_sub(2)..bytes.len())
        .find(is_end)
        .map(|at| at + 1)
}
impl Head {
    fn read(bytes: &[u8]) -> io::Result<Self> {
        let lines = bytes.split(|b| *b == b'\n');
        let mut lines = lines.map(|line| line.strip_suffix(b"\r").unwrap_or(line));
        let first = lines.next().unwrap_or_default();
        let (is_new, status) = first_line(first).ok_or(bad("that is no answer of HTTP"))?;
        let mut headers: Vec<(HeaderName, Vec<u8>)> = Vec::new();
        for line in lines.take_while(|line| !line.is_empty()) {
            if let (Some(b' ' | b'\t'), Some((_, value))) = (line.first(), headers.last_mut()) {
                // What it says goes on in a second line.
                value.push(b' ');
                value.extend_from_slice(line.trim_ascii());
                continue;
            }
            // (What is no header is none: browsers read on, too.)
            let mut parts = line.splitn(2, |b| *b == b':');
            let (name, value) = (parts.next().unwrap_or_default(), parts.next());
            let name = HeaderName::from_bytes(name.trim_ascii_end());
            if let (Ok(name), Some(value)) = (name, value) {
                if headers.len() == HEADERS_LIMIT {
                    return Err(bad("too many headers"));
                }
                headers.push((name, value.trim_ascii().to_vec()));
            }
        }
        let read = headers.into_iter();
        let read =
            read.filter_map(|(name, value)| Some((name, HeaderValue::from_bytes(&value).ok()?)));
        Ok(Self {
            status,
            headers: read.collect(),
            is_new,
        })
    }
    /// Whether another request can follow the answer to this one.
    pub fn keeps_open(&self) -> bool {
        let says = |what: &str| {
            let mut all = self.headers.get_all(CONNECTION);
            all.any(|value| words(value).any(|word| word.eq_ignore_ascii_case(what)))
        };
        !says("close") && (self.is_new || says("keep-alive"))
    }
}
/// The version (whether it is 1.1) and the number.
fn first_line(line: &[u8]) -> Option<(bool, StatusCode)> {
    let line = line.strip_prefix(b"HTTP/1.")?;
    let (version, rest) = line.split_first()?;
    let rest = rest.strip_prefix(b" ")?.trim_ascii_start();
    let (code, rest) = rest.split_at_checked(3)?;
    if !version.is_ascii_digit() || !matches!(rest.first(), None | Some(b' ')) {
        return None;
    }
    let digit = |b: &u8| b.is_ascii_digit().then(|| u16::from(b - b'0'));
    let code = code
        .iter()
        .try_fold(0, |sum, b| Some(sum * 10 + digit(b)?))?;
    (code >= 100).then_some((*version != b'0', StatusCode::new(code)))
}
/// What stands between the commas.
fn words(value: &HeaderValue) -> impl Iterator<Item = &str> {
    let text = std::str::from_utf8(value.as_bytes()).unwrap_or_default();
    text.split(',').map(str::trim)
}

/// Where a body ends.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    /// After so many bytes.
    Length(u64),
    Pieces(Piece),
    /// With the from.
    Close,
}
/// Where one stands in a body that comes in pieces, each with its length in front.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Piece {
    /// In front of the first one, or behind one: then the line ends first.
    Front {
        is_first: bool,
    },
    /// So much of it is still to come.
    Within(u64),
    /// Behind the last one there may be more headers. So many bytes of them were read.
    Behind(usize),
    End,
}
impl Frame {
    pub fn of(method: Method, head: &Head) -> io::Result<Self> {
        if method == Method::HEAD || matches!(head.status.as_u16(), 204 | 304) {
            return Ok(Self::Length(0));
        }
        let coded = head.headers.get_all(TRANSFER_ENCODING);
        if let Some(last) = coded.last() {
            // (Another coding below it is one nobody asked for.)
            return match words(last).last() {
                Some(word) if word.eq_ignore_ascii_case("chunked") => {
                    Ok(Self::Pieces(Piece::Front { is_first: true }))
                }
                _ => Ok(Self::Close),
            };
        }
        let mut length = None;
        for value in head.headers.get_all(CONTENT_LENGTH).flat_map(words) {
            let is_number = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
            let said = value.parse::<u64>().ok().filter(|_| is_number);
            let said = said.ok_or(bad("no length of an answer"))?;
            if length.is_some_and(|length| length != said) {
                return Err(bad("two lengths of one answer"));
            }
            length = Some(said);
        }
        Ok(length.map_or(Self::Close, Self::Length))
    }
    /// How long the body is, if that is known. (Before it is read.)
    pub fn length(self) -> Option<u64> {
        match self {
            Self::Length(length) => Some(length),
            _ => None,
        }
    }
    pub fn is_done(self) -> bool {
        matches!(self, Self::Length(0) | Self::Pieces(Piece::End))
    }
    /// The next bytes of the body. None: that was all.
    pub fn read(&mut self, from: &mut impl Incoming, into: &mut [u8]) -> io::Result<usize> {
        if into.is_empty() {
            return Ok(0);
        }
        loop {
            match self {
                Self::Length(0) | Self::Pieces(Piece::End) => return Ok(0),
                Self::Close => return from.read(into),
                Self::Length(left) | Self::Pieces(Piece::Within(left)) => {
                    let most = usize::try_from(*left).unwrap_or(usize::MAX).min(into.len());
                    let count = from.read(&mut into[..most])?;
                    if count == 0 {
                        return Err(ErrorKind::UnexpectedEof.into());
                    }
                    *left -= count as u64;
                    if let Self::Pieces(piece @ Piece::Within(0)) = self {
                        *piece = Piece::Front { is_first: false };
                    }
                    return Ok(count);
                }
                Self::Pieces(piece) => piece.step(from)?,
            }
        }
    }
    /// Whether all that is left of the body is here already.
    pub fn is_here(self, from: &impl Incoming) -> bool {
        matches!(self, Self::Length(left) if left <= from.here().len() as u64)
    }
    /// Goes past the end of the body if it is here already, and says whether it is done.
    pub fn is_done_by_now(&mut self, from: &mut impl Incoming) -> bool {
        while let Self::Pieces(piece @ (Piece::Front { .. } | Piece::Behind(_))) = self {
            if !from.here().contains(&b'\n') || piece.step(from).is_err() {
                break;
            }
        }
        self.is_done()
    }
}
impl Piece {
    /// Reads the line that comes next.
    fn step(&mut self, from: &mut impl Incoming) -> io::Result<()> {
        let mut looked = 0;
        let end = loop {
            let here = from.here();
            if let Some(at) = here[looked..].iter().position(|b| *b == b'\n') {
                break looked + at + 1;
            }
            looked = here.len();
            if looked > LINE_LIMIT {
                return Err(bad("too much between the pieces of an answer"));
            }
            if from.more()? == 0 {
                return Err(ErrorKind::UnexpectedEof.into());
            }
        };
        let line = from.here()[..end].trim_ascii();
        let is_empty = line.is_empty();
        let next = match *self {
            Self::Front { is_first: false } if is_empty => Self::Front { is_first: true },
            Self::Front { is_first: true } => match length_in_front(line) {
                Some(0) => Self::Behind(0),
                Some(length) => Self::Within(length),
                None => return Err(bad("a piece without a length")),
            },
            Self::Behind(_) if is_empty => Self::End,
            Self::Behind(read) if read + end <= HEAD_LIMIT => Self::Behind(read + end),
            _ => return Err(bad("a piece that does not end where it should")),
        };
        from.took(end);
        *self = next;
        Ok(())
    }
}
fn length_in_front(line: &[u8]) -> Option<u64> {
    let digits = line.split(|b| *b == b';').next()?.trim_ascii();
    let text = std::str::from_utf8(digits).ok()?;
    let is_number = !digits.is_empty() && digits.iter().all(u8::is_ascii_hexdigit);
    u64::from_str_radix(text, 16).ok().filter(|_| is_number)
}
