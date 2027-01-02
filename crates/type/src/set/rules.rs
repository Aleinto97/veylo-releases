//! Rules of a typeface applied to a row of glyphs: what is passed over, what stands around, and rules that call
//! others. What they do to a glyph is in `swap` (`GSUB`) and `place` (`GPOS`).

use std::sync::OnceLock;

use crate::file::Numbers;
use crate::set::row::{is, Piece, Row, LIGATED, MARK, SWAPPED};
use crate::set::tables::{covered, sort, sorts, Bits, Glance, Sorts};
use crate::set::{place, swap};

/// How deep rules may call others, and how many glyphs one may ask for.
const DEEP: u32 = 32;
pub const MOST: usize = 64;

/// One lookup: its parts, and what they pass over.
#[derive(Debug)]
pub struct Lookup {
    pub kind: u16,
    /// What is passed over; the upper half is the set of marks that are not.
    pub flags: u32,
    parts: Vec<Part>,
    pub glance: Glance,
}
/// A part of a lookup.
#[derive(Debug, Default)]
pub struct Part {
    /// Where it begins.
    at: usize,
    /// The glyphs it is for, where that is not too much to keep.
    first: Option<Bits>,
    /// For pairs by the sorts of both glyphs: these.
    pub sorts: Option<[Box<[u16]>; 2]>,
}
impl Part {
    /// The place of this glyph among those that it is for.
    pub fn place(&self, part: &[u8], glyph: u16) -> Option<usize> {
        match &self.first {
            Some(first) => first.place(glyph),
            None => covered(part.to16(2)?, glyph),
        }
    }
    fn may_have(&self, glyph: u16) -> bool {
        let is_in = |first: &Bits| first.place(glyph).is_some();
        self.first.as_ref().is_none_or(is_in)
    }
}
impl Lookup {
    fn read(list: &[u8], base: usize, index: u16, is_place: bool, glyphs: u16) -> Option<Self> {
        let at = usize::from(list.u16(2 + 2 * usize::from(index))?);
        let table = list.from(at)?;
        let many = usize::from(table.u16(4)?);
        // (More parts than any typeface has, and more glyphs in their sets, are there only to keep us busy.)
        let (some, mut left) = (many.min(4096), 100_000);
        let mut flags = u32::from(table.u16(2)?);
        if flags & 0x10 != 0 {
            flags |= u32::from(table.u16(6 + 2 * many)?) << 16;
        }
        let mut kind = table.u16(0)?;
        let mut parts = Vec::with_capacity(some);
        for i in 0..some {
            let Some(mut part) = table.u16(6 + 2 * i).map(usize::from) else {
                break;
            };
            // One that only says where the real one is.
            if table.u16(0)? == if is_place { 9 } else { 7 } {
                let Some(real) = table.from(part) else {
                    continue;
                };
                kind = real.u16(2)?;
                part += real.u32(4)? as usize;
            }
            parts.push(Part {
                at: base + at + part,
                ..Part::default()
            });
        }
        let mut lookup = Self {
            kind,
            flags,
            parts,
            glance: Glance::default(),
        };
        for its in &mut lookup.parts {
            let Some(part) = list.from(its.at - base) else {
                continue;
            };
            let first = || {
                // (By sets alone: the set of the first glyph comes after what stands before it.)
                let first = match (part.u16(0)?, kind, is_place) {
                    (3, 5, false) | (3, 7, true) => 6,
                    (3, 6, false) | (3, 8, true) => 2 * usize::from(part.u16(2)?) + 6,
                    _ => 2,
                };
                part.to16(first)
            };
            let Some(first) = first() else {
                lookup.glance = Glance::ALL;
                continue;
            };
            let is_any = lookup.glance == Glance::ALL;
            if !is_any && lookup.glance.add(first, &mut left).is_none() {
                lookup.glance = Glance::ALL;
            }
            // (So much for the parts that a typeface has; what is there beyond that is looked up each time.)
            if some <= 64 {
                its.first = Bits::of(first);
                if is_place && kind == 2 && part.u16(0) == Some(2) && glyphs <= 8192 {
                    let of = |at| part.to16(at).map(|table| sorts(table, glyphs));
                    its.sorts = of(8).zip(of(10)).map(<[_; 2]>::from);
                }
            }
        }
        Some(lookup)
    }
    /// Reads the row from its end (`GSUB` 8).
    pub fn is_backwards(&self, is_place: bool) -> bool {
        !is_place && self.kind == 8
    }
}

