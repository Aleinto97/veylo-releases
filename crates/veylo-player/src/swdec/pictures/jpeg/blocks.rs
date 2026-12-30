//! The coefficients of a block, as they come: all at once, or in passes.

use super::bits::{Bits, Codes, FAST};
use super::{Pass, PLACES};
use crate::swdec::cosine::Block;

/// A coefficient in its place. (No honest one is as large as this.)
#[inline(always)]
pub(super) fn put(block: &mut Block, place: usize, value: i32) {
    let value = value.clamp(-2047, 2047);
    block.all[place] = value as i16;
    if place > 0 {
        block.reach |= place as u8;
        block.size += value.unsigned_abs();
    }
}
/// All of a block, multiplied by its steps, on top of what is there of its first.
#[inline(always)]
pub(super) fn read_block(
    bits: &mut Bits,
    [first, others]: [&Codes; 2],
    steps: &[u16; 64],
    before: &mut i32,
    block: &mut Block,
) {
    bits.fill();
    let size = u32::from(bits.code(first)).min(15);
    *before = before.wrapping_add(bits.number(size));
    let level = before.wrapping_mul(i32::from(steps[0]));
    block.all[0] = (i32::from(block.all[0]) + level.clamp(-3000, 3000)) as i16;
    let (mut reach, mut sum) = (0, 0_u32);
    coefficients(bits, others, |place, value| {
        // (What no honest block has does not fit, and comes to something else: never to an error.)
        let value = value * i32::from(steps[place]);
        block.all[place] = value as i16;
        reach |= place;
        sum = value.unsigned_abs().saturating_add(sum);
    });
    (block.reach, block.size) = (reach as u8, sum);
}
/// The same without the steps, where a part comes in a pass of its own.
pub(super) fn read_whole(
    bits: &mut Bits,
    [first, others]: [&Codes; 2],
    before: &mut i32,
    block: &mut [i16; 64],
) {
    bits.fill();
    let size = u32::from(bits.code(first)).min(15);
    *before = before.wrapping_add(bits.number(size));
    block[0] = *before as i16;
    coefficients(bits, others, |place, value| block[place] = value as i16);
}
#[inline(always)]
fn coefficients(all: &mut Bits, codes: &Codes, mut put: impl FnMut(usize, i32)) {
    let (mut bits, mut at) = (*all, 1);
    loop {
        bits.fill();
        // (Two at a time: those that are looked up at once take ten bits each, and the others ask for more.)
        for _ in 0..2 {
            let ready = codes.ready[(bits.held >> (64 - FAST)) as usize];
            let value = if ready != 0 {
                bits.skip(ready >> 8 & 15);
                at += (ready & 127) as usize;
                ready as i32 >> 16
            } else {
                let said = bits.code(codes);
                let (run, size) = (usize::from(said >> 4), u32::from(said & 15));
                bits.fill();
                at += if said == 0 { 64 } else { run };
                if size == 0 && run == 15 {
                    // (Sixteen that are nothing.)
                    at += 1;
                    if at > 63 {
                        break;
                    }
                    continue;
                }
                bits.number(size)
            };
            if at > 63 {
                break;
            }
            put(usize::from(PLACES[at] & 63), value);
            at += 1;
            // (After the last place there is nobody to say that no more come.)
            let end = ready >> 12 & 15;
            if end > 0 && at < 64 {
                bits.skip(end);
                at = 64;
            }
            if at > 63 {
                break;
            }
        }
        if at > 63 {
            break;
        }
    }
    *all = bits;
}
/// The upper bits of some coefficients (G.1.2.2). `empty`: how many blocks from here on have none.
pub(super) fn read_first(
    bits: &mut Bits,
    codes: &Codes,
    pass: Pass,
    empty: &mut u32,
    block: &mut [i16; 64],
) {
    if *empty > 0 {
        *empty -= 1;
        return;
    }
    let mut at = pass.from;
    while at <= pass.to {
        bits.fill();
        let said = bits.code(codes);
        let (run, size) = (usize::from(said >> 4), u32::from(said & 15));
        if size == 0 {
            if run < 15 {
                *empty = (1 << run) - 1 + bits.take(run as u32);
                break;
            }
            at += 16;
            continue;
        }
        at += run;
        let value = bits.number(size) << pass.low;
        block[usize::from(PLACES[at])] = value as i16;
        at += 1;
    }
}
/// One more bit of each, and those that begin to be something with it (G.1.2.3).
pub(super) fn read_more(
    bits: &mut Bits,
    codes: &Codes,
    pass: Pass,
    empty: &mut u32,
    block: &mut [i16; 64],
) {
    let one = 1_i16 << pass.low;
    let more = |bits: &mut Bits, value: &mut i16| {
        bits.fill();
        if bits.take(1) == 1 && *value & one == 0 {
            *value = value.wrapping_add(if *value < 0 { -one } else { one });
        }
    };
    let mut at = pass.from;
    if *empty == 0 {
        while at <= pass.to {
            bits.fill();
            let said = bits.code(codes);
            let (mut run, size) = (usize::from(said >> 4), said & 15);
            let mut new = 0;
            if size != 0 {
                new = if bits.take(1) == 1 { one } else { -one };
            } else if run < 15 {
                *empty = (1 << run) + bits.take(run as u32);
                break;
            }
            // Past so many that are nothing yet.
            while at <= pass.to {
                let value = &mut block[usize::from(PLACES[at])];
                at += 1;
                if *value != 0 {
                    more(bits, value);
                } else if run == 0 {
                    *value = new;
                    break;
                } else {
                    run -= 1;
                }
            }
        }
    }
    if *empty > 0 {
        for at in at..=pass.to {
            let value = &mut block[usize::from(PLACES[at])];
            if *value != 0 {
                more(bits, value);
            }
        }
        *empty -= 1;
    }
}
