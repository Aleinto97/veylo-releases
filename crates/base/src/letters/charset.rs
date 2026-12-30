//! How letters were written before Unicode, as browsers read it (https://encoding.spec.whatwg.org).

use super::{four, two};
use std::collections::HashMap;

/// A way to write letters in one byte or two.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charset {
    Windows1250,
    Windows1251,
    Windows1252,
    Windows1253,
    Windows1254,
    Windows1255,
    Windows1256,
    Windows1257,
    Windows1258,
    /// Central European.
    Iso2,
    /// Baltic, the older one.
    Iso4,
    /// Baltic.
    Iso13,
    ShiftJis,
    EucKr,
    Gb18030,
    Big5,
}
use Charset::*;

/// Of each page the letters of its upper half, in the order they stand above.
static PAGES: &[u8] = include_bytes!("pages.bin");
/// The others by rows and places in them; nothing is 0.
static JIS: &[u8] = include_bytes!("jis0208.bin");
static KOREAN: &[u8] = include_bytes!("euc-kr.bin");
static CHINESE: &[u8] = include_bytes!("gb18030.bin");
/// Where letters begin that follow each other, by the number four bytes make, and the first one.
static CHINESE_RANGES: &[u8] = include_bytes!("gb18030-ranges.bin");
/// Behind it a bit for each: whether it is one of those beyond the first 65,536.
static TAIWANESE: &[u8] = include_bytes!("big5.bin");
const TAIWANESE_LONG: usize = 19_782;

/// A letter of a table.
fn letter(table: &[u8], at: usize) -> Option<char> {
    let there = at < table.len() / 2;
    let v = there.then(|| two(table, at)).filter(|v| *v != 0)?;
    char::from_u32(v.into())
}

/// What some bytes say: a letter or two, and how many bytes they are. `None`: nothing; so many are passed over.
type Read = (Option<(char, Option<char>)>, usize);
fn one(c: Option<char>, long: usize) -> Read {
    (c.map(|c| (c, None)), long)
}

