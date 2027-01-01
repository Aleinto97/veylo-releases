//! A typeface's file: tables by their names, whose numbers begin with the highest byte.

use std::collections::BTreeMap;

use veylo_base::error::{Context, Result};

/// Reads numbers from a table. What is past its end is an error, and not nothing.
#[derive(Clone, Copy)]
pub struct Table<'a>(pub &'a [u8]);
impl<'a> Table<'a> {
    fn some<const N: usize>(self, at: usize) -> Result<[u8; N]> {
        let some = self.0.get(at..).and_then(|rest| rest.first_chunk());
        some.copied().context("a table that is cut off")
    }
    pub fn u8(self, at: usize) -> Result<u8> {
        self.some::<1>(at).map(|[byte]| byte)
    }
    pub fn u16(self, at: usize) -> Result<u16> {
        self.some(at).map(u16::from_be_bytes)
    }
    pub fn i16(self, at: usize) -> Result<i16> {
        self.some(at).map(i16::from_be_bytes)
    }
    pub fn u32(self, at: usize) -> Result<usize> {
        self.some(at).map(|four| u32::from_be_bytes(four) as usize)
    }
    /// Sixteen bits before the point, or two of them.
    pub fn fixed(self, at: usize) -> Result<f64> {
        self.some(at)
            .map(|four| f64::from(i32::from_be_bytes(four)) / 65536.)
    }
    pub fn f2dot14(self, at: usize) -> Result<f64> {
        self.i16(at).map(|v| f64::from(v) / 16384.)
    }
    pub fn at(self, at: usize) -> Result<Self> {
        self.0
            .get(at..)
            .map(Self)
            .context("a table that is cut off")
    }
    /// What an offset of two bytes leads to; nothing where it is none.
    pub fn to(self, at: usize) -> Result<Option<Self>> {
        match self.u16(at)? {
            0 => Ok(None),
            offset => self.at(offset.into()).map(Some),
        }
    }
    pub fn numbers(self, at: usize, many: usize) -> Result<Vec<u16>> {
        (0..many).map(|i| self.u16(at + 2 * i)).collect()
    }
}

pub type Tables = BTreeMap<[u8; 4], Vec<u8>>;
pub fn read(file: &[u8]) -> Result<Tables> {
    let all = Table(file);
    let many = usize::from(all.u16(4)?);
    let one = |at: usize| {
        let (from, long) = (all.u32(at + 8)?, all.u32(at + 12)?);
        let table = file
            .get(from..from + long)
            .context("a table that is cut off")?;
        Ok((all.some(at)?, table.to_vec()))
    };
    (0..many).map(|i| one(12 + 16 * i)).collect()
}
/// The sum of a table's numbers of four bytes.
fn sum(table: &[u8]) -> u32 {
    let four = |bytes: &[u8]| {
        let mut four = [0; 4];
        four[..bytes.len()].copy_from_slice(bytes);
        u32::from_be_bytes(four)
    };
    table
        .chunks(4)
        .fold(0, |sum, bytes| sum.wrapping_add(four(bytes)))
}
pub fn write(mut tables: Tables) -> Vec<u8> {
    // (The sum of the whole file is worked out without the place it stands in.)
    if let Some(head) = tables.get_mut(b"head") {
        head[8..12].fill(0);
    }
    let many = tables.len() as u16;
    let log = many.ilog2() as u16;
    let mut file = Out(0x0001_0000_u32.to_be_bytes().to_vec());
    for v in [many, 16 << log, log, 16 * (many - (1 << log))] {
        file.u16(v);
    }
    let (mut at, mut head) = (12 + 16 * usize::from(many), 0);
    for (name, table) in &tables {
        file.0.extend(name);
        file.0.extend(sum(table).to_be_bytes());
        file.0.extend((at as u32).to_be_bytes());
        file.0.extend((table.len() as u32).to_be_bytes());
        if name == b"head" {
            head = at;
        }
        at += table.len().next_multiple_of(4);
    }
    for table in tables.values() {
        file.0.extend(table);
        file.0.resize(file.0.len().next_multiple_of(4), 0);
    }
    let whole = 0xb1b0_afba_u32.wrapping_sub(sum(&file.0));
    file.0[head + 8..head + 12].copy_from_slice(&whole.to_be_bytes());
    file.0
}

/// Writes a table: numbers, and offsets to parts that follow once it is known how long it is.
#[derive(Default, Clone)]
pub struct Out(pub Vec<u8>);
impl Out {
    pub fn u16(&mut self, v: u16) {
        self.0.extend(v.to_be_bytes());
    }
    pub fn i16(&mut self, v: i16) {
        self.0.extend(v.to_be_bytes());
    }
    pub fn count(&mut self, all: &[impl Sized]) {
        self.u16(all.len() as u16);
    }
}
/// A table with parts behind it, each named by its offset in two bytes; what is the same stands there once.
#[derive(Default)]
pub struct WithParts {
    pub head: Out,
    parts: Vec<(usize, Vec<u8>)>,
}
impl WithParts {
    /// An offset stands here.
    pub fn part(&mut self, part: Option<Vec<u8>>) {
        if let Some(part) = part {
            self.parts.push((self.head.0.len(), part));
        }
        self.head.u16(0);
    }
    pub fn end(self) -> Result<Vec<u8>> {
        let (mut out, mut known) = (self.head.0, BTreeMap::new());
        for (place, part) in self.parts {
            let at = match known.get(&part) {
                Some(at) => *at,
                None => {
                    let at = out.len();
                    out.extend(&part);
                    known.insert(part, at);
                    at
                }
            };
            let at = u16::try_from(at)
                .ok()
                .context("a table whose parts lie too far")?;
            out[place..place + 2].copy_from_slice(&at.to_be_bytes());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_comes_back() {
        let tables = Tables::from([(*b"head", vec![1; 54]), (*b"abcd", vec![2; 5])]);
        let file = write(tables.clone());
        assert_eq!(sum(&file), 0xb1b0_afba);
        let mut back = read(&file).unwrap();
        assert_eq!(back[b"abcd"], tables[b"abcd"]);
        back.get_mut(b"head").unwrap()[8..12].fill(1);
        assert_eq!(back, tables);
        assert!(read(&file[..40]).is_err());
    }
    #[test]
    fn the_same_part_stands_there_once() {
        let mut table = WithParts::default();
        for part in [Some(vec![1, 2]), None, Some(vec![1, 2]), Some(vec![3])] {
            table.part(part);
        }
        assert_eq!(table.end().unwrap(), [0, 8, 0, 0, 0, 8, 0, 10, 1, 2, 3]);
    }
}