/// All rules of one kind, `GSUB` or `GPOS`.
#[derive(Clone, Copy)]
pub struct Rules<'a> {
    pub table: &'a [u8],
    pub is_place: bool,
    lookups: &'a [OnceLock<Option<Lookup>>],
    /// How many glyphs the typeface has.
    glyphs: u16,
}
/// Lookups are read when they are first needed.
pub type Lookups = Box<[OnceLock<Option<Lookup>>]>;
pub fn lookups(table: Option<&[u8]>) -> Lookups {
    let many = table.and_then(|table| table.to16(8)?.u16(0)).unwrap_or(0);
    (0..many).map(|_| OnceLock::new()).collect()
}
impl<'a> Rules<'a> {
    pub fn new(table: &'a [u8], is_place: bool, lookups: &'a Lookups, glyphs: u16) -> Self {
        Self {
            table,
            is_place,
            lookups,
            glyphs,
        }
    }
    pub fn lookup(&self, index: u16) -> Option<&'a Lookup> {
        let read = || {
            let list = usize::from(self.table.u16(8)?);
            let table = self.table.from(list)?;
            Lookup::read(table, list, index, self.is_place, self.glyphs)
        };
        self.lookups
            .get(usize::from(index))?
            .get_or_init(read)
            .as_ref()
    }
}

impl Rules<'_> {
    /// Whether a lookup would do something with exactly these glyphs. `is_alone`: only if it does not ask for what
    /// stands around them.
    pub fn would(&self, index: u16, glyphs: &[u16], is_alone: bool) -> bool {
        let Some(lookup) = self.lookup(index) else {
            return false;
        };
        let parts = lookup
            .parts
            .iter()
            .filter_map(|part| self.table.from(part.at));
        lookup.glance.may_have(glyphs[0])
            && parts
                .into_iter()
                .any(|part| would(lookup.kind, part, glyphs, is_alone).is_some())
    }
}
fn would(kind: u16, part: &[u8], glyphs: &[u16], is_alone: bool) -> Option<()> {
    let format = part.u16(0)?;
    let many = glyphs.len();
    let yes = |so: bool| so.then_some(());
    let is_in = |row: &[u8]| {
        let its = |(i, glyph): (usize, &u16)| {
            let set = row.u16(2 + 2 * i).and_then(|at| part.from(at.into()));
            set.is_some_and(|set| covered(set, *glyph).is_some())
        };
        row.u16(0) == Some(many as u16) && glyphs.iter().enumerate().all(its)
    };
    if (kind, format) == (5, 3) {
        let is_its = |(i, glyph): (usize, &u16)| {
            part.to16(6 + 2 * i)
                .is_some_and(|set| covered(set, *glyph).is_some())
        };
        return yes(part.u16(2)? == many as u16 && glyphs.iter().enumerate().all(is_its));
    }
    if (kind, format) == (6, 3) {
        let before = part.from(2)?;
        let these = before.from(2 + 2 * usize::from(before.u16(0)?))?;
        let after = these.from(2 + 2 * usize::from(these.u16(0)?))?;
        return yes((!is_alone || before.u16(0)? == 0 && after.u16(0)? == 0) && is_in(these));
    }
    let at = covered(part.to16(2)?, glyphs[0])?;
    let sorts = match (kind, format) {
        (5, 2) => Some(part.to16(4)?),
        (6, 2) => Some(part.to16(6)?),
        _ => None,
    };
    let of = |glyph: u16| sorts.map_or(glyph, |sorts| sort(sorts, glyph));
    // The glyphs after the first, as a rule lists them.
    let are = |rule: &[u8], at: usize| {
        let mut rest = glyphs[1..].iter().enumerate();
        rest.all(|(i, glyph)| rule.u16(at + 2 * i) == Some(of(*glyph)))
    };
    let set = |first: usize, by_sort: usize| match sorts {
        Some(_) => part.to16(by_sort + 2 * usize::from(of(glyphs[0]))),
        None => part.to16(first + 2 * at),
    };
    let rules = |set: &[u8], is_it: &dyn Fn(&[u8]) -> Option<bool>| {
        let many = usize::from(set.u16(0).unwrap_or(0));
        (0..many).any(|i| set.to16(2 + 2 * i).and_then(is_it) == Some(true))
    };
    match kind {
        1..=3 | 8 => yes(many == 1),
        4 => yes(rules(part.to16(6 + 2 * at)?, &|rule| {
            Some(rule.u16(2)? == many as u16 && are(rule, 4))
        })),
        5 => yes(rules(set(6, 8)?, &|rule| {
            Some(rule.u16(0)? == many as u16 && are(rule, 4))
        })),
        6 => yes(rules(set(6, 12)?, &|before| {
            let these = before.from(2 + 2 * usize::from(before.u16(0)?))?;
            let after = these.from(2 * usize::from(these.u16(0)?.max(1)))?;
            let is_free = before.u16(0)? == 0 && after.u16(0)? == 0;
            Some((is_free || !is_alone) && these.u16(0)? == many as u16 && are(these, 2))
        })),
        _ => None,
    }
}

