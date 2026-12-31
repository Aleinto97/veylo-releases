//! Rules as Apple writes them (`morx`, `kerx`): little machines that walk over the glyphs, remember some, and change
//! them. Typefaces that came with a Mac for long often have no others.

use crate::file::Numbers;
use crate::letters::first;
use crate::set::row::{is, Piece, Row, LIGATED, SWAPPED};
use crate::set::tables::Sorts;

/// A glyph that is gone; it is taken away when all machines are done.
const GONE: u16 = 0xffff;

/// What a table says of a glyph, two bytes for each.
fn of(table: &[u8], glyph: u16) -> Option<u16> {
    // (Many end with a row for the last number there is, which means nothing.)
    if glyph == GONE {
        return None;
    }
    let part = |wide: usize| {
        let (size, many) = (usize::from(table.u16(2)?), usize::from(table.u16(4)?));
        (size >= wide).then_some((size, many))
    };
    match table.u16(0)? {
        0 => table.u16(2 + 2 * usize::from(glyph)),
        kind @ (2 | 4) => {
            // Stretches: their last and their first glyph, and one value for all or where each one's is.
            let (size, many) = part(6)?;
            let row = |i: usize| 12 + size * i;
            let i = first(many, |i| {
                table.u16(row(i)).is_some_and(|last| last >= glyph)
            })?;
            let by = glyph.checked_sub(table.u16(row(i) + 2)?)?;
            let value = table.u16(row(i) + 4)?;
            match kind {
                2 => Some(value),
                _ => table.u16(usize::from(value) + 2 * usize::from(by)),
            }
        }
        6 => {
            let (size, many) = part(4)?;
            let row = |i: usize| 12 + size * i;
            let i = first(many, |i| table.u16(row(i)).is_some_and(|its| its >= glyph))?;
            (table.u16(row(i))? == glyph).then(|| table.u16(row(i) + 2))?
        }
        kind @ (8 | 10) => {
            let (wide, at) = if kind == 8 {
                (2, 2)
            } else {
                (table.u16(2)?.into(), 4)
            };
            let i = glyph
                .checked_sub(table.u16(at)?)
                .filter(|i| *i < table.u16(at + 2).unwrap_or(0))?;
            let value = table.part(at + 4 + wide * usize::from(i), wide)?;
            Some(
                value
                    .iter()
                    .fold(0, |all, byte| all << 8 | u16::from(*byte)),
            )
        }
        _ => None,
    }
}

/// A machine: for the state it is in and the sort of the glyph it stands at, what it does and which state is next.
struct Machine<'a> {
    table: &'a [u8],
    sorts: &'a [u8],
    states: &'a [u8],
    steps: &'a [u8],
    many: usize,
    /// How long a step is written.
    long: usize,
}
/// One step: what it does is said by its bits, and by up to two numbers after them.
#[derive(Clone, Copy)]
struct Step {
    next: u16,
    bits: u16,
    a: u16,
    b: u16,
}
impl Step {
    const STAYS: u16 = 0x4000;
    const MARKS: u16 = 0x8000;
}
impl<'a> Machine<'a> {
    fn read(table: &'a [u8], long: usize) -> Option<Self> {
        Some(Self {
            table,
            many: table.u32(0)? as usize,
            sorts: table.to32(4)?,
            states: table.to32(8)?,
            steps: table.to32(12)?,
            long,
        })
    }
    fn sort(&self, glyph: Option<u16>) -> usize {
        match glyph {
            None => 0,
            Some(GONE) => 2,
            Some(glyph) => of(self.sorts, glyph).map_or(1, |sort| match usize::from(sort) {
                sort if sort < self.many => sort,
                _ => 1,
            }),
        }
    }
    fn step(&self, state: u16, sort: usize) -> Option<Step> {
        let at = self
            .states
            .u16(2 * (usize::from(state) * self.many + sort))?;
        let step = self.steps.from(usize::from(at) * self.long)?;
        let number = |at: usize| {
            if self.long > at {
                step.u16(at)
            } else {
                Some(0)
            }
        };
        Some(Step {
            next: step.u16(0)?,
            bits: step.u16(2)?,
            a: number(4)?,
            b: number(6)?,
        })
    }
    /// Walks over the row. `act` does what a step says at a place, and may move it.
    fn walk(&self, row: &mut Row, act: impl FnMut(&mut Row, &mut usize, Step)) {
        walk(
            row,
            0,
            |state, glyph| self.step(state, self.sort(glyph)),
            act,
        );
    }
}
fn walk(
    row: &mut Row,
    mut state: u16,
    step: impl Fn(u16, Option<u16>) -> Option<Step>,
    mut act: impl FnMut(&mut Row, &mut usize, Step),
) {
    let mut at = 0;
    loop {
        let glyph = row.pieces.get(at).map(|piece| piece.glyph);
        let Some(step) = step(state, glyph) else {
            return;
        };
        act(row, &mut at, step);
        state = step.next;
        row.work -= 1;
        if at >= row.len() {
            return;
        }
        if step.bits & Step::STAYS == 0 || row.work < 0 {
            at += 1;
        }
    }
}

