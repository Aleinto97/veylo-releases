//! The coefficients of a macroblock (7.2 to 7.4 of H.262).

use super::super::cosine::Block;
use super::bits::{Bits, Damaged, Done};
use super::header::{Kind, Picture, Weights};
use super::tables::*;

/// Reads the blocks of a macroblock, a bit in `these` for each that there is, and multiplies their
/// coefficients with their weights and with `scale`. `old`: it is MPEG-1; `own`: it needs no other
/// picture; `before`: the first coefficients of the last blocks that did not either, of luma and of both
/// kinds of chroma.
#[inline(never)]
pub(super) fn blocks(
    bits: &mut Bits,
    (picture, weights, old): (&Picture, &[Weights; 4], bool),
    mut these: u32,
    own: bool,
    scale: u8,
    before: &mut [i32; 3],
    out: &mut [Block; 12],
) -> Done {
    // (A copy that stays in registers.)
    let mut all = *bits;
    let places = &PLACES[picture.order];
    let runs = &RUNS[if own { picture.codes } else { 0 }];
    while these > 0 {
        let i = these.trailing_zeros() as usize;
        these &= these - 1;
        let block = &mut out[i % 12];
        // Of luma, or of one of the two of chroma.
        let c = if i < 4 { 0 } else { 1 + i % 2 };
        let weights = &weights[usize::from(!own) + if c > 0 { 2 } else { 0 }];
        let mut at = 0;
        let mut odd = 0;
        all.fill();
        if own {
            let size = u32::from(SIZE[usize::from(c > 0)].read(&mut all)?);
            let more = all.take(size) as i32;
            // (Those below the middle are below zero.)
            let more = if size > 0 && more >> (size - 1) == 0 {
                more + 1 - (1 << size)
            } else {
                more
            };
            before[c] = before[c].wrapping_add(more);
            let first = (before[c] << (3 - picture.finer)).clamp(-2048, 2047);
            block.all[0] = first as i16;
            odd = first;
            at = 1;
            if picture.kind == Kind::Rough {
                continue;
            }
        } else if all.peek(1) > 0 {
            // (No block begins with its end: so the shortest code is another one here.)
            let v = if all.peek(2) & 1 > 0 { -1 } else { 1 };
            let v = scaled(v, false, weights[0], scale, old);
            all.skip(2);
            block.all[0] = v as i16;
            odd = v;
            at = 1;
        }
        let (mut reach, mut size) = (0, 0);
        loop {
            all.fill();
            let run = runs.of(all.peek(17));
            all.skip(u32::from(run.bits));
            let (zeros, v) = match run.zeros {
                OVER if run.bits > 0 => break,
                OVER => return Err(Damaged),
                APART => apart(&mut all, old),
                zeros => (zeros, i32::from(run.v)),
            };
            at += usize::from(zeros);
            let Some(place) = places.get(at) else {
                return Err(Damaged);
            };
            let place = usize::from(place & 63);
            at += 1;
            let v = scaled(v, own, weights[place], scale, old);
            block.all[place] = v as i16;
            odd ^= v;
            reach |= place;
            size += v.unsigned_abs();
        }
        if !old && odd & 1 == 0 {
            // (So that two transforms that are not quite the same do not drift apart.)
            block.all[63] ^= 1;
        }
        // (The first one is not part of either.)
        block.reach = reach as u8;
        block.size = match own {
            true => size,
            false => size.saturating_sub(u32::from(block.all[0].unsigned_abs())),
        };
    }
    *bits = all;
    Ok(())
}
/// What a number of the stream stands for.
#[inline(always)]
fn scaled(v: i32, own: bool, weight: u8, scale: u8, old: bool) -> i32 {
    let by = i32::from(weight) * i32::from(scale);
    let most = ((2 * v.abs() + i32::from(!own)) * by) >> 5;
    // (None of them is even with MPEG-1, which has that instead.)
    let most = if old && most > 0 {
        (most - 1) | 1
    } else {
        most
    };
    if v < 0 {
        -most.min(2048)
    } else {
        most.min(2047)
    }
}
/// The number of zeros and the coefficient after them, where there is no code for both.
#[inline(always)]
fn apart(bits: &mut Bits, old: bool) -> (u8, i32) {
    let zeros = bits.take(6) as u8;
    let v = if old {
        match bits.take(8) as i32 {
            0 => bits.take(8) as i32,
            128 => bits.take(8) as i32 - 256,
            v => i32::from(v as i8),
        }
    } else {
        (bits.take(12) as i32) << 20 >> 20
    };
    (zeros, v)
}
