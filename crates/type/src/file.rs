//! A typeface's file: tables of numbers, the largest byte first, read where they lie.
//!
//! Such files come from the system, and from nobody else; still nothing in them is taken for granted: whatever is
//! not there reads as nothing.

use std::ops::Range;
use std::sync::Arc;

/// The bytes of a file, wherever they are kept.
pub type Data = Arc<dyn AsRef<[u8]> + Send + Sync>;

/// Numbers in a table, by the place of their first byte.
pub trait Numbers {
    fn from(&self, at: usize) -> Option<&[u8]>;
    fn part(&self, at: usize, long: usize) -> Option<&[u8]>;
    fn u8(&self, at: usize) -> Option<u8>;
    fn u16(&self, at: usize) -> Option<u16>;
    fn u24(&self, at: usize) -> Option<u32>;
    fn u32(&self, at: usize) -> Option<u32>;
    fn i8(&self, at: usize) -> Option<i8> {
        self.u8(at).map(u8::cast_signed)
    }
    fn i16(&self, at: usize) -> Option<i16> {
        self.u16(at).map(u16::cast_signed)
    }
    fn i32(&self, at: usize) -> Option<i32> {
        self.u32(at).map(u32::cast_signed)
    }
    /// A place that is itself written in the table; none if it is zero.
    fn to16(&self, at: usize) -> Option<&[u8]> {
        let to = self.u16(at).filter(|to| *to != 0)?;
        self.from(usize::from(to))
    }
    fn to24(&self, at: usize) -> Option<&[u8]> {
        let to = self.u24(at).filter(|to| *to != 0)?;
        self.from(to as usize)
    }
    fn to32(&self, at: usize) -> Option<&[u8]> {
        let to = self.u32(at).filter(|to| *to != 0)?;
        self.from(to as usize)
    }
    /// Two bytes with fourteen of them after the point.
    fn f2dot14(&self, at: usize) -> Option<f32> {
        self.i16(at).map(|v| f32::from(v) / 16384.)
    }
    /// Four bytes with half of them after the point.
    fn fixed(&self, at: usize) -> Option<f32> {
        self.i32(at).map(|v| v as f32 / 65536.)
    }
}
impl Numbers for [u8] {
    fn from(&self, at: usize) -> Option<&[u8]> {
        self.get(at..)
    }
    fn part(&self, at: usize, long: usize) -> Option<&[u8]> {
        self.get(at..at.checked_add(long)?)
    }
    fn u8(&self, at: usize) -> Option<u8> {
        self.get(at).copied()
    }
    #[inline]
    fn u16(&self, at: usize) -> Option<u16> {
        let bytes = self.get(at..)?.first_chunk()?;
        Some(u16::from_be_bytes(*bytes))
    }
    fn u24(&self, at: usize) -> Option<u32> {
        let [a, b, c] = *self.get(at..)?.first_chunk()?;
        Some(u32::from_be_bytes([0, a, b, c]))
    }
    #[inline]
    fn u32(&self, at: usize) -> Option<u32> {
        let bytes = self.get(at..)?.first_chunk()?;
        Some(u32::from_be_bytes(*bytes))
    }
}

/// Where the tables of one typeface are in its file.
#[derive(Clone, Default, Debug)]
pub struct Tables(Vec<([u8; 4], Range<usize>)>);
impl Tables {
    /// Of a file that holds one typeface, or of one of several in it.
    pub fn read(file: &[u8], index: u32) -> Option<Self> {
        let start = match file.part(0, 4)? {
            b"ttcf" => {
                let place = (index < file.u32(8)?).then(|| 12 + 4 * index as usize)?;
                file.u32(place)? as usize
            }
            _ if index != 0 => return None,
            _ => 0,
        };
        let head = file.from(start)?;
        if !matches!(head.part(0, 4)?, [0, 1, 0, 0] | b"OTTO" | b"true" | b"typ1") {
            return None;
        }
        let many = usize::from(head.u16(4)?);
        let table = |i: usize| {
            let row = head.part(12 + 16 * i, 16)?;
            let name = *row.first_chunk()?;
            let (at, long) = (row.u32(8)? as usize, row.u32(12)? as usize);
            // (One that goes on after the end of the file ends there.)
            let end = at.checked_add(long)?.min(file.len());
            (at < end).then_some((name, at..end))
        };
        Some(Self((0..many).filter_map(table).collect()))
    }
    pub fn place(&self, name: &[u8; 4]) -> Option<Range<usize>> {
        let of = |(its, _): &&([u8; 4], _)| its == name;
        self.0.iter().find(of).map(|(_, place)| place.clone())
    }
}
/// How many typefaces a file holds.
pub fn many(file: &[u8]) -> u32 {
    match file.part(0, 4) {
        Some(b"ttcf") => file.u32(8).unwrap_or(0).min(4096),
        Some(_) => 1,
        None => 0,
    }
}