/// How a lookup is applied, as the feature it belongs to wants it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct How {
    pub index: u16,
    pub mask: u32,
    /// Joiners in the text are passed over.
    pub over_non_joiner: bool,
    pub over_joiner: bool,
    /// Nothing outside of the syllable counts.
    pub in_syllable: bool,
}

/// A lookup at work.
pub struct Work<'r, 'a> {
    pub row: &'r mut Row,
    pub at: usize,
    pub rules: Rules<'a>,
    pub sorts: Sorts<'a>,
    pub how: How,
    pub flags: u32,
    deep: u32,
}

/// Applies one lookup to the whole row.
pub fn apply(row: &mut Row, rules: Rules<'_>, sorts: Sorts<'_>, how: How) {
    let Some(lookup) = rules.lookup(how.index) else {
        return;
    };
    let mut work = Work {
        row,
        at: 0,
        rules,
        sorts,
        how,
        flags: lookup.flags,
        deep: 0,
    };
    if lookup.is_backwards(rules.is_place) {
        for at in (0..work.row.len()).rev() {
            work.at = at;
            if work.is_meant(lookup) {
                work.one(lookup);
            }
            if work.row.work < 0 {
                break;
            }
        }
        return;
    }
    while work.at < work.row.len() {
        let before = work.at;
        if !work.is_meant(lookup) || !work.one(lookup) {
            work.at = before + 1;
        }
        if work.row.work < 0 {
            return;
        }
    }
}

