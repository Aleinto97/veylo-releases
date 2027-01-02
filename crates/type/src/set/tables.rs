//! What rules are written with: sets of glyphs, and glyphs in sorts.

use crate::file::Numbers;
use crate::letters::first;
use crate::set::row::{BASE, LIGATURE, MARK};

/// The place of a glyph in a set; none if it is not in it.
pub fn covered(table: &[u8], glyph: u16) -> Option<usize> {
    let many = usize::from(table.u16(2)?);
    match table.u16(0)? {
        1 => {
            let i = first(many, |i| {
                table.u16(4 + 2 * i).is_some_and(|its| its >= glyph)
            })?;
            (table.u16(4 + 2 * i)? == glyph).then_some(i)
        }
        2 => {
            let i = first(many, |i| {
                table.u16(6 + 6 * i).is_some_and(|end| end >= glyph)
            })?;
            let by = glyph.checked_sub(table.u16(4 + 6 * i)?)?;
            Some(usize::from(table.u16(8 + 6 * i)?) + usize::from(by))
        }
        _ => None,
    }
}
/// The sort of a glyph; 0 for all that are in none.
pub fn sort(table: &[u8], glyph: u16) -> u16 {
    let sort = || match table.u16(0)? {
        1 => {
            let i = glyph.checked_sub(table.u16(2)?)?;
            (i < table.u16(4)?).then(|| table.u16(6 + 2 * usize::from(i)))?
        }
        2 => {
            let many = usize::from(table.u16(2)?);
            let i = first(many, |i| {
                table.u16(6 + 6 * i).is_some_and(|end| end >= glyph)
            })?;
            (table.u16(4 + 6 * i)? <= glyph).then(|| table.u16(8 + 6 * i))?
        }
        _ => None,
    };
    sort().unwrap_or(0)
}

/// Which glyphs may be meant at all: seen at a glance, and wrong only by saying yes too often.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Glance([u64; 2]);
impl Glance {
    pub const ALL: Self = Self([u64::MAX; 2]);
    pub fn may_have(&self, glyph: u16) -> bool {
        self.0[0] >> (glyph & 63) & self.0[1] >> (glyph >> 6 & 63) & 1 != 0
    }
    /// All of a set, unless there are more than `left` in it: then it may be any.
    pub fn add(&mut self, covered: &[u8], left: &mut usize) -> Option<()> {
        let many = usize::from(covered.u16(2)?);
        let is_listed = covered.u16(0)? == 1;
        for i in 0..many {
            let (from, to) = match is_listed {
                true => (covered.u16(4 + 2 * i)?, covered.u16(4 + 2 * i)?),
                false => (covered.u16(4 + 6 * i)?, covered.u16(6 + 6 * i)?),
            };
            let its = usize::from(to.saturating_sub(from)) + 1;
            if its > 1024 || its > *left {
                *self = Self::ALL;
                return Some(());
            }
            *left -= its;
            for glyph in from..=to {
                self.0[0] |= 1 << (glyph & 63);
                self.0[1] |= 1 << (glyph >> 6 & 63);
            }
        }
        Some(())
    }
}

/// The glyphs of a set, a bit for each from the first to the last, and how many there are before every 64th.
#[derive(Clone, Default, Debug)]
pub struct Bits {
    first: u16,
    words: Box<[(u64, u16)]>,
}
impl Bits {
    /// None for one that reaches over more than this: it would take more room than it is worth.
    const FAR: usize = 1 << 14;
    pub fn of(covered: &[u8]) -> Option<Self> {
        let many = usize::from(covered.u16(2)?);
        let is_listed = match covered.u16(0)? {
            1 => true,
            2 => false,
            _ => return None,
        };
        let row = |i: usize| match is_listed {
            true => Some([covered.u16(4 + 2 * i)?; 2]),
            false => Some([covered.u16(4 + 6 * i)?, covered.u16(6 + 6 * i)?]),
        };
        if many > Self::FAR || !(0..many).all(|i| row(i).is_some_and(|[from, to]| from <= to)) {
            return None;
        }
        let rows = (0..many).filter_map(row);
        let first = rows.clone().map(|[from, _]| from).min().unwrap_or(0);
        let last = rows.clone().map(|[_, to]| to).max().unwrap_or(0);
        let wide = usize::from(last - first) + 1;
        if wide > Self::FAR {
            return None;
        }
        let mut words = vec![(0_u64, 0_u16); wide.div_ceil(64)].into_boxed_slice();
        let mut before = None;
        let mut many = 0;
        for (i, [from, to]) in rows.enumerate() {
            // (Each where the table says it is: one that is out of order is looked up as ever.)
            let is_next = before.is_none_or(|before| before < from);
            if !is_next || !is_listed && covered.u16(8 + 6 * i) != Some(many) {
                return None;
            }
            many += to - from + 1;
            before = Some(to);
            for glyph in from - first..=to - first {
                words[usize::from(glyph / 64)].0 |= 1 << (glyph % 64);
            }
        }
        let mut sum = 0;
        for (bits, before) in &mut words {
            *before = sum;
            sum += bits.count_ones() as u16;
        }
        Some(Self { first, words })
    }
    /// The place of a glyph in the set, as [`covered`] says it.
    pub fn place(&self, glyph: u16) -> Option<usize> {
        let i = usize::from(glyph.wrapping_sub(self.first));
        let (bits, before) = self.words.get(i / 64)?;
        let its = 1 << (i % 64);
        let lower = (bits & (its - 1)).count_ones() as usize;
        (bits & its != 0).then(|| usize::from(*before) + lower)
    }
}
/// The sort of every glyph ([`sort`]), for the first `many` of them.
pub fn sorts(table: &[u8], many: u16) -> Box<[u16]> {
    let mut all = vec![0; usize::from(many)].into_boxed_slice();
    // (Only for what is in order: what is not is looked up as ever.)
    let mut last = None;
    let rows = usize::from(table.u16(2).unwrap_or(0));
    let is_plain = table.u16(0) == Some(2)
        && (0..rows).all(|i| {
            let row = (table.u16(4 + 6 * i), table.u16(6 + 6 * i));
            let (Some(from), Some(to)) = row else {
                return false;
            };
            let is_next = last.is_none_or(|last| last < from) && from <= to;
            last = Some(to);
            is_next
        });
    if is_plain {
        for i in 0..rows {
            let row = (
                table.u16(4 + 6 * i),
                table.u16(6 + 6 * i),
                table.u16(8 + 6 * i),
            );
            if let (Some(from), Some(to), Some(its)) = row {
                let end = (usize::from(to) + 1).min(all.len());
                if let Some(all) = all.get_mut(usize::from(from)..end) {
                    all.fill(its);
                }
            }
        }
    } else {
        for (glyph, its) in (0..many).zip(&mut all) {
            *its = sort(table, glyph);
        }
    }
    all
}

