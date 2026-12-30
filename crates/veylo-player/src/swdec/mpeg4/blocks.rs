//! The coefficients of blocks (7.4 of ISO/IEC 14496-2).

use super::super::codes::{Bits, Damaged, Done, Run};
use super::super::cosine::Block;
use super::header::{difference, Weights};
use super::tables::*;

/// What a block that needs no other picture leaves for the one below it, or for the one beside it.
#[derive(Clone, Copy)]
pub(super) struct Edge {
    /// Its first coefficient.
    pub first: i16,
    /// The others of its first row, or of its first column, as the stream has them.
    pub more: [i16; 7],
}
/// What stands for one that is not there.
pub(super) const NO_EDGE: Edge = Edge {
    first: 1024,
    more: [0; 7],
};
/// The neighbours of a block.
pub(super) struct Near<'a> {
    pub left: &'a Edge,
    pub above: &'a Edge,
    /// The first coefficient of the one between them.
    pub corner: i16,
    /// The quantisers of both.
    pub q: [u8; 2],
}

/// How the first coefficient of a block is told.
#[derive(Clone, Copy)]
pub(super) enum First {
    /// By a code of its own, before the others.
    Own,
    /// Like the others.
    Alike,
    /// It was told before: this is its difference.
    Told(i16),
}
/// How a macroblock is read.
#[derive(Clone, Copy)]
pub(super) struct Way<'a> {
    pub q: u8,
    pub weights: Option<&'a [Weights; 2]>,
    /// All coefficients come in the order for fields.
    pub upright: bool,
    /// Their codes can be read backward as well.
    pub backward: bool,
    /// The largest first coefficient there is.
    pub top: i32,
}

/// The difference between a first coefficient and what is foreseen, by its own code (tables B-13 to B-15).
pub(super) fn first(bits: &mut Bits, luma: bool) -> Done<i16> {
    bits.fill();
    let next = bits.peek(12);
    let zeros = (next << 20).leading_zeros();
    let second = next >> 10 & 1;
    let (code, long) = match (luma, zeros) {
        (true, 0) => (2, 2 - second),
        (true, 1) => (3, 3 - 3 * (next >> 9 & 1)),
        (true, ..=10) => (zeros + 1, zeros + 2),
        (false, 0) => (2, 1 - second),
        (false, ..=11) => (zeros + 1, zeros + 1),
        _ => return Err(Damaged),
    };
    bits.skip(code);
    let v = difference(bits, long);
    if long > 8 {
        bits.read(1);
    }
    Ok(v as i16)
}

