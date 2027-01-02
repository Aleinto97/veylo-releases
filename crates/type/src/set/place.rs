//! Glyphs that go elsewhere: nearer to each other, on each other, joined (`GPOS`).

use crate::file::Numbers;
use crate::set::row::{Row, MULTIPLIED};
use crate::set::rules::{Part, Work};
use crate::set::tables::{covered, sort};

/// Only marks are passed over.
const OVER_MARKS: u32 = 8;

pub fn apply(work: &mut Work, kind: u16, part: &[u8], its: &Part) -> Option<()> {
    let glyph = work.piece().glyph;
    let at = its.place(part, glyph)?;
    match kind {
        1 => {
            let format = part.u16(4)?;
            let value = match part.u16(0)? {
                1 => 6,
                _ => (at < part.u16(6)?.into()).then_some(8 + at * long(format))?,
            };
            shift(work.row, work.at, part, value, format);
            work.at += 1;
        }
        2 => pair(work, part, at, its.sorts.as_ref())?,
        3 => join(work, part, at)?,
        4 => on_letter(work, part, at)?,
        5 => on_ligature(work, part, at)?,
        6 => on_mark(work, part, at)?,
        _ => return None,
    }
    Some(())
}
/// How many bytes a value has that says these things.
fn long(format: u16) -> usize {
    2 * format.count_ones() as usize
}
/// Moves a glyph. (What only matters on a coarse screen is left out, and so is how far a line goes down.)
fn shift(row: &mut Row, i: usize, table: &[u8], at: usize, format: u16) {
    let mut at = at;
    let mut value = |bit: u16| {
        let is_there = format & bit != 0;
        let value = if is_there {
            table.i16(at).unwrap_or(0)
        } else {
            0
        };
        at += 2 * usize::from(is_there);
        i32::from(value)
    };
    let (dx, dy, advance) = (value(1), value(2), value(4));
    let piece = &mut row.pieces[i];
    piece.dx += dx;
    piece.dy += dy;
    piece.advance += advance;
}
fn pair(work: &mut Work, part: &[u8], at: usize, known: Option<&[Box<[u16]>; 2]>) -> Option<()> {
    let other = work.near(work.at, false, work.flags)?;
    let glyph = work.row.pieces[other].glyph;
    let formats = [part.u16(4)?, part.u16(6)?];
    let (table, value) = match part.u16(0)? {
        1 => {
            let set = part.to16(10 + 2 * at)?;
            let wide = 2 + long(formats[0]) + long(formats[1]);
            let its = |i: usize| set.u16(2 + wide * i);
            let many = usize::from(set.u16(0)?);
            let i = crate::letters::first(many, |i| its(i).is_some_and(|its| its >= glyph))?;
            (its(i)? == glyph).then_some((set, 4 + wide * i))?
        }
        2 => {
            let of = |which: usize, glyph: u16| match known {
                Some(known) => known[which].get(usize::from(glyph)).copied(),
                None => Some(sort(part.to16(8 + 2 * which)?, glyph)),
            };
            let (a, b) = (of(0, work.piece().glyph)?, of(1, glyph)?);
            let many = [part.u16(12)?, part.u16(14)?];
            if a >= many[0] || b >= many[1] {
                return None;
            }
            let i = usize::from(a) * usize::from(many[1]) + usize::from(b);
            (part, 16 + i * (long(formats[0]) + long(formats[1])))
        }
        _ => return None,
    };
    shift(work.row, work.at, table, value, formats[0]);
    shift(work.row, other, table, value + long(formats[0]), formats[1]);
    // The second one may be the first of the next pair, unless it was moved.
    work.at = other + usize::from(formats[1] != 0);
    Some(())
}
/// A place on a glyph where another one hangs.
fn hook(table: &[u8]) -> Option<[i32; 2]> {
    Some([table.i16(2)?.into(), table.i16(4)?.into()])
}

/// The end of a letter meets the beginning of the next one.
fn join(work: &mut Work, part: &[u8], at: usize) -> Option<()> {
    let sets = part.to16(2)?;
    let entry = hook(part.to16(6 + 4 * at)?)?;
    let before = work.near(work.at, true, work.flags)?;
    let its = covered(sets, work.row.pieces[before].glyph)?;
    let exit = hook(part.to16(8 + 4 * its)?)?;
    let (i, j) = (before, work.at);
    let pieces = &mut work.row.pieces;
    if work.row.from_right {
        let by = exit[0] + pieces[i].dx;
        pieces[i].advance -= by;
        pieces[i].dx -= by;
        pieces[j].advance = entry[0] + pieces[j].dx;
    } else {
        pieces[i].advance = exit[0] + pieces[i].dx;
        let by = entry[0] + pieces[j].dx;
        pieces[j].advance -= by;
        pieces[j].dx -= by;
    }
    // One of them stays on the line, and the other one goes up or down.
    let (child, parent, up) = match work.flags & 1 != 0 {
        true => (i, j, entry[1] - exit[1]),
        false => (j, i, exit[1] - entry[1]),
    };
    turn(work.row, child, parent, 0);
    let chain = (parent.cast_signed() - child.cast_signed()) as i16;
    let pieces = &mut work.row.pieces;
    pieces[child].is_joined = true;
    pieces[child].chain = chain;
    pieces[child].dy = up;
    // (Two that hang on each other hang on nothing.)
    if pieces[parent].chain == -chain {
        pieces[parent].chain = 0;
        if pieces[parent].is_joined {
            pieces[parent].dy = 0;
        }
    }
    work.at += 1;
    Some(())
}
/// What a glyph was joined to hangs on it from now on.
fn turn(row: &mut Row, i: usize, new: usize, deep: u32) {
    let piece = row.pieces[i];
    if piece.chain == 0 || !piece.is_joined || deep > 64 {
        return;
    }
    row.pieces[i].chain = 0;
    let Some(j) = i
        .checked_add_signed(piece.chain.into())
        .filter(|j| *j < row.len())
    else {
        return;
    };
    if j == new {
        return;
    }
    turn(row, j, new, deep + 1);
    let its = &mut row.pieces[j];
    its.dy = -piece.dy;
    its.chain = -piece.chain;
    its.is_joined = piece.is_joined;
}