impl Charset {
    pub fn name(self) -> &'static str {
        match self {
            Windows1250 => "windows-1250",
            Windows1251 => "windows-1251",
            Windows1252 => "windows-1252",
            Windows1253 => "windows-1253",
            Windows1254 => "windows-1254",
            Windows1255 => "windows-1255",
            Windows1256 => "windows-1256",
            Windows1257 => "windows-1257",
            Windows1258 => "windows-1258",
            Iso2 => "ISO-8859-2",
            Iso4 => "ISO-8859-4",
            Iso13 => "ISO-8859-13",
            ShiftJis => "Shift_JIS",
            EucKr => "EUC-KR",
            Gb18030 => "gb18030",
            Big5 => "Big5",
        }
    }
    /// The text of some bytes, with `\u{fffd}` for what says nothing.
    pub fn decode(self, bytes: &[u8]) -> String {
        let mut out = String::with_capacity(bytes.len() + bytes.len() / 2);
        self.read_all(bytes, |c| {
            out.push(c.unwrap_or('\u{fffd}'));
            true
        });
        out
    }
    /// The text of some bytes, if all of them say something.
    pub fn decode_strictly(self, bytes: &[u8]) -> Option<String> {
        let mut out = String::with_capacity(bytes.len() + bytes.len() / 2);
        self.read_all(bytes, |c| {
            out.extend(c);
            c.is_some()
        })
        .then_some(out)
    }
    /// The bytes of a text, if it can be written so. (Slowly: all that can be is read first.)
    pub fn encode(self, text: &str) -> Option<Vec<u8>> {
        let single = (0x80..=0xff).map(|b| vec![b]);
        let double = (0x81..=0xfe).flat_map(|a| (0x31..=0xfe).map(move |b| vec![a, b]));
        let mut known = HashMap::new();
        for bytes in single.chain(double.filter(|_| self as usize > Iso13 as usize)) {
            if let (Some((c, None)), long) = self.next(&bytes) {
                if long == bytes.len() {
                    known.entry(c).or_insert(bytes);
                }
            }
        }
        let mut out = Vec::new();
        for c in text.chars() {
            match c.is_ascii() {
                true => out.push(c as u8),
                false => out.extend(known.get(&c)?),
            }
        }
        Some(out)
    }

    /// Hands over every letter, and nothing for what is none, until `with` has enough: whether it never had.
    fn read_all(self, bytes: &[u8], mut with: impl FnMut(Option<char>) -> bool) -> bool {
        let mut left = bytes;
        while let Some(first) = left.first() {
            if first.is_ascii() {
                left = &left[1..];
                if !with(Some(char::from(*first))) {
                    return false;
                }
                continue;
            }
            let (letters, long) = self.next(left);
            left = &left[long..];
            let more = match letters {
                Some((c, None)) => with(Some(c)),
                Some((c, second)) => with(Some(c)) && with(second),
                None => with(None),
            };
            if !more {
                return false;
            }
        }
        true
    }
    /// What the first bytes say; the first one is above the plain letters.
    fn next(self, bytes: &[u8]) -> Read {
        let first = bytes[0];
        let page = self as usize;
        if page <= Iso13 as usize {
            return one(letter(PAGES, page * 128 + usize::from(first - 0x80)), 1);
        }
        let Some(second) = bytes.get(1).copied() else {
            return self.alone(first);
        };
        let (lead, trail) = (usize::from(first), usize::from(second));
        // (A plain letter that belongs to nothing is still one.)
        let none = one(None, if second.is_ascii() { 1 } else { 2 });
        match self {
            ShiftJis => {
                if !matches!(first, 0x81..=0x9f | 0xe0..=0xfc) {
                    return self.alone(first);
                }
                if !matches!(second, 0x40..=0x7e | 0x80..=0xfc) {
                    return none;
                }
                let lead = lead - if first < 0xa0 { 0x81 } else { 0xc1 };
                let at = lead * 188 + trail - if second < 0x7f { 0x40 } else { 0x41 };
                // (Some rows were left to everybody's own letters.)
                let own = (8836..=10715).contains(&at);
                let c = if own {
                    char::from_u32(0xe000 - 8836 + at as u32)
                } else {
                    letter(JIS, at)
                };
                c.map_or(none, |c| one(Some(c), 2))
            }
            EucKr => {
                if !matches!(first, 0x81..=0xfe) {
                    return self.alone(first);
                }
                let at = (0x41..=0xfe)
                    .contains(&second)
                    .then(|| (lead - 0x81) * 190 + trail - 0x41);
                at.and_then(|at| letter(KOREAN, at))
                    .map_or(none, |c| one(Some(c), 2))
            }
            Big5 => {
                if !matches!(first, 0x81..=0xfe) {
                    return self.alone(first);
                }
                if !matches!(second, 0x40..=0x7e | 0xa1..=0xfe) {
                    return none;
                }
                let at = (lead - 0x81) * 157 + trail - if second < 0x7f { 0x40 } else { 0x62 };
                // (Four signs are two letters.)
                let twofold = match at {
                    1133 => Some(('\u{ca}', '\u{304}')),
                    1135 => Some(('\u{ca}', '\u{30c}')),
                    1164 => Some(('\u{ea}', '\u{304}')),
                    1166 => Some(('\u{ea}', '\u{30c}')),
                    _ => None,
                };
                if let Some((c, mark)) = twofold {
                    return (Some((c, Some(mark))), 2);
                }
                let (table, beyond) = TAIWANESE.split_at(2 * TAIWANESE_LONG);
                let v = if at < TAIWANESE_LONG {
                    u32::from(two(table, at))
                } else {
                    0
                };
                let is_beyond = beyond
                    .get(at / 8)
                    .is_some_and(|bits| bits >> (at % 8) & 1 == 1);
                let c = char::from_u32(v | if is_beyond { 0x2_0000 } else { 0 });
                c.filter(|_| v != 0).map_or(none, |c| one(Some(c), 2))
            }
            _ => {
                if !matches!(first, 0x81..=0xfe) {
                    return self.alone(first);
                }
                if second.is_ascii_digit() {
                    return four_bytes(bytes);
                }
                if !matches!(second, 0x40..=0x7e | 0x80..=0xfe) {
                    return none;
                }
                let at = (lead - 0x81) * 190 + trail - if second < 0x7f { 0x40 } else { 0x41 };
                letter(CHINESE, at).map_or(none, |c| one(Some(c), 2))
            }
        }
    }
    /// What a byte says by itself.
    fn alone(self, b: u8) -> Read {
        one(
            match (self, b) {
                (ShiftJis, 0x80) => Some('\u{80}'),
                (ShiftJis, 0xa1..=0xdf) => char::from_u32(0xff61 - 0xa1 + u32::from(b)),
                (Gb18030, 0x80) => Some('€'),
                _ => None,
            },
            1,
        )
    }
}
/// Chinese of 2000 writes all other letters with four bytes.
fn four_bytes(bytes: &[u8]) -> Read {
    let Some([first, second, third, fourth]) = bytes.first_chunk() else {
        // (What is cut off says nothing, all of it together, if it could have gone on so.)
        let goes_on = bytes.get(2).is_none_or(|b| (0x81..=0xfe).contains(b));
        return one(None, if goes_on { bytes.len() } else { 1 });
    };
    if !(0x81..=0xfe).contains(third) || !fourth.is_ascii_digit() {
        return one(None, 1);
    }
    let digit = |b: &u8, from: u8| u32::from(b - from);
    let at = ((digit(first, 0x81) * 10 + digit(second, b'0')) * 126 + digit(third, 0x81)) * 10
        + digit(fourth, b'0');
    let c = match at {
        7457 => Some('\u{e7c7}'),
        39_420..189_000 | 1_237_576.. => None,
        _ => {
            let row = super::row(CHINESE_RANGES, 2, at).unwrap_or(0);
            char::from_u32(four(CHINESE_RANGES, 2 * row + 1) + at - four(CHINESE_RANGES, 2 * row))
        }
    };
    one(c, 4)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::inflate::crc_from;

    /// Each with a sum over all it was read as when every byte of it was compared with the library of the browsers.
    const ALL: [(Charset, u32); 16] = [
        (Windows1250, 0xd389_788d),
        (Windows1251, 0x78d6_9014),
        (Windows1252, 0x1015_b55e),
        (Windows1253, 0x1a9d_fd7e),
        (Windows1254, 0x543a_dfc7),
        (Windows1255, 0xefdf_d861),
        (Windows1256, 0xb1e4_d4ac),
        (Windows1257, 0x1dda_922e),
        (Windows1258, 0x1465_6af5),
        (Iso2, 0x3957_9575),
        (Iso4, 0xb25d_7099),
        (Iso13, 0xfb3d_1723),
        (ShiftJis, 0x45d2_c053),
        (EucKr, 0xb257_8731),
        (Gb18030, 0x3b24_9b38),
        (Big5, 0x68e7_07a5),
    ];

    /// Every byte and every two of them, and all kinds of rubbish.
    #[test]
    fn all_bytes_are_read_as_ever() {
        let mut dice = 5u64;
        let mut below = |most: usize| {
            dice = dice
                .wrapping_mul(0x5851_f42d_4c95_7f2d)
                .wrapping_add(0x1405_7b7e_f767_814f);
            (dice >> 33) as usize % most
        };
        for (charset, proof) in ALL {
            let mut sum = 0;
            let mut read = |bytes: &[u8]| {
                let (text, strict) = (charset.decode(bytes), charset.decode_strictly(bytes));
                assert!(strict.as_ref().is_none_or(|strict| *strict == text));
                sum = crc_from(sum, text.as_bytes());
                sum = crc_from(sum, &[u8::from(strict.is_none()), 0]);
            };
            for a in 0..=255u8 {
                read(&[a]);
                for b in 0..=255u8 {
                    read(&[a, b]);
                    read(&[a, b, b'x']);
                }
            }
            for _ in 0..60_000 {
                let many = below(9);
                let kinds = [
                    0x30..0x3a,
                    0x40..0x7f,
                    0x80..0x100,
                    0x81..0xff,
                    0xa1..0xff,
                    0..0x100,
                ];
                let bytes: Vec<u8> = (0..many)
                    .map(|_| {
                        let kind = kinds[below(kinds.len())].clone();
                        (kind.start + below(kind.len())) as u8
                    })
                    .collect();
                read(&bytes);
            }
            assert_eq!(sum, proof, "{charset:?}");
        }
        let mut sum = 0;
        for at in (0..1_300_000u32).filter(|at| at % 7 == 0 || *at < 40_000) {
            let of = |by: u32, most: u32| (at / by % most) as u8;
            let bytes = [
                of(12600, 256).saturating_add(0x81),
                of(1260, 10) + 0x30,
                of(10, 126) + 0x81,
                of(1, 10) + 0x30,
            ];
            sum = crc_from(sum, Gb18030.decode(&bytes).as_bytes());
        }
        assert_eq!(sum, 0x1a4f_8f90);
    }
    #[test]
    fn a_text_is_written_and_read_again() {
        for (charset, text) in [
            (Windows1250, "Zażółć gęślą jaźń"),
            (Windows1251, "Привет, как дела?"),
            (Windows1254, "Günaydın, çok teşekkürler"),
            (ShiftJis, "こんにちは、テスト。ｱ"),
            (EucKr, "안녕하세요, 감사합니다."),
            (Gb18030, "你好，这是一个测试字幕。"),
            (Big5, "你好，這是一個測試字幕。"),
        ] {
            let bytes = charset.encode(text).unwrap();
            assert_eq!(charset.decode_strictly(&bytes).as_deref(), Some(text));
        }
        assert_eq!(Windows1252.encode("Привет"), None);
    }
}