/// Reads the coefficients of block `i` of a macroblock that needs no other picture, foresees and scales
/// them. `some`: more than the first one is told of; `foreseen`: these are, too. What is left for the
/// blocks below and beside it: its first row, and its first column.
#[inline(always)]
pub(super) fn own(
    bits: &mut Bits,
    way: Way,
    (i, how, some, foreseen): (usize, First, bool, bool),
    near: Near,
    out: &mut Block,
) -> Done<[Edge; 2]> {
    // (Lent as a copy: so what is there of the bits need not lie in memory for all the rest.)
    let read = match way.backward {
        true => own_apart::<true>,
        false => own_apart::<false>,
    };
    let mut lent = *bits;
    let done = read(&mut lent, way, (i, how, some, foreseen), near, out);
    *bits = lent;
    done
}
#[inline(never)]
fn own_apart<const BACK: bool>(
    bits: &mut Bits,
    way: Way,
    (i, how, some, foreseen): (usize, First, bool, bool),
    near: Near,
    out: &mut Block,
) -> Done<[Edge; 2]> {
    let mut all = *bits;
    let q = i32::from(way.q);
    let scale = i32::from(SCALES[usize::from(i > 3)][usize::from(way.q & 31)]);
    let mut more = match how {
        First::Own => first(&mut all, i < 4)?,
        First::Alike => 0,
        First::Told(v) => v,
    };
    // From the block above, or from the one beside it: whichever way changes less.
    let across = (near.left.first - near.corner).unsigned_abs();
    let down = (near.corner - near.above.first).unsigned_abs();
    let upper = across < down;
    let order = match (way.upright, foreseen, upper) {
        (true, ..) | (_, true, false) => DOWN,
        (_, true, true) => ACROSS,
        _ => 0,
    };
    // Those that are something, a bit for each place.
    let mut there = 0u64;
    let coefficients = &mut out.all;
    if some {
        let places = &PLACES[order];
        let mut at = usize::from(!matches!(how, First::Alike));
        loop {
            let (zeros, v, sign);
            (all, zeros, v, sign) = next::<0, BACK>(all)?;
            at += usize::from(zeros % LAST);
            if at > 63 {
                return Err(Damaged);
            }
            let place = places[at] & 63;
            at += 1;
            coefficients[usize::from(place)] = ((v ^ sign) - sign) as i16;
            there |= 1 << place;
            if zeros >= LAST {
                break;
            }
        }
        if matches!(how, First::Alike) {
            more = std::mem::take(&mut coefficients[0]);
            there &= !1;
        }
    }
    *bits = all;
    let from = if upper { near.above } else { near.left };
    let guess = nearest(i32::from(from.first), scale);
    let first = ((i32::from(more) + guess) * scale).clamp(-2048, way.top);
    if foreseen {
        let (step, by) = match upper {
            true => (8, i32::from(near.q[1])),
            false => (1, i32::from(near.q[0])),
        };
        for (k, more) in from.more.iter().enumerate().filter(|(_, more)| **more != 0) {
            let mut more = i32::from(*more);
            if by != q {
                // (As if it had the same quantiser.)
                more = nearest(more * by, q);
            }
            let place = (k + 1) * step;
            let v = &mut coefficients[place];
            *v = (i32::from(*v) + more).clamp(-2048, 2047) as i16;
            there |= 1 << place;
        }
    }
    let first = first as i16;
    let of = |step: usize| Edge {
        first,
        more: std::array::from_fn(|k| coefficients[(k + 1) * step]),
    };
    let edges = [of(8), of(1)];
    // Now they are scaled.
    let (mut reach, mut size, mut odd) = (0, 0u32, first);
    let (times, less) = (2 * q, (q - 1) | 1);
    while there > 0 {
        let place = there.trailing_zeros() as usize;
        there &= there - 1;
        let Some(coefficient) = coefficients.get_mut(place) else {
            break;
        };
        let v = i32::from(*coefficient);
        let sign = v >> 31;
        let far = v.abs();
        let far = match way.weights {
            Some([weights, _]) => (far * i32::from(weights[place]) * times) >> 4,
            None if far > 0 => far * times + less,
            None => 0,
        };
        let far = far.min(2047 - sign);
        *coefficient = ((far ^ sign) - sign) as i16;
        odd ^= *coefficient;
        reach |= place;
        size += far as u32;
    }
    coefficients[0] = first;
    if way.weights.is_some() && odd & 1 == 0 {
        // (So that two transforms that are not quite the same do not drift apart.)
        coefficients[63] ^= 1;
        size += 1;
    }
    (out.reach, out.size) = (reach as u8, size);
    Ok(edges)
}

/// The number nearest to `a / b`, the one farther from zero where two are.
#[inline(always)]
fn nearest(a: i32, b: i32) -> i32 {
    (a + b / 2 * a.signum()) / b
}