/// Hangs a mark on what is at `on`, there where `row` of `hooks` says for its sort.
fn hang(
    work: &mut Work,
    part: &[u8],
    mark: usize,
    on: usize,
    hooks: &[u8],
    row: usize,
) -> Option<()> {
    let marks = part.to16(8)?;
    let sorts = usize::from(part.u16(6)?);
    let (sort, at) = (
        usize::from(marks.u16(2 + 4 * mark)?),
        marks.to16(4 + 4 * mark)?,
    );
    if sort >= sorts {
        return None;
    }
    let its = hook(at)?;
    let there = hook(hooks.to16(2 + 2 * (row * sorts + sort))?)?;
    let piece = &mut work.row.pieces[work.at];
    piece.dx = there[0] - its[0];
    piece.dy = there[1] - its[1];
    piece.is_joined = false;
    piece.chain = (on.cast_signed() - work.at.cast_signed()) as i16;
    work.at += 1;
    Some(())
}
/// The letter that a mark stands on.
fn letter_before(work: &mut Work, set: &[u8], may_be_later: bool) -> Option<usize> {
    let mut at = work.at;
    loop {
        at = work.near(at, true, OVER_MARKS)?;
        if !may_be_later {
            return Some(at);
        }
        // Of a letter that became several, marks stand on the first, but for those that say otherwise.
        let pieces = &work.row.pieces;
        let its = &pieces[at];
        let is_first = its.props & MULTIPLIED == 0 || its.lig_part() == 0 || at == 0 || {
            let before = &pieces[at - 1];
            before.is_mark_glyph()
                || before.props & MULTIPLIED == 0
                || before.lig_id() != its.lig_id()
                || before.lig_part() + 1 != its.lig_part()
        };
        if is_first || covered(set, its.glyph).is_some() {
            return Some(at);
        }
    }
}
fn on_letter(work: &mut Work, part: &[u8], mark: usize) -> Option<()> {
    let set = part.to16(4)?;
    let on = letter_before(work, set, true)?;
    let row = covered(set, work.row.pieces[on].glyph)?;
    hang(work, part, mark, on, part.to16(10)?, row)
}
fn on_ligature(work: &mut Work, part: &[u8], mark: usize) -> Option<()> {
    let set = part.to16(4)?;
    let on = letter_before(work, set, false)?;
    let at = covered(set, work.row.pieces[on].glyph)?;
    let parts = part.to16(10)?.to16(2 + 2 * at)?;
    let many = usize::from(parts.u16(0)?);
    // On the part of the ligature it belongs to, or on the last one.
    let (its, ligature) = (work.piece(), &work.row.pieces[on]);
    let its = match its.lig_id() == ligature.lig_id() && its.lig_id() != 0 && its.lig_part() > 0 {
        true => many.min(its.lig_part().into()),
        false => many,
    };
    hang(work, part, mark, on, parts, its.checked_sub(1)?)
}
fn on_mark(work: &mut Work, part: &[u8], mark: usize) -> Option<()> {
    let on = work.near(work.at, true, work.flags & !0xe)?;
    let (its, other) = (work.piece(), &work.row.pieces[on]);
    if !other.is_mark_glyph() {
        return None;
    }
    let (id, part_) = (its.lig_id(), its.lig_part());
    let is_same = match id == other.lig_id() {
        // Both on one letter, or on one part of a ligature.
        true => id == 0 || part_ == other.lig_part(),
        // One of them is a ligature of marks itself.
        false => id > 0 && part_ == 0 || other.lig_id() > 0 && other.lig_part() == 0,
    };
    let row = is_same.then(|| covered(part.to16(4)?, other.glyph))??;
    hang(work, part, mark, on, part.to16(10)?, row)
}

/// Everything that hangs on something goes where that is.
pub fn settle(row: &mut Row) {
    for i in 0..row.len() {
        follow(row, i, 0);
    }
}
fn follow(row: &mut Row, i: usize, deep: u32) {
    let piece = row.pieces[i];
    if piece.chain == 0 || deep > 64 {
        return;
    }
    row.pieces[i].chain = 0;
    let Some(on) = i
        .checked_add_signed(piece.chain.into())
        .filter(|on| *on < row.len())
    else {
        return;
    };
    follow(row, on, deep + 1);
    let (dx, dy) = (row.pieces[on].dx, row.pieces[on].dy);
    let far =
        |from: usize, to: usize| -> i32 { row.pieces[from..to].iter().map(|p| p.advance).sum() };
    let dx = match (piece.is_joined, row.from_right) {
        (true, _) => 0,
        (_, false) if on < i => dx - far(on, i),
        (_, true) if on < i => dx + far(on + 1, i + 1),
        _ => dx,
    };
    let piece = &mut row.pieces[i];
    piece.dx += dx;
    piece.dy += dy;
}