/// Does what `morx` says. False: there is none that can be read.
pub fn swap(row: &mut Row, table: &[u8], sorts: Sorts) -> bool {
    let Some(chains) = table.u32(4) else {
        return false;
    };
    let mut at = 8;
    for _ in 0..chains.min(256) {
        let Some(chain) = table.from(at) else { break };
        let head = (chain.u32(0), chain.u32(4), chain.u32(8), chain.u32(12));
        let (Some(flags), Some(long), Some(features), Some(parts)) = head else {
            break;
        };
        let mut from = 16 + 12 * features as usize;
        for _ in 0..parts.min(4096) {
            let Some(part) = chain.from(from) else { break };
            let (Some(size), Some(how), Some(its)) = (part.u32(0), part.u32(4), part.u32(8)) else {
                break;
            };
            // (For lines from left to right alone, or from top to bottom, or for both.)
            let is_ours = how >> 31 == 0 || how >> 29 & 1 != 0;
            if let Some(body) = part.from(12).filter(|_| is_ours && its & flags != 0) {
                let is_backwards = how >> 30 & 1 != 0;
                let is_as_read = how >> 28 & 1 != 0;
                let is_turned = if is_as_read {
                    is_backwards
                } else {
                    is_backwards != row.from_right
                };
                if is_turned {
                    row.pieces.reverse();
                }
                let _ = one(row, how & 0xff, body, sorts);
                if is_turned {
                    row.pieces.reverse();
                }
            }
            from += (size as usize).max(12);
        }
        at += (long as usize).max(16);
    }
    for at in (0..row.len()).rev() {
        if row.pieces[at].glyph == GONE {
            row.delete(at);
        }
    }
    true
}
fn become_glyph(piece: &mut Piece, glyph: u16, sorts: Sorts) {
    piece.glyph = glyph;
    piece.props = if sorts.are_known() {
        sorts.props(glyph)
    } else {
        piece.props
    };
    // (What is not to be seen stays so whatever it becomes, unless others go into it.)
    if !piece.has(is::UNSEEN) {
        piece.props |= SWAPPED;
    }
}
fn one(row: &mut Row, kind: u32, body: &[u8], sorts: Sorts) -> Option<()> {
    match kind {
        0 => {
            let (mut start, mut end) = (0, 0);
            Machine::read(body, 4)?.walk(row, |row, at, step| {
                if step.bits & 0x8000 != 0 {
                    start = *at;
                }
                if step.bits & 0x2000 != 0 {
                    end = (*at + 1).min(row.len());
                }
                if step.bits & 15 != 0 && start < end {
                    rearrange(row, start, end, step.bits & 15);
                }
            });
        }
        1 => {
            let others = body.to32(16)?;
            let (mut mark, mut is_marked) = (0, false);
            Machine::read(body, 8)?.walk(row, |row, at, step| {
                if *at >= row.len() && !is_marked || row.len() == 0 {
                    return;
                }
                let here = (*at).min(row.len() - 1);
                for (which, place) in [(step.a, mark), (step.b, here)] {
                    let table = (which != GONE)
                        .then(|| others.to32(4 * usize::from(which)))
                        .flatten();
                    let glyph = table.and_then(|table| of(table, row.pieces[place].glyph));
                    if let Some(glyph) = glyph {
                        become_glyph(&mut row.pieces[place], glyph, sorts);
                    }
                }
                if step.bits & Step::MARKS != 0 {
                    (mark, is_marked) = (*at, true);
                }
            });
        }
        2 => {
            let machine = Machine::read(body, 6)?;
            let [actions, parts, ligatures] = [16, 20, 24].map(|at| machine.table.to32(at));
            let (actions, parts, ligatures) = (actions?, parts?, ligatures?);
            let mut kept: Vec<usize> = Vec::new();
            machine.walk(row, |row, at, step| {
                if step.bits & 0x8000 != 0 {
                    if kept.last() == Some(at) {
                        kept.pop();
                    }
                    if kept.len() == 64 {
                        kept.remove(0);
                    }
                    kept.push(*at);
                }
                if step.bits & 0x2000 != 0 && !kept.is_empty() && *at < row.len() {
                    ligate(
                        row,
                        &mut kept,
                        actions.from(4 * usize::from(step.a)),
                        parts,
                        ligatures,
                        sorts,
                    );
                }
            });
        }
        4 => {
            for piece in &mut row.pieces {
                if let Some(glyph) = of(body, piece.glyph) {
                    become_glyph(piece, glyph, sorts);
                }
            }
        }
        5 => {
            let machine = Machine::read(body, 8)?;
            let glyphs = machine.table.to32(16)?;
            let mut mark = 0;
            machine.walk(row, |row, at, step| {
                let place = *at;
                let many = usize::from(step.bits & 0x1f);
                if step.b != GONE && many > 0 {
                    let is_before = step.bits & 0x400 != 0;
                    *at += insert(row, glyphs, step.b, many, mark, is_before);
                }
                if step.bits & Step::MARKS != 0 {
                    mark = place;
                }
                let many = usize::from(step.bits >> 5 & 0x1f);
                if step.a != GONE && many > 0 {
                    let is_before = step.bits & 0x800 != 0;
                    let is_end = *at >= row.len();
                    let new = insert(row, glyphs, step.a, many, *at, is_before);
                    // (With what was put in it goes on, or, if it stays, begins there.)
                    if step.bits & Step::STAYS == 0 && !is_end {
                        *at += new;
                    }
                }
            });
        }
        _ => return None,
    }
    Some(())
}
/// Moves up to two glyphs of a stretch from one end to the other: `A` and `B` at its beginning, `C` and `D` at its
/// end, `x` what is between.
fn rearrange(row: &mut Row, from: usize, to: usize, verb: u16) {
    // How many go from the beginning to the end, and from the end to the beginning; and whether two of them turn.
    let (left, right, turns_left, turns_right) = match verb {
        1 => (1, 0, false, false),
        2 => (0, 1, false, false),
        3 => (1, 1, false, false),
        4 => (2, 0, false, false),
        5 => (2, 0, true, false),
        6 => (0, 2, false, false),
        7 => (0, 2, false, true),
        8 => (1, 2, false, false),
        9 => (1, 2, false, true),
        10 => (2, 1, false, false),
        11 => (2, 1, true, false),
        12 => (2, 2, false, false),
        13 => (2, 2, true, false),
        14 => (2, 2, false, true),
        _ => (2, 2, true, true),
    };
    let long = to - from;
    if long < left + right {
        return;
    }
    row.merge(from, to);
    let its = &row.pieces[from..to];
    let turned = |part: &[Piece], turns: bool| {
        let mut part = part.to_vec();
        if turns {
            part.reverse();
        }
        part
    };
    let start = turned(&its[..left], turns_left);
    let end = turned(&its[long - right..], turns_right);
    let new = [&end[..], &its[left..long - right], &start[..]].concat();
    row.pieces.splice(from..to, new);
}
/// The glyphs that were remembered become one, or several. The last one that was remembered comes first.
fn ligate(
    row: &mut Row,
    kept: &mut Vec<usize>,
    actions: Option<&[u8]>,
    parts: &[u8],
    ligatures: &[u8],
    sorts: Sorts,
) {
    let Some(actions) = actions else { return };
    let mut left = kept.len();
    let mut which = 0_usize;
    for i in 0.. {
        let Some(action) = actions.u32(4 * i) else {
            return;
        };
        let Some(next) = left.checked_sub(1) else {
            kept.clear();
            return;
        };
        left = next;
        let at = kept[left];
        // (Thirty bits, of which the first is the sign.)
        let by = (action << 2).cast_signed() >> 2;
        let part = i64::from(row.pieces[at].glyph) + i64::from(by);
        let value = usize::try_from(part)
            .ok()
            .and_then(|part| parts.u16(2 * part));
        let Some(value) = value else { return };
        which += usize::from(value);
        if action >> 30 != 0 {
            let Some(glyph) = ligatures.u16(2 * which) else {
                return;
            };
            become_glyph(&mut row.pieces[at], glyph, sorts);
            row.pieces[at].props |= SWAPPED;
            let end = kept[kept.len() - 1] + 1;
            for gone in kept.drain(left + 1..) {
                row.pieces[gone].glyph = GONE;
                row.pieces[gone].props |= LIGATED;
            }
            row.merge(at, end);
        }
        if action >> 31 != 0 {
            return;
        }
    }
}
/// Puts glyphs beside another one; says how many there are more.
fn insert(
    row: &mut Row,
    glyphs: &[u8],
    first: u16,
    many: usize,
    beside: usize,
    is_before: bool,
) -> usize {
    let new = |i: usize| glyphs.u16(2 * (usize::from(first) + i));
    let Some(new) = (0..many).map(new).collect::<Option<Vec<u16>>>() else {
        return 0;
    };
    let its = beside.min(row.len().saturating_sub(1));
    let Some(piece) = row.pieces.get(its).copied() else {
        return 0;
    };
    row.work -= many as i64 * 4;
    if row.work < 0 {
        return 0;
    }
    let to = if is_before {
        beside.min(row.len())
    } else {
        (beside + 1).min(row.len())
    };
    row.pieces.splice(
        to..to,
        new.iter().map(|glyph| Piece {
            glyph: *glyph,
            ..piece
        }),
    );
    many
}