/// What each glyph is to the rules (`GDEF`).
#[derive(Clone, Copy, Default)]
pub struct Sorts<'a> {
    sorts: Option<&'a [u8]>,
    marks: Option<&'a [u8]>,
    sets: Option<&'a [u8]>,
}
impl<'a> Sorts<'a> {
    pub fn read(table: Option<&'a [u8]>) -> Self {
        let Some(table) = table else {
            return Self::default();
        };
        let has_sets = table.u32(0).is_some_and(|version| version >= 0x1_0002);
        Self {
            sorts: table.to16(4),
            marks: table.to16(10),
            sets: has_sets.then(|| table.to16(12)).flatten(),
        }
    }
    pub fn are_known(&self) -> bool {
        self.sorts.is_some()
    }
    pub fn props(&self, glyph: u16) -> u16 {
        match self.sorts.map_or(0, |sorts| sort(sorts, glyph)) {
            1 => BASE,
            2 => LIGATURE,
            3 => MARK | self.marks.map_or(0, |marks| sort(marks, glyph)) << 8,
            _ => 0,
        }
    }
    /// Whether a mark is in one of the sets that rules choose by.
    pub fn is_in_set(&self, set: u16, glyph: u16) -> bool {
        let is_in = || {
            let sets = self.sets?;
            let set = (set < sets.u16(2)?).then(|| sets.to32(4 + 4 * usize::from(set)))??;
            covered(set, glyph)
        };
        is_in().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(numbers: &[u16]) -> Vec<u8> {
        numbers.iter().flat_map(|n| n.to_be_bytes()).collect()
    }
    #[test]
    fn what_is_looked_up_at_once_is_what_is_looked_up() {
        let sets = [
            written(&[1, 4, 7, 9, 70, 200]),
            written(&[2, 3, 5, 8, 0, 64, 64, 4, 130, 260, 5]),
            written(&[1, 0]),
        ];
        for set in &sets {
            let bits = Bits::of(set).unwrap();
            for glyph in 0..400 {
                assert_eq!(bits.place(glyph), covered(set, glyph), "{set:?} {glyph}");
            }
        }
        // Too far apart, out of order, and not where it says.
        for other in [
            written(&[2, 1, 0, 65535, 0]),
            written(&[1, 3, 9, 4, 12]),
            written(&[2, 2, 5, 8, 0, 64, 64, 3]),
            written(&[1, 9, 4]),
        ] {
            assert!(Bits::of(&other).is_none(), "{other:?}");
        }
        let all = [
            written(&[1, 10, 3, 4, 5, 6]),
            written(&[2, 3, 5, 8, 1, 64, 64, 4, 130, 260, 5]),
            written(&[2, 2, 130, 260, 5, 5, 8, 1]),
            written(&[2, 3, 5, 8, 1, 7, 12, 4, 9]),
            written(&[3, 1, 1]),
        ];
        for table in &all {
            let sorts = sorts(table, 300);
            for glyph in 0..300 {
                assert_eq!(
                    sorts[usize::from(glyph)],
                    sort(table, glyph),
                    "{table:?} {glyph}"
                );
            }
        }
    }
}