impl<'a> Work<'_, 'a> {
    pub fn piece(&self) -> &Piece {
        &self.row.pieces[self.at]
    }
    fn is_meant(&self, lookup: &Lookup) -> bool {
        let piece = self.piece();
        piece.mask & self.how.mask != 0
            && lookup.glance.may_have(piece.glyph)
            && self.counts(piece, self.flags)
    }
    /// Whether a lookup with these flags sees a glyph at all.
    pub fn counts(&self, piece: &Piece, flags: u32) -> bool {
        if u32::from(piece.props) & flags & 0xe != 0 {
            return false;
        }
        if piece.props & MARK == 0 {
            return true;
        }
        if flags & 0x10 != 0 {
            return self.sorts.is_in_set((flags >> 16) as u16, piece.glyph);
        }
        flags & 0xff00 == 0 || flags & 0xff00 == u32::from(piece.props) & 0xff00
    }
    /// Does what one of its parts says; whether any did.
    fn one(&mut self, lookup: &Lookup) -> bool {
        let glyph = self.piece().glyph;
        lookup.parts.iter().any(|its| {
            if !its.may_have(glyph) {
                return false;
            }
            let Some(part) = self.go_on().and_then(|()| self.rules.table.from(its.at)) else {
                return false;
            };
            let done = match (self.rules.is_place, lookup.kind) {
                (false, 5) | (true, 7) => self.around(part),
                (false, 6) | (true, 8) => self.chained(part),
                (false, kind) => swap::apply(self, kind, part, its),
                (true, kind) => place::apply(self, kind, part, its),
            };
            done.is_some()
        })
    }
    /// None once too much was done: a lookup may say that it has very many parts, rules and calls.
    fn go_on(&mut self) -> Option<()> {
        self.row.work -= 1;
        (self.row.work >= 0).then_some(())
    }
    /// Another lookup, called by one.
    fn call(&mut self, index: u16) {
        if self.deep == DEEP || self.row.work < 0 || self.at >= self.row.len() {
            return;
        }
        let Some(lookup) = self.rules.lookup(index) else {
            return;
        };
        let before = (self.how.index, self.flags);
        (self.how.index, self.flags) = (index, lookup.flags);
        self.deep += 1;
        self.one(lookup);
        self.deep -= 1;
        (self.how.index, self.flags) = before;
    }

    /// The next glyph that counts, going from `from` (which is not looked at) to the end or, `back`, to the
    /// beginning, if it is the one that is asked for.
    pub fn next(
        &mut self,
        from: usize,
        back: bool,
        around: bool,
        flags: u32,
        is_it: impl Fn(&Piece) -> bool,
    ) -> Option<usize> {
        self.find(from, back, around, flags, is_it, false)
    }
    /// The next one that counts, whichever it is; what is not to be seen does not.
    pub fn near(&mut self, from: usize, back: bool, flags: u32) -> Option<usize> {
        self.find(from, back, false, flags, |_| true, true)
    }
    fn find(
        &mut self,
        from: usize,
        back: bool,
        around: bool,
        flags: u32,
        is_it: impl Fn(&Piece) -> bool,
        is_any: bool,
    ) -> Option<usize> {
        let mask = if around { u32::MAX } else { self.how.mask };
        let over_non_joiner = self.rules.is_place || around && self.how.over_non_joiner;
        let over_joiner = around || self.how.over_joiner;
        let syllable = self.syllable();
        let mut at = from;
        loop {
            at = match back {
                true => at.checked_sub(1)?,
                false => at + 1,
            };
            self.go_on()?;
            let piece = self.row.pieces.get(at)?;
            if !self.counts(piece, flags) {
                continue;
            }
            // What is not to be seen is passed over, unless it is asked for.
            let is_passed = piece.is_unseen()
                && (self.rules.is_place || !piece.has(is::HIDDEN))
                && (over_non_joiner || !piece.has(is::NON_JOINER))
                && (over_joiner || !piece.has(is::JOINER));
            let is_its = piece.mask & mask != 0 && (syllable == 0 || syllable == piece.syllable);
            if is_its && is_it(piece) && !(is_any && is_passed) {
                return Some(at);
            }
            if !is_passed {
                return None;
            }
        }
    }
    /// The glyph that comes next, if nothing about it may be passed over.
    pub fn second(&self) -> Option<u16> {
        let piece = self.row.pieces.get(self.at + 1)?;
        (self.counts(piece, self.flags) && !piece.is_unseen()).then_some(piece.glyph)
    }
    fn syllable(&self) -> u8 {
        let its = self.how.in_syllable && !self.rules.is_place;
        if its {
            self.piece().syllable
        } else {
            0
        }
    }

    /// Whether the glyphs from here on are those that are asked for: the first one is, the `many - 1` after it are
    /// asked about. Says where they are.
    pub fn these(&mut self, many: usize, is_it: impl Fn(usize, &Piece) -> bool) -> Option<Found> {
        if many == 0 || many > MOST {
            return None;
        }
        let mut found = Found {
            at: [0; MOST],
            many,
            parts: self.piece().lig_parts(),
        };
        found.at[0] = self.at;
        let (id, part) = (self.piece().lig_id(), self.piece().lig_part());
        // Marks that stand on one part of a ligature go together with each other, and with nothing else; but what
        // they stand on may be out of the way.
        let mut is_base_passed = None;
        for i in 1..many {
            let at = self.next(found.at[i - 1], false, false, self.flags, |piece| {
                is_it(i, piece)
            })?;
            let its = self.row.pieces[at];
            if id != 0 && part != 0 {
                if (id, part) != (its.lig_id(), its.lig_part()) {
                    let is_passed = *is_base_passed.get_or_insert_with(|| {
                        let before = self.row.pieces[..self.at].iter().rev();
                        let mut before = before.take_while(|piece| piece.lig_id() == id);
                        let base = before.find(|piece| piece.lig_part() == 0);
                        base.is_some_and(|base| !self.counts(base, self.flags))
                    });
                    if !is_passed {
                        return None;
                    }
                }
            } else if its.lig_id() != 0 && its.lig_part() != 0 && its.lig_id() != id {
                return None;
            }
            found.at[i] = at;
            found.parts = found.parts.saturating_add(its.lig_parts());
        }
        Some(found)
    }
    /// The glyphs before this one, the nearest first, and after another one.
    fn before(&mut self, many: usize, is_it: impl Fn(usize, &Piece) -> bool) -> Option<()> {
        let mut at = self.at;
        for i in 0..many {
            at = self.next(at, true, true, self.flags, |piece| is_it(i, piece))?;
        }
        Some(())
    }
    fn after(
        &mut self,
        last: usize,
        many: usize,
        is_it: impl Fn(usize, &Piece) -> bool,
    ) -> Option<()> {
        let mut at = last;
        for i in 0..many {
            at = self.next(at, false, true, self.flags, |piece| is_it(i, piece))?;
        }
        Some(())
    }

    /// Rules for glyphs that stand next to each other.
    fn around(&mut self, part: &'a [u8]) -> Option<()> {
        let glyph = self.piece().glyph;
        let kind = part.u16(0)?;
        if kind == 3 {
            let (many, calls) = (usize::from(part.u16(2)?), usize::from(part.u16(4)?));
            covered(part.to16(6)?, glyph)?;
            let is_it = |i: usize, piece: &Piece| {
                let set = part.to16(6 + 2 * i);
                set.is_some_and(|set| covered(set, piece.glyph).is_some())
            };
            let found = self.these(many, is_it)?;
            return self.do_calls(found, part.from(6 + 2 * many)?, calls);
        }
        let at = covered(part.to16(2)?, glyph)?;
        let sorts = if kind == 2 { Some(part.to16(4)?) } else { None };
        let set = match sorts {
            Some(sorts) => part.to16(8 + 2 * usize::from(sort(sorts, glyph)))?,
            None => part.to16(6 + 2 * at)?,
        };
        let of = |piece: &Piece| sorts.map_or(piece.glyph, |sorts| sort(sorts, piece.glyph));
        (0..usize::from(set.u16(0)?)).find_map(|i| {
            self.go_on()?;
            let rule = set.to16(2 + 2 * i)?;
            let (many, calls) = (usize::from(rule.u16(0)?), usize::from(rule.u16(2)?));
            let is_it = |i: usize, piece: &Piece| rule.u16(2 + 2 * i) == Some(of(piece));
            let found = self.these(many, is_it)?;
            self.do_calls(found, rule.from(2 + 2 * many)?, calls)
        })
    }
    /// The same, with what must stand before and after.
    fn chained(&mut self, part: &'a [u8]) -> Option<()> {
        let glyph = self.piece().glyph;
        let kind = part.u16(0)?;
        if kind == 3 {
            let before = part.from(2)?;
            let these = before.from(2 + 2 * usize::from(before.u16(0)?))?;
            let after = these.from(2 + 2 * usize::from(these.u16(0)?))?;
            let calls = after.from(2 + 2 * usize::from(after.u16(0)?))?;
            let is_in = |row: &'a [u8]| {
                move |i: usize, piece: &Piece| {
                    let set = row.u16(2 + 2 * i).and_then(|at| part.from(at.into()));
                    set.is_some_and(|set| covered(set, piece.glyph).is_some())
                }
            };
            if !is_in(these)(0, self.piece()) {
                return None;
            }
            let found = self.these(these.u16(0)?.into(), is_in(these))?;
            self.after(found.last(), after.u16(0)?.into(), is_in(after))?;
            self.before(before.u16(0)?.into(), is_in(before))?;
            return self.do_calls(found, calls.from(2)?, calls.u16(0)?.into());
        }
        let at = covered(part.to16(2)?, glyph)?;
        // Sorts of glyphs for what is before, for these, and for what is after.
        let sorts = match kind {
            2 => [4, 6, 8].map(|at| Some(part.to16(at).unwrap_or_default())),
            _ => [None; 3],
        };
        let set = match sorts[1] {
            Some(sorts) => part.to16(12 + 2 * usize::from(sort(sorts, glyph)))?,
            None => part.to16(6 + 2 * at)?,
        };
        (0..usize::from(set.u16(0)?)).find_map(|i| {
            self.go_on()?;
            let before = set.to16(2 + 2 * i)?;
            let these = before.from(2 + 2 * usize::from(before.u16(0)?))?;
            let after = these.from(2 * usize::from(these.u16(0)?.max(1)))?;
            let calls = after.from(2 + 2 * usize::from(after.u16(0)?))?;
            // (Of these the first is not written down: it is the one the rule is for.)
            let is_it = |row: &'a [u8], sorts: Option<&'a [u8]>, first: usize| {
                move |i: usize, piece: &Piece| {
                    let its = sorts.map_or(piece.glyph, |sorts| sort(sorts, piece.glyph));
                    row.u16(2 + 2 * (i - first)) == Some(its)
                }
            };
            let found = self.these(these.u16(0)?.into(), is_it(these, sorts[1], 1))?;
            self.after(
                found.last(),
                after.u16(0)?.into(),
                is_it(after, sorts[2], 0),
            )?;
            self.before(before.u16(0)?.into(), is_it(before, sorts[0], 0))?;
            self.do_calls(found, calls.from(2)?, calls.u16(0)?.into())
        })
    }
    /// Lookups that a rule calls, each for one of the glyphs that were found.
    fn do_calls(&mut self, found: Found, calls: &[u8], many: usize) -> Option<()> {
        let Found {
            mut at,
            many: mut these,
            ..
        } = found;
        let mut end = at[these - 1] + 1;
        for call in 0..many {
            let (Some(i), Some(index)) = (calls.u16(4 * call), calls.u16(4 * call + 2)) else {
                break;
            };
            let i = usize::from(i);
            if self.go_on().is_none() {
                break;
            }
            if i >= these || at[i] >= self.row.len() || i == 0 && index == self.how.index {
                continue;
            }
            let before = self.row.len();
            self.at = at[i];
            self.call(index);
            // There may be more glyphs now, or less: what was found later stands elsewhere.
            let more = self.row.len().cast_signed() - before.cast_signed();
            if more == 0 {
                continue;
            }
            let moved = end.cast_signed() + more;
            let more = match moved < at[i].cast_signed() {
                true => {
                    end = at[i];
                    more + at[i].cast_signed() - moved
                }
                false => {
                    end = moved.cast_unsigned();
                    more
                }
            };
            let next = i + 1;
            if more > 0 {
                let more = more.cast_unsigned();
                if these + more > MOST {
                    break;
                }
                at.copy_within(next..these, next + more);
                these += more;
                for j in next..next + more {
                    at[j] = at[j - 1] + 1;
                }
                for at in &mut at[next + more..these] {
                    *at += more;
                }
            } else {
                let less = more.unsigned_abs().min(these - next);
                at.copy_within(next + less..these, next);
                these -= less;
                for at in &mut at[next..these] {
                    *at -= less;
                }
            }
        }
        self.at = end;
        Some(())
    }
    /// The glyph becomes another one.
    pub fn become_glyph(&mut self, glyph: u16, guess: u16, more: u16) {
        let props = self.sorts.are_known().then(|| self.sorts.props(glyph));
        let piece = &mut self.row.pieces[self.at];
        let kept = piece.props & 0x70 | SWAPPED | more;
        let kept = if more & LIGATED != 0 {
            kept & !super::row::MULTIPLIED
        } else {
            kept
        };
        piece.props = match (props, guess) {
            (Some(props), _) => kept | props,
            (None, 0) => kept | piece.props & !0x70,
            (None, guess) => kept | guess,
        };
        piece.glyph = glyph;
    }
}
/// Glyphs that a rule asked for.
pub struct Found {
    pub at: [usize; MOST],
    pub many: usize,
    /// Of how many letters they are together.
    pub parts: u8,
}
impl Found {
    pub fn last(&self) -> usize {
        self.at[self.many - 1]
    }
}