/// Does what `kerx` says: distances between pairs, and marks that hang on glyphs. False: there is none.
pub fn place(row: &mut Row, table: &[u8], hooks: Option<&[u8]>, mask: u32) -> bool {
    let Some(parts) = table.u32(4) else {
        return false;
    };
    let mut is_hung = false;
    let mut at = 8;
    for _ in 0..parts.min(256) {
        let Some(part) = table.from(at) else { break };
        let (Some(long), Some(how)) = (part.u32(0), part.u32(4)) else {
            break;
        };
        if how >> 31 == 0 {
            let is_across = how >> 30 & 1 != 0;
            // (All of it goes from left to right, or all of it back.)
            let is_turned = (how >> 28 & 1 != 0) != row.from_right;
            along(row, is_turned, is_across, &mut is_hung, |row| {
                match how & 0xff {
                    1 => around(row, part, is_across),
                    4 => hang(row, part, hooks, is_turned),
                    kind => pairs(row, part, kind, is_across, mask),
                };
            });
        }
        at += (long as usize).max(12);
    }
    true
}
/// Has a part of the distances done as it wants the row to stand.
fn along(
    row: &mut Row,
    is_turned: bool,
    is_across: bool,
    is_hung: &mut bool,
    act: impl FnOnce(&mut Row),
) {
    if is_across && !std::mem::replace(is_hung, true) {
        // What goes up or down takes all that follows with it.
        for piece in &mut row.pieces {
            piece.is_joined = true;
            piece.chain = if row.from_right { 1 } else { -1 };
        }
    }
    if is_turned {
        row.pieces.reverse();
    }
    act(row);
    if is_turned {
        row.pieces.reverse();
    }
}

