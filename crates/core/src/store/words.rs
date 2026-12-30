//! How rows are written: numbers and texts one after the other, each with the number of its place, so that a
//! later version may add places and an earlier one passes over them.

use super::tables::{Text, NOT_YET};

/// Proves that bytes are the ones that were written: goes on from `sum`.
pub(super) fn check(mut sum: u64, bytes: &[u8]) -> u64 {
    if cfg!(fuzzing) {
        return 0;
    }
    // (Every step can be undone: so no single change in what is read leaves the sum as it is.)
    const BY: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut step = |word: u64| {
        sum = (sum ^ word).wrapping_mul(BY);
        sum ^= sum >> 29;
    };
    step(bytes.len() as u64);
    let (words, rest) = bytes.as_chunks::<8>();
    words
        .iter()
        .for_each(|word| step(u64::from_le_bytes(*word)));
    let mut last = [0; 8];
    last[..rest.len()].copy_from_slice(rest);
    step(u64::from_le_bytes(last));
    step(BY);
    sum
}

/// Rows on their way to the file.
#[derive(Default)]
pub(super) struct Words(pub Vec<u8>);
impl Words {
    fn whole(&mut self, mut v: u64) {
        while v >= 128 {
            self.0.push(v as u8 | 128);
            v >>= 7;
        }
        self.0.push(v as u8);
    }
    fn place(&mut self, place: u8, kind: u8) {
        self.0.push(place << 2 | kind);
    }
    /// (Nothing is what stands in a place that is not written.)
    pub fn number(&mut self, place: u8, v: i64) {
        if v != 0 {
            self.maybe(place, Some(v));
        }
    }
    pub fn maybe(&mut self, place: u8, v: Option<i64>) {
        if let Some(v) = v {
            self.place(place, 0);
            self.whole((v << 1 ^ v >> 63) as u64);
        }
    }
    pub fn text(&mut self, place: u8, text: &str) {
        self.place(place, 1);
        self.whole(text.len() as u64);
        self.0.extend_from_slice(text.as_bytes());
    }
    pub fn maybe_text(&mut self, place: u8, text: Option<&str>) {
        if let Some(text) = text {
            self.text(place, text);
        }
    }
    /// A long text, which stands behind the rows of the same change.
    pub fn piece(&mut self, place: u8, text: Option<&Text>) {
        if let Some(text) = text {
            self.place(place, 2);
            self.whole(text.at & !NOT_YET);
            self.whole(u64::from(text.long));
            self.0.extend_from_slice(&text.check.to_le_bytes());
        }
    }
    /// A row: of which table, what becomes of it, and its places.
    pub fn row(&mut self, table: u8, act: u8, with: impl FnOnce(&mut Self)) {
        let mut row = Self::default();
        with(&mut row);
        self.0.extend([table, act]);
        self.whole(row.0.len() as u64);
        self.0.extend_from_slice(&row.0);
    }
}

/// What stands in a place.
#[derive(Clone, Copy)]
pub(super) enum Said<'a> {
    Number(i64),
    Text(&'a str),
    Piece(Text),
}
/// Reads what was written; whatever cannot be is the end.
pub(super) struct Reader<'a>(pub &'a [u8]);
impl<'a> Reader<'a> {
    fn some(&mut self, many: usize) -> Option<&'a [u8]> {
        let (some, rest) = self.0.split_at_checked(many)?;
        self.0 = rest;
        Some(some)
    }
    fn whole(&mut self) -> Option<u64> {
        let mut v = 0;
        for i in 0..10 {
            let byte = self.some(1)?[0];
            v |= u64::from(byte & 127).checked_shl(7 * i)?;
            if byte < 128 {
                return Some(v);
            }
        }
        None
    }
    /// The next row: its table, what becomes of it, and its places.
    pub fn row(&mut self) -> Option<(u8, u8, Reader<'a>)> {
        let head = self.some(2)?;
        let long = usize::try_from(self.whole()?).ok()?;
        Some((head[0], head[1], Reader(self.some(long)?)))
    }
}
impl<'a> Iterator for Reader<'a> {
    type Item = (u8, Said<'a>);
    fn next(&mut self) -> Option<Self::Item> {
        let head = self.some(1)?[0];
        let said = match head & 3 {
            0 => {
                let v = self.whole()?;
                Said::Number((v >> 1) as i64 ^ -((v & 1) as i64))
            }
            1 => {
                let long = usize::try_from(self.whole()?).ok()?;
                Said::Text(std::str::from_utf8(self.some(long)?).ok()?)
            }
            2 => Said::Piece(Text {
                at: self.whole()?,
                long: u32::try_from(self.whole()?).ok()?,
                check: u64::from_le_bytes(*self.some(8)?.first_chunk()?),
            }),
            _ => return None,
        };
        Some((head >> 2, said))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_read() {
        let mut words = Words::default();
        let numbers = [1, -1, 63, 64, -65, 1 << 40, i64::MIN, i64::MAX];
        let text = Text {
            at: 1 << 40,
            long: 70_000,
            check: u64::MAX - 5,
        };
        words.row(3, 1, |row| {
            for (i, v) in numbers.into_iter().enumerate() {
                row.number(i as u8, v);
            }
            row.number(20, 0);
            row.maybe(21, None);
            row.maybe(22, Some(0));
            row.text(30, "");
            row.maybe_text(31, Some("è lungo ".repeat(40).as_str()));
            row.piece(63, Some(&text));
        });
        words.row(9, 0, |_| {});
        let mut reader = Reader(&words.0);
        let (table, act, row) = reader.row().unwrap();
        assert_eq!((table, act), (3, 1));
        let mut places = 0;
        for (place, said) in row {
            places += 1;
            match (place, said) {
                (0..=7, Said::Number(v)) => assert_eq!(v, numbers[usize::from(place)]),
                (22, Said::Number(v)) => assert_eq!(v, 0),
                (30, Said::Text(v)) => assert_eq!(v, ""),
                (31, Said::Text(v)) => assert_eq!(v.len(), 9 * 40),
                (63, Said::Piece(v)) => assert_eq!(v, text),
                _ => panic!("{place}"),
            }
        }
        assert_eq!(places, 12);
        let (table, act, row) = reader.row().unwrap();
        assert_eq!((table, act, row.count()), (9, 0, 0));
        assert!(reader.row().is_none());
        // Cut anywhere, or with any byte changed, it ends somewhere and no worse.
        for cut in 0..words.0.len() {
            let mut reader = Reader(&words.0[..cut]);
            while let Some((_, _, row)) = reader.row() {
                row.for_each(drop);
            }
            let mut other = words.0.clone();
            other[cut] ^= 0x55;
            let mut reader = Reader(&other);
            while let Some((_, _, row)) = reader.row() {
                row.for_each(drop);
            }
        }
    }
    #[test]
    fn any_change_is_told_by_the_check() {
        let bytes: Vec<u8> = (0..100).collect();
        let right = check(1, &bytes);
        for i in 0..100 {
            for bit in 0..8 {
                let mut other = bytes.clone();
                other[i] ^= 1 << bit;
                assert_ne!(check(1, &other), right);
            }
            assert_ne!(check(1, &bytes[..i]), right);
        }
        assert_ne!(check(1, &[0; 8]), check(1, &[0; 16]));
        assert_ne!(check(1, &[]), check(2, &[]));
    }
}
