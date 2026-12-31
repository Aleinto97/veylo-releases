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