/// What there is in the older table of distances (`kern`) as Apple writes it: a machine, and something that goes up
/// or down.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Older {
    pub has_machine: bool,
    pub goes_across: bool,
}
/// Its parts: how each is meant, and where it begins.
fn older(table: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let many = if table.u32(0) == Some(0x1_0000) {
        table.u32(4).unwrap_or(0).min(256)
    } else {
        0
    };
    let mut at = 8;
    (0..many).map_while(move |_| {
        let part = table.from(at)?;
        at += (part.u32(0)? as usize).max(8);
        Some((part.u16(4)?, part))
    })
}
/// (`None`: it is no such table.)
pub fn look_older(table: &[u8]) -> Option<Older> {
    let mut its = None;
    // (Those for lines that go down are not meant, nor those that vary.)
    for (how, _) in older(table) {
        let its = its.get_or_insert_with(Older::default);
        if how & 0xa000 == 0 {
            its.has_machine |= how & 0xff == 1;
            its.goes_across |= how & 0x4000 != 0;
        }
    }
    its
}
pub fn place_older(row: &mut Row, table: &[u8], mask: u32) {
    let mut is_hung = false;
    for (how, part) in older(table) {
        if how & 0xa000 != 0 {
            continue;
        }
        let is_across = how & 0x4000 != 0;
        let is_turned = row.from_right;
        along(row, is_turned, is_across, &mut is_hung, |row| {
            match how & 0xff {
                1 => older_machine(row, part, is_across),
                kind => {
                    let by = |a, b| older_pair(part, kind, a, b);
                    distances(row, by, is_across, mask);
                    Some(())
                }
            };
        });
    }
}
fn older_pair(part: &[u8], kind: u16, a: u16, b: u16) -> Option<i16> {
    let body = part.from(8)?;
    match kind {
        0 => {
            let key = u32::from(a) << 16 | u32::from(b);
            let its = |i: usize| body.u32(8 + 6 * i);
            let i = first(body.u16(0)?.into(), |i| {
                its(i).is_some_and(|its| its >= key)
            })?;
            (its(i)? == key).then(|| body.i16(12 + 6 * i))?
        }
        2 => {
            // Sorts of glyphs, each written as how far into the part its row is.
            let sort = |at: u16, glyph: u16| {
                let sorts = part.from(at.into())?;
                let i = glyph
                    .checked_sub(sorts.u16(0)?)
                    .filter(|i| *i < sorts.u16(2).unwrap_or(0));
                i.map_or(Some(0), |i| sorts.u16(4 + 2 * usize::from(i)))
            };
            let left = sort(body.u16(2)?, a)?.max(body.u16(6)?);
            let right = sort(body.u16(4)?, b)?;
            part.i16(usize::from(left) + usize::from(right))
        }
        3 => {
            // Few glyphs, few sorts, few distances: all of them in bytes.
            let (many, distances) = (body.u16(0)?, usize::from(body.u8(2)?));
            let (lefts, rights) = (usize::from(body.u8(3)?), usize::from(body.u8(4)?));
            if a >= many || b >= many {
                return None;
            }
            let sorts = body.from(6 + 2 * distances)?;
            let left = usize::from(sorts.u8(a.into())?);
            let right = usize::from(sorts.u8(usize::from(many) + usize::from(b))?);
            if left >= lefts || right >= rights {
                return None;
            }
            let which = sorts.u8(2 * usize::from(many) + left * rights + right)?;
            body.i16(6 + 2 * usize::from(which))
        }
        _ => None,
    }
}
/// A machine as it was written before: its sorts and what it does are bytes, and a state is where its row begins.
fn older_machine(row: &mut Row, part: &[u8], is_across: bool) -> Option<()> {
    let body = part.from(8)?;
    let [many, sorts, states, steps] = [body.u16(0)?, body.u16(2)?, body.u16(4)?, body.u16(6)?];
    let sorts = body.from(sorts.into())?;
    let (from, long) = (sorts.u16(0)?, sorts.u16(2)?);
    let sort = |glyph: Option<u16>| match glyph {
        None => 0,
        Some(GONE) => 2,
        Some(glyph) => {
            let i = glyph.checked_sub(from).filter(|i| *i < long);
            let its = i.and_then(|i| sorts.u8(4 + usize::from(i)));
            its.map(u16::from).filter(|its| *its < many).unwrap_or(1)
        }
    };
    let step = |state: u16, glyph: Option<u16>| {
        let which = body.u8(usize::from(state) + usize::from(sort(glyph)))?;
        let step = body.from(usize::from(steps) + 4 * usize::from(which))?;
        Some(Step {
            next: step.u16(0)?,
            bits: step.u16(2)?,
            a: 0,
            b: 0,
        })
    };
    let mut kept = Vec::new();
    walk(row, states, step, |row, at, step| {
        if step.bits & 0x8000 != 0 {
            keep(&mut kept, *at);
        }
        let values = usize::from(step.bits & 0x3fff);
        if values != 0 {
            let value = |i: usize| body.i16(values + 2 * i);
            pull(row, &mut kept, value, is_across);
        }
    });
    Some(())
}
fn pairs(row: &mut Row, part: &[u8], kind: u32, is_across: bool, mask: u32) -> Option<()> {
    let body = part.from(12)?;
    let by = |a: u16, b: u16| -> Option<i16> {
        match kind {
            0 => {
                let key = u32::from(a) << 16 | u32::from(b);
                let many = body.u32(0)? as usize;
                let its = |i: usize| body.u32(16 + 6 * i);
                let i = first(many, |i| its(i).is_some_and(|its| its >= key))?;
                (its(i)? == key).then(|| body.i16(20 + 6 * i))?
            }
            2 => {
                let sort = |at: usize, glyph: u16| {
                    Some(usize::from(of(part.to32(at)?, glyph).unwrap_or(0)))
                };
                let at = sort(16, a)? + sort(20, b)?;
                part.to32(24)?.i16(at)
            }
            6 => {
                let is_long = body.u32(0)? & 1 != 0;
                let place = |at: usize, glyph: u16| {
                    Some(usize::from(of(part.to32(at)?, glyph).unwrap_or(0)))
                };
                let i = place(20, a)? + place(24, b)?;
                let table = part.to32(28)?;
                if is_long {
                    table.i32(4 * i).map(|v| v as i16)
                } else {
                    table.i16(2 * i)
                }
            }
            _ => None,
        }
    };
    distances(row, by, is_across, mask);
    Some(())
}
/// Moves the glyphs of each pair to or from each other.
fn distances(row: &mut Row, by: impl Fn(u16, u16) -> Option<i16>, is_across: bool, mask: u32) {
    let mut last: Option<usize> = None;
    for i in 0..row.len() {
        let piece = row.pieces[i];
        if piece.is_mark_glyph() || piece.is_unseen() {
            continue;
        }
        let Some(before) = last.replace(i).filter(|_| piece.mask & mask != 0) else {
            continue;
        };
        let by = i32::from(by(row.pieces[before].glyph, piece.glyph).unwrap_or(0));
        if is_across {
            row.pieces[i].dy = by;
        } else {
            let half = by >> 1;
            row.pieces[before].advance += half;
            row.pieces[i].advance += by - half;
            row.pieces[i].dx += by - half;
        }
    }
}
/// Distances that depend on what stands around.
fn around(row: &mut Row, part: &[u8], is_across: bool) -> Option<()> {
    let machine = Machine::read(part.from(12)?, 6)?;
    let values = machine.table.to32(16)?;
    let mut kept = Vec::new();
    machine.walk(row, |row, at, step| {
        if step.bits & 0x2000 != 0 {
            kept.clear();
        }
        if step.bits & 0x8000 != 0 {
            keep(&mut kept, *at);
        }
        if step.a != GONE {
            let value = |i: usize| values.i16(2 * (usize::from(step.a) + i));
            pull(row, &mut kept, value, is_across);
        }
    });
    Some(())
}
/// (Of more than eight none is remembered.)
fn keep(kept: &mut Vec<usize>, at: usize) {
    if kept.len() < 8 {
        kept.push(at);
    } else {
        kept.clear();
    }
}
/// Moves the glyphs that were remembered, the last one first, each by a value. An odd value is the last one.
fn pull(
    row: &mut Row,
    kept: &mut Vec<usize>,
    value: impl Fn(usize) -> Option<i16>,
    is_across: bool,
) {
    for i in 0.. {
        let (Some(its), Some(value)) = (kept.pop(), value(i)) else {
            break;
        };
        if let Some(piece) = row.pieces.get_mut(its) {
            let by = i32::from(value & !1);
            if !is_across {
                piece.advance += by;
                piece.dx += by;
            } else if by == -0x8000 {
                // Back to the line.
                (piece.dy, piece.chain, piece.is_joined) = (0, 0, false);
            } else if piece.chain != 0 {
                piece.dy += by;
            }
        }
        if value & 1 != 0 {
            break;
        }
    }
    kept.clear();
}
/// Marks that hang on a glyph before them.
fn hang(row: &mut Row, part: &[u8], hooks: Option<&[u8]>, is_turned: bool) -> Option<()> {
    let machine = Machine::read(part.from(12)?, 6)?;
    let how = machine.table.u32(16)?;
    let actions = machine.table.from((how & 0xff_ffff) as usize)?;
    let hook = |glyph: u16, which: u16| {
        let hooks = hooks?;
        let at = of(hooks.to32(4)?, glyph)?;
        let row = hooks.to32(8)?.from(at.into())?;
        let which = usize::from(which);
        (which < row.u32(0)? as usize)
            .then(|| Some([row.i16(4 + 4 * which)?, row.i16(6 + 4 * which)?]))?
    };
    let mut mark: Option<usize> = None;
    machine.walk(row, |row, at, step| {
        if let Some(mark) = mark.filter(|_| step.a != GONE && *at < row.len()) {
            let i = usize::from(step.a);
            let (on, its) = (row.pieces[mark].glyph, row.pieces[*at].glyph);
            let ends = match how >> 30 {
                1 => {
                    let which = [actions.u16(4 * i), actions.u16(4 * i + 2)];
                    which[0]
                        .zip(which[1])
                        .and_then(|(a, b)| Some([hook(on, a)?, hook(its, b)?]))
                }
                2 => {
                    let v = |k: usize| actions.i16(8 * i + 2 * k);
                    (|| Some([[v(0)?, v(1)?], [v(2)?, v(3)?]]))()
                }
                _ => None,
            };
            if let Some([a, b]) = ends {
                let piece = &mut row.pieces[*at];
                piece.dx = i32::from(a[0]) - i32::from(b[0]);
                piece.dy = i32::from(a[1]) - i32::from(b[1]);
                piece.is_joined = false;
                let by = (mark.cast_signed() - at.cast_signed()) as i16;
                piece.chain = if is_turned { -by } else { by };
            }
        }
        if step.bits & Step::MARKS != 0 {
            mark = Some(*at);
        }
    });
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(glyphs: &[u16], from_right: bool) -> Row {
        let piece = |(i, glyph): (usize, &u16)| Piece {
            glyph: *glyph,
            advance: 1000,
            mask: 1,
            ..Piece::new('a', i as u32)
        };
        Row {
            pieces: glyphs.iter().enumerate().map(piece).collect(),
            from_right,
            work: 1000,
            most: 100,
            ..Row::default()
        }
    }
    fn words(all: &[u16]) -> Vec<u8> {
        all.iter().flat_map(|word| word.to_be_bytes()).collect()
    }
    /// A table with one part.
    fn table(how: u16, body: Vec<u8>) -> Vec<u8> {
        let long = 8 + body.len() as u16;
        let mut all = words(&[1, 0, 0, 1, 0, long, how, 0]);
        all.extend(body);
        all
    }
    fn placed(table: &[u8], glyphs: &[u16], from_right: bool) -> Vec<[i32; 3]> {
        let mut row = row(glyphs, from_right);
        place_older(&mut row, table, 1);
        let of = |piece: &Piece| [piece.advance - 1000, piece.dx, piece.dy];
        row.pieces.iter().map(of).collect()
    }

    #[test]
    fn older_pairs_come_in_three_ways() {
        let list = [1, 6, 0, 0, 5, 6, (-40_i16).cast_unsigned()];
        // Two sorts on each side: 5 is of the left one that counts, 6 of the right one.
        let sorts = [
            4,
            16,
            24,
            32,
            5,
            1,
            36,
            0,
            6,
            1,
            2,
            0,
            0,
            0,
            0,
            (-40_i16).cast_unsigned(),
        ];
        let few = [7, 0x0202, 0x0200, 0, (-40_i16).cast_unsigned()];
        let mut few = words(&few);
        few.extend([0, 0, 0, 0, 0, 1, 0]);
        few.extend([0, 0, 0, 0, 0, 0, 1]);
        few.extend([0, 0, 0, 1]);
        for (how, body) in [(0, words(&list)), (2, words(&sorts)), (3, few)] {
            let table = table(how, body);
            assert_eq!(look_older(&table), Some(Older::default()));
            let left = placed(&table, &[5, 6, 6], false);
            assert_eq!(left, [[-20, 0, 0], [-20, -20, 0], [0; 3]], "{how}");
            // As it is read from the right, 6 stands left of 5.
            let right = placed(&table, &[6, 5], true);
            assert_eq!(right, [[-20, -20, 0], [-20, 0, 0]], "{how}");
        }
    }
    #[test]
    fn an_older_machine_remembers_and_pulls() {
        // Sorts: 5 is the fourth. States of five bytes, the first two the same; steps: none, remember, pull.
        let mut body = words(&[5, 10, 16, 32, 0, 5, 1]);
        body.extend([4, 0]);
        body.extend([0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 2, 2, 2, 2, 1, 0]);
        let steps = [16, 0, 26, 0x8000, 16, 44, (-30_i16 | 1).cast_unsigned()];
        body.extend(words(&steps));
        let its = table(1, body);
        assert_eq!(
            look_older(&its),
            Some(Older {
                has_machine: true,
                goes_across: false
            })
        );
        assert_eq!(
            placed(&its, &[7, 5, 7, 7], false),
            [[0; 3], [-30, -30, 0], [0; 3], [0; 3]]
        );
        let mut damaged = its;
        for at in 0..damaged.len() {
            for value in [0, 0xff] {
                let was = std::mem::replace(&mut damaged[at], value);
                let _ = placed(&damaged, &[7, 5, 7, 7], true);
                damaged[at] = was;
            }
        }
    }
}
