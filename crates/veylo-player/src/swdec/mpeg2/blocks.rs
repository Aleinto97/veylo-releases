//! The coefficients of a macroblock (7.2 to 7.4 of H.262).

use super::super::codes::{Bits, Damaged, Done};
use super::super::cosine::Block;
use super::header::{Kind, Picture, Weights};
use super::tables::*;

/// Reads the blocks of a macroblock, a bit in `these` for each that there is, and multiplies their
/// coefficients with their weights and with `scale`. `old`: it is MPEG-1; `own`: it needs no other
/// picture; `before`: the first coefficients of the last blocks that did not either, of luma and of both
/// kinds of chroma.
#[inline(always)]
pub(super) fn blocks(
    bits: &mut Bits,
    (picture, weights, old): (&Picture, &[Weights; 4], bool),
    these: u32,
    own: bool,
    scale: u8,
    before: &mut [i32; 3],
    out: &mut [Block; 12],
) -> Done {
    // (Each kind has a loop of its own.)
    let read = match (own, old) {
        (false, false) => some::<false, false>,
        (true, false) => some::<true, false>,
        (false, true) => some::<false, true>,
        (true, true) => some::<true, true>,
    };
    // (Lent as a copy: so what is there of the bits need not lie in memory for all the rest.)
    let mut lent = *bits;
    let done = read(&mut lent, picture, weights, these, scale, before, out);
    *bits = lent;
    done
}
#[inline(never)]
fn some<const OWN: bool, const OLD: bool>(
    bits: &mut Bits,
    picture: &Picture,
    weights: &[Weights; 4],
    mut these: u32,
    scale: u8,
    before: &mut [i32; 3],
    out: &mut [Block; 12],
) -> Done {
    // (A copy that stays in registers.)
    let mut all = *bits;
    let places = &PLACES[picture.order & 1];
    let runs = &RUNS[if OWN { picture.codes & 1 } else { 0 }];
    let [of_luma, of_luma_others, of_chroma, of_chroma_others] = weights;
    let (luma, chroma) = match OWN {
        true => (of_luma, of_chroma),
        false => (of_luma_others, of_chroma_others),
    };
    let scale = i32::from(scale);
    while these > 0 {
        let i = these.trailing_zeros() as usize;
        these &= these - 1;
        let Some(block) = out.get_mut(i) else {
            break;
        };
        // Of luma, or of one of the two of chroma.
        let (c, weights) = if i < 4 {
            (0, luma)
        } else {
            (1 + i % 2, chroma)
        };
        let mut at = 0;
        let mut odd = 0;
        all.fill();
        if OWN {
            let bits = u32::from(SIZE[usize::from(c > 0)].read(&mut all)?);
            let more = all.take(bits) as i32;
            // (Those below the middle are below zero.)
            let more = if bits > 0 && more >> (bits - 1) == 0 {
                more + 1 - (1 << bits)
            } else {
                more
            };
            before[c] = before[c].wrapping_add(more);
            let first = (before[c] << (3 - picture.finer)).clamp(-2048, 2047);
            block.all[0] = first as i16;
            odd = first;
            at = 1;
            if OLD && picture.kind == Kind::Rough {
                continue;
            }
        } else if all.peek(1) > 0 {
            // (No block begins with its end: so the shortest code is another one here.)
            let sign = -((all.peek(2) & 1) as i32);
            let v = scaled::<false, OLD>(1, sign, i32::from(weights[0]) * scale);
            all.skip(2);
            block.all[0] = v as i16;
            odd = v;
            at = 1;
        }
        let (mut reach, mut size) = (0, 0u32);
        loop {
            all.fill_to(17);
            let run = runs.of(all.peek(17));
            all.skip(u32::from(run.bits));
            let (mut zeros, mut v, mut sign) = (run.zeros, u16::from(run.v), run.sign);
            if zeros >= OVER {
                if zeros == OVER {
                    if run.bits > 0 {
                        break;
                    }
                    return Err(Damaged);
                }
                (all, zeros, v, sign) = apart::<OLD>(all);
            }
            at += usize::from(zeros);
            if at > 63 {
                return Err(Damaged);
            }
            let place = usize::from(places[at] & 63);
            at += 1;
            let sign = i32::from(sign);
            let v = scaled::<OWN, OLD>(i32::from(v), sign, i32::from(weights[place]) * scale);
            block.all[place] = v as i16;
            odd ^= v;
            reach |= place;
            // (Less one where it is said to be below zero.)
            size = size.wrapping_add((v ^ sign) as u32);
        }
        if !OLD && odd & 1 == 0 {
            // (So that two transforms that are not quite the same do not drift apart.)
            block.all[63] ^= 1;
        }
        // (The first one is not part of either; and what lacks above is not more than their number.)
        block.reach = reach as u8;
        let first = if OWN {
            0
        } else {
            u32::from(block.all[0].unsigned_abs())
        };
        block.size = size.wrapping_add(at as u32).saturating_sub(first);
    }
    *bits = all;
    Ok(())
}
/// What a number of the stream stands for. `sign`: all ones where it is below zero.
#[inline(always)]
fn scaled<const OWN: bool, const OLD: bool>(v: i32, sign: i32, by: i32) -> i32 {
    let v = ((2 * v + i32::from(!OWN)) * by) >> 5;
    // (None of them is even with MPEG-1, which has that instead.)
    let v = if OLD && v > 0 { (v - 1) | 1 } else { v };
    (v.min(2047 - sign) ^ sign) - sign
}
/// The number of zeros and the coefficient after them, and its sign, where there is no code for both.
/// (What is left of the bits comes back, so that they need not lie in memory.)
#[inline(never)]
fn apart<const OLD: bool>(mut bits: Bits) -> (Bits, u8, u16, i8) {
    bits.fill();
    let zeros = bits.take(6) as u8;
    let v = if OLD {
        match bits.take(8) as i32 {
            0 => bits.take(8) as i32,
            128 => bits.take(8) as i32 - 256,
            v => i32::from(v as i8),
        }
    } else {
        (bits.take(12) as i32) << 20 >> 20
    };
    let sign = if v < 0 { -1 } else { 0 };
    (bits, zeros, v.unsigned_abs() as u16, sign)
}
