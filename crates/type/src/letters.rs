//! Which glyph a letter has (`cmap`).

use std::ops::Range;

use crate::file::Numbers;

/// Where in the table the letters are, and how they are written there.
#[derive(Clone, Debug)]
pub struct Letters {
    kind: u16,
    place: Range<usize>,
    /// Signs of a typeface that has nothing else: they are kept in a corner of Unicode that is anybody's.
    is_signs: bool,
    /// Which letters look another way when a sign after them says so.
    chosen: Option<usize>,
}
impl Letters {
    pub fn read(table: &[u8]) -> Option<Self> {
        let rows = usize::from(table.u16(2)?);
        let row = |i: usize| {
            let row = table.part(4 + 8 * i, 8)?;
            Some((row.u16(0)?, row.u16(2)?, row.u32(4)? as usize))
        };
        let rows: Vec<_> = (0..rows).filter_map(row).collect();
        let chosen = rows
            .iter()
            .find(|(system, way, at)| (*system, *way) == (0, 5) && table.u16(*at) == Some(14));
        // The whole of Unicode before its first plane, before signs.
        let worth = |system: u16, way: u16| match (system, way) {
            (3, 10) => 5,
            (0, 4 | 6) => 4,
            (3, 1) => 3,
            (0, 0..=3) => 2,
            (3, 0) => 1,
            _ => 0,
        };
        let known = rows.iter().filter(|(system, way, at)| {
            let is_known = matches!(table.u16(*at), Some(0 | 4 | 6 | 10 | 12 | 13));
            is_known && worth(*system, *way) > 0
        });
        // (`max_by_key` has the last of equals, and the first is wanted.)
        let (system, way, at) = *known.rev().max_by_key(|row| worth(row.0, row.1))?;
        let kind = table.u16(at)?;
        let long = match kind {
            0 | 4 | 6 => usize::from(table.u16(at + 2)?),
            _ => table.u32(at + 4)? as usize,
        };
        // Some say they are shorter than they are: two bytes hold no larger number.
        let long = match kind {
            4 => table.len() - at,
            _ => long.min(table.len() - at),
        };
        Some(Self {
            kind,
            place: at..at + long,
            is_signs: (system, way) == (3, 0),
            chosen: chosen.map(|row| row.2),
        })
    }
    /// The glyph of a letter; none where it has none.
    pub fn glyph(&self, table: &[u8], c: char) -> Option<u16> {
        let table = table.get(self.place.clone())?;
        let v = c as u32;
        let glyph = self.look(table, v).filter(|glyph| *glyph != 0);
        match glyph {
            None if self.is_signs && v <= 0xff => self.look(table, 0xf000 + v).filter(|g| *g != 0),
            glyph => glyph,
        }
    }
    fn look(&self, table: &[u8], v: u32) -> Option<u16> {
        match self.kind {
            0 => table
                .u8(6 + usize::try_from(v).ok().filter(|v| *v < 256)?)
                .map(u16::from),
            4 => {
                let v = u16::try_from(v).ok()?;
                let many = usize::from(table.u16(6)? / 2);
                let (ends, starts) = (14, 16 + 2 * many);
                let (moves, places) = (starts + 2 * many, starts + 4 * many);
                let i = first(many, |i| {
                    table.u16(ends + 2 * i).is_some_and(|end| end >= v)
                })?;
                let start = table.u16(starts + 2 * i)?;
                if v < start {
                    return None;
                }
                let by = table.u16(moves + 2 * i)?;
                let place = table.u16(places + 2 * i)?;
                if place == 0 {
                    return Some(v.wrapping_add(by));
                }
                let at = places + 2 * i + usize::from(place) + 2 * usize::from(v - start);
                let glyph = table.u16(at).filter(|glyph| *glyph != 0)?;
                Some(glyph.wrapping_add(by))
            }
            6 | 10 => {
                let (from, many, at) = match self.kind {
                    6 => (table.u16(6)?.into(), table.u16(8)?.into(), 10),
                    _ => (table.u32(12)?, table.u32(16)?, 20),
                };
                let i = v.checked_sub(from).filter(|i| *i < many)?;
                table.u16(at + 2 * i as usize)
            }
            12 | 13 => {
                let many = table.u32(12)? as usize;
                let row = |i: usize| 16 + 12 * i;
                let i = first(many, |i| table.u32(row(i) + 4).is_some_and(|end| end >= v))?;
                let by = v.checked_sub(table.u32(row(i))?)?;
                let glyph = table.u32(row(i) + 8)?;
                let by = if self.kind == 12 { by } else { 0 };
                u16::try_from(glyph.checked_add(by)?).ok()
            }
            _ => None,
        }
    }
    /// How a letter looks with the sign that comes after it and chooses among its looks: in a glyph of its own, or
    /// (`Some(None)`) as ever.
    pub fn chosen(&self, table: &[u8], c: char, by: char) -> Option<Option<u16>> {
        let table = table.from(self.chosen?)?;
        let v = c as u32;
        let many = table.u32(6)? as usize;
        let row = |i: usize| 10 + 11 * i;
        let i = first(many, |i| {
            table.u24(row(i)).is_some_and(|its| its >= by as u32)
        })?;
        if table.u24(row(i))? != by as u32 {
            return None;
        }
        if let Some(same) = table.to32(row(i) + 3) {
            let many = same.u32(0)? as usize;
            let after = first(many, |i| same.u24(4 + 4 * i).is_some_and(|its| its > v));
            if let Some(i) = after.unwrap_or(many).checked_sub(1) {
                let from = same.u24(4 + 4 * i)?;
                if v <= from + u32::from(same.u8(7 + 4 * i)?) {
                    return Some(None);
                }
            }
        }
        let own = table.to32(row(i) + 7)?;
        let many = own.u32(0)? as usize;
        let i = first(many, |i| own.u24(4 + 5 * i).is_some_and(|its| its >= v))?;
        (own.u24(4 + 5 * i)? == v).then(|| own.u16(7 + 5 * i))
    }
    /// Every letter there is.
    pub fn all(&self, table: &[u8]) -> Vec<char> {
        let Some(table) = table.get(self.place.clone()) else {
            return Vec::new();
        };
        let mut all = Vec::new();
        let mut next = 0;
        let mut add = |from: u32, to: u32| {
            let there = |c: &char| self.look(table, *c as u32).is_some_and(|glyph| glyph != 0);
            // (They stand in order: none is told twice.)
            let (from, to) = (from.max(next), to.min(0x10_ffff));
            next = next.max(to + 1);
            all.extend((from..=to).filter_map(char::from_u32).filter(there));
        };
        match self.kind {
            0 => add(0, 255),
            4 => {
                let many = usize::from(table.u16(6).unwrap_or(0) / 2);
                for i in 0..many {
                    let ends = table.u16(14 + 2 * i).zip(table.u16(16 + 2 * many + 2 * i));
                    let Some((end, start)) = ends else { break };
                    add(start.into(), end.into());
                }
            }
            6 => add(0, 0xffff),
            10 => {
                let from = table.u32(12).unwrap_or(0);
                add(from, from.saturating_add(table.u32(16).unwrap_or(0)));
            }
            _ => {
                let many = table.u32(12).unwrap_or(0) as usize;
                for i in 0..many {
                    let ends = table.u32(16 + 12 * i).zip(table.u32(20 + 12 * i));
                    let Some((start, end)) = ends else { break };
                    add(start, end);
                }
            }
        }
        all
    }
}
/// The first of `many` rows in order for which it is so.
pub fn first(many: usize, is_so: impl Fn(usize) -> bool) -> Option<usize> {
    let (mut from, mut to) = (0, many);
    while from < to {
        let middle = from.midpoint(to);
        match is_so(middle) {
            true => to = middle,
            false => from = middle + 1,
        }
    }
    (from < many).then_some(from)
}