/// Reads the blocks of a macroblock that is made from another picture, a bit in `these` for each that there
/// is, and scales their coefficients.
#[inline(always)]
pub(super) fn others(bits: &mut Bits, way: Way, these: u32, out: &mut [Block; 6]) -> Done {
    let read = match (way.weights, way.backward) {
        (Some(_), false) => some::<true, false>,
        (None, false) => some::<false, false>,
        (Some(_), true) => some::<true, true>,
        (None, true) => some::<false, true>,
    };
    let mut lent = *bits;
    let done = read(&mut lent, way, these, out);
    *bits = lent;
    done
}
#[inline(never)]
fn some<const WEIGHTED: bool, const BACK: bool>(
    bits: &mut Bits,
    way: Way,
    mut these: u32,
    out: &mut [Block; 6],
) -> Done {
    // (A copy that stays in registers.)
    let mut all = *bits;
    let places = &PLACES[if way.upright { DOWN } else { 0 }];
    let weights = way.weights.map_or(&WEIGHTS, |weights| &weights[1]);
    let q = i32::from(way.q);
    let (times, less) = (2 * q, (q - 1) | 1);
    while these > 0 {
        let i = these.trailing_zeros() as usize;
        these &= these - 1;
        let Some(block) = out.get_mut(i) else {
            break;
        };
        let (mut at, mut reach, mut size, mut odd) = (0, 0, 0u32, 0);
        loop {
            let (zeros, v, sign);
            (all, zeros, v, sign) = next::<1, BACK>(all)?;
            at += usize::from(zeros % LAST);
            if at > 63 {
                return Err(Damaged);
            }
            let place = usize::from(places[at] & 63);
            at += 1;
            // (Some cameras tell of one that is nothing.)
            let some = i32::from(v > 0);
            let v = match WEIGHTED {
                true => ((2 * v + some) * i32::from(weights[place]) * q) >> 4,
                false => v * times + less * some,
            };
            let v = (v.min(2047 - sign) ^ sign) - sign;
            block.all[place] = v as i16;
            odd ^= v;
            reach |= place;
            // (Less one where it is below zero.)
            size = size.wrapping_add((v ^ sign) as u32);
            if zeros >= LAST {
                break;
            }
        }
        if WEIGHTED && odd & 1 == 0 {
            block.all[63] ^= 1;
        }
        // (The first one is not part of it; and what lacks above is not more than their number.)
        let first = u32::from(block.all[0].unsigned_abs());
        block.reach = reach as u8;
        block.size = size.wrapping_add(at as u32).saturating_sub(first);
    }
    *bits = all;
    Ok(())
}
/// The next coefficient: the zeros before it ([`LAST`] more for the last one), how far it is from zero, and
/// its sign, all ones where it is below. `OF`: 0 for blocks that need no other picture.
#[inline(always)]
fn next<const OF: usize, const BACK: bool>(mut bits: Bits) -> Done<(Bits, u8, i32, i32)> {
    if BACK {
        return backward(OF, bits);
    }
    bits.fill_to(13);
    let run = RUN[OF].next(&bits);
    bits.skip(u32::from(run.bits));
    if run.zeros >= APART {
        return apart(OF, bits, run);
    }
    Ok((bits, run.zeros, i32::from(run.v), i32::from(run.sign)))
}
/// The same by codes that can be read backward. (Hardly anybody has them: so they are looked for one after
/// the other.)
#[inline(never)]
fn backward(of: usize, mut bits: Bits) -> Done<(Bits, u8, i32, i32)> {
    bits.fill();
    if bits.peek(4) == 0 {
        // Number by number, and what tells of that at either end.
        bits.skip(5);
        let zeros = bits.take(7) as u8;
        bits.skip(1);
        let v = bits.take(11) as i32;
        bits.fill();
        bits.skip(5);
        let sign = -(bits.take(1) as i32);
        return Ok((bits, zeros, v, sign));
    }
    let next = bits.peek(15);
    let found = RUNS_BACK
        .iter()
        .find(|run| next >> (15 - run.0) == u32::from(run.1));
    let (long, _, own, other) = found.ok_or(Damaged)?;
    let [zeros, v] = [own, other][of];
    bits.skip(u32::from(*long));
    let sign = -(bits.take(1) as i32);
    Ok((bits, *zeros, i32::from(*v), sign))
}
/// A coefficient for which there is no code of its own: farther from zero than those that have one, or after
/// more zeros, or told number by number. The zeros before it, how far it is from zero, and its sign. `of`:
/// 0 for blocks that need no other picture; `run`: what the code said. (What is left of the bits comes back,
/// so that they need not lie in memory.)
#[inline(never)]
fn apart(of: usize, mut bits: Bits, run: Run) -> Done<(Bits, u8, i32, i32)> {
    if run.bits == 0 {
        return Err(Damaged);
    }
    bits.fill();
    let how = bits.peek(2);
    if how == 3 {
        bits.skip(2);
        let zeros = bits.take(7) as u8;
        bits.skip(1);
        let v = (bits.take(12) as i32) << 20 >> 20;
        bits.skip(1);
        return Ok((bits, zeros, v.abs(), v >> 31));
    }
    bits.skip(how / 2 + 1);
    let run = RUN[of].next(&bits);
    bits.skip(u32::from(run.bits));
    if run.zeros >= APART {
        return Err(Damaged);
    }
    let (zeros, v) = (run.zeros, run.v);
    let (zeros, v) = if how < 2 {
        (zeros, v + FARTHEST[of][usize::from(zeros % APART)])
    } else {
        let more = LONGEST[of][usize::from(zeros / LAST % 2)][usize::from(v % 32)] + 1;
        if zeros % LAST + more >= LAST {
            return Err(Damaged);
        }
        (zeros + more, v)
    };
    Ok((bits, zeros, i32::from(v), i32::from(run.sign)))
}
