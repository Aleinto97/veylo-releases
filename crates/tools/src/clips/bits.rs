//! Bits one behind the other, the first the highest of its byte, and the tables their codes are taken from.

use std::collections::HashMap;

use veylo_base::error::{Context, Result};

#[derive(Default, Clone)]
pub struct Bits {
    pub all: Vec<bool>,
}
impl Bits {
    pub fn put(&mut self, many: u32, v: i64) {
        assert!(
            (0..1 << many).contains(&v),
            "{v} does not fit into {many} bits"
        );
        self.all.extend((0..many).rev().map(|at| v >> at & 1 == 1));
    }
    pub fn flag(&mut self, is: bool) {
        self.all.push(is);
    }
    pub fn code(&mut self, (many, code): (u32, u32)) {
        self.put(many, code.into());
    }
    pub fn whole(&mut self) {
        self.all.resize(self.all.len().next_multiple_of(8), false);
    }
    pub fn bytes(&self) -> Vec<u8> {
        let byte = |bits: &[bool]| {
            bits.iter()
                .enumerate()
                .fold(0, |all, (at, bit)| all | u8::from(*bit) << (7 - at))
        };
        self.all.chunks(8).map(byte).collect()
    }
}
/// A number as far from nothing as it is long: what comes behind its length.
pub fn signed(v: i32) -> (u32, i64) {
    let long = 32 - v.unsigned_abs().leading_zeros();
    let v = if v > 0 { v } else { v + (1 << long) - 1 };
    (long, v.into())
}

/// A table of a decoder's: how long each code is, the code, and what it stands for.
pub type Codes = HashMap<Vec<i32>, (u32, u32)>;
/// Reads one out of the decoder's own source, in its order.
pub fn table(source: &str, name: &str) -> Result<Vec<Vec<i32>>> {
    let find = || {
        let rest = &source[source.find(&format!("const {name}: "))?..];
        let rest = &rest[rest.find(" = [")? + 4..];
        Some(&rest[..rest.find("];")?])
    };
    let body = find().with_context(|| format!("no table {name}"))?;
    // (What a line is about may stand behind it.)
    let lines = body
        .lines()
        .map(|line| line.split("//").next().unwrap_or_default());
    let body: String = lines.collect();
    let rows = body.split('(').skip(1).map(|row| {
        let row = row.split(')').next().unwrap_or_default();
        let numbers = row.split(|c: char| !c.is_ascii_digit() && c != '-');
        numbers.filter_map(|number| number.parse().ok()).collect()
    });
    Ok(rows.collect())
}
pub fn codes(source: &str, name: &str) -> Result<Codes> {
    let rows = table(source, name)?.into_iter();
    let rows = rows.map(|row| (row[2..].to_vec(), (row[0] as u32, row[1] as u32)));
    Ok(rows.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_are_written_from_the_left() {
        let mut bits = Bits::default();
        bits.put(3, 0b101);
        bits.code((2, 1));
        assert_eq!(bits.bytes(), [0b1010_1000]);
        bits.whole();
        bits.flag(true);
        assert_eq!(bits.bytes(), [0b1010_1000, 0x80]);
        assert_eq!((signed(5), signed(-5), signed(0)), ((3, 5), (3, 2), (0, 0)));
    }
    #[test]
    fn a_table_is_read() {
        let source =
            "const A: [(u8, u16, i8); 2] = [\n    (1, 1, 0), // (one)\n    (2, 3, -4),\n];\n";
        let codes = codes(source, "A").unwrap();
        assert_eq!((codes[&vec![0]], codes[&vec![-4]]), ((1, 1), (2, 3)));
        assert!(super::codes(source, "B").is_err());
    }
}
