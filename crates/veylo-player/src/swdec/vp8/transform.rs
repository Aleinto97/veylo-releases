//! What coefficients add to a square (section 14).

use super::super::lanes::{I16x8, U8x16};
use super::super::rows::RowsMut;

/// One step of the transform, of four numbers (four times beside each other): those with even places and
/// the two others are turned, and their sums and differences make four. (Everything on the way is kept in
/// 16 bits.)
#[inline(always)]
fn four([a, b, c, d]: [I16x8; 4]) -> [I16x8; 4] {
    /// The square root of two times the cosine and the sine of an eighth of a half turn, in parts of
    /// `2^16`; of the first one less.
    const COS_LESS_ONE: i32 = 20_091;
    const SIN: i32 = 35_468;
    let (sum, less) = (a.add(c), a.sub(c));
    let one = b.upper::<SIN>().sub(d.add(d.upper::<COS_LESS_ONE>()));
    let other = b.add(b.upper::<COS_LESS_ONE>()).add(d.upper::<SIN>());
    [sum.add(other), less.add(one), less.sub(one), sum.sub(other)]
}
/// Four rows of four for four columns: each two of them after the other.
#[inline(always)]
fn turned([a, b, c, d]: [I16x8; 4]) -> [I16x8; 2] {
    let (even, odd) = (a.mix_low(c), b.mix_low(d));
    [even.mix_low(odd), even.mix_high(odd)]
}
/// The upper half of eight, in the lower one.
#[inline(always)]
fn upper(v: I16x8) -> I16x8 {
    v.slide::<4>(v)
}
/// Adds a block to the picture, from the first sample of `out` on. `many`: how many coefficients may be
/// something.
#[inline(always)]
pub(super) fn add(c: &[i16; 16], many: u8, out: &mut [u8], stride: usize) {
    let lines = { RowsMut::<u8, 4>::new(out, stride, 4) }.some::<4>();
    let [a, b, c_, d] = lines.expect("four");
    let two = |a: &[u8; 4], b: &[u8; 4]| -> [u8; 8] {
        (u64::from(u32::from_le_bytes(*a)) | u64::from(u32::from_le_bytes(*b)) << 32).to_le_bytes()
    };
    let (first, second) = (two(a, b), two(c_, d));
    let made: [u8; 16];
    if many < 2 {
        // (Up and down, one of which is nothing.)
        let more = (i32::from(c[0]) + 4) >> 3;
        let up = U8x16::all(more.clamp(0, 255) as u8);
        let down = U8x16::all((-more).clamp(0, 255) as u8);
        let was = U8x16::halves([&first, &second]);
        made = was.add_most_8(up).above_8(down).get();
    } else {
        let row = |i: usize| I16x8::of(*c[i * 4..][..8].first_chunk().expect("eight"));
        let last = I16x8::of([c[12], c[13], c[14], c[15], 0, 0, 0, 0]);
        let [low, high] = turned(four([row(0), row(1), row(2), last]));
        let [a, b, c, d] = four([low, upper(low), high, upper(high)]);
        let [low, high] = turned([a, b, c, d]).map(|v| v.add(I16x8::all(4)).down::<3>());
        let more = |was: &[u8; 8], more: I16x8| I16x8::of_bytes(*was).add_most(more).bytes();
        let (low, high) = (more(&first, low), more(&second, high));
        made = U8x16::halves([&low, &high]).get();
    }
    let made = made.as_chunks::<4>().0;
    (*a, *b, *c_, *d) = (made[0], made[1], made[2], made[3]);
}
/// The first coefficients of the sixteen blocks of luma, out of those of their own block.
pub(super) fn first_ones(c: &[i16; 16]) -> [i16; 16] {
    let step = |[a, b, c, d]: [i32; 4]| {
        let ([e, h], [f, g]) = ([a + d, a - d], [b + c, b - c]);
        [e + f, g + h, e - f, h - g]
    };
    let mut half = [0i16; 16];
    for x in 0..4 {
        let made = step([c[x], c[x + 4], c[x + 8], c[x + 12]].map(i32::from));
        for (y, v) in made.into_iter().enumerate() {
            half[y * 4 + x] = v as i16;
        }
    }
    let mut out = [0; 16];
    for (out, half) in (out.as_chunks_mut::<4>().0.iter_mut()).zip(half.as_chunks::<4>().0) {
        *out = step(half.map(i32::from)).map(|v| ((v + 3) >> 3) as i16);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The transform as the standard has it, number by number.
    fn book(c: &[i16; 16]) -> [i32; 16] {
        let part = |v: i32, by: i32| (v * by) >> 16;
        let step = |[a, b, c, d]: [i32; 4]| {
            let one = part(b, 35468) - (d + part(d, 20091));
            let other = b + part(b, 20091) + part(d, 35468);
            [a + c + other, a - c + one, a - c - one, a + c - other]
        };
        let mut half = [0; 16];
        for x in 0..4 {
            let made = step([c[x], c[x + 4], c[x + 8], c[x + 12]].map(i32::from));
            for (y, v) in made.into_iter().enumerate() {
                half[y * 4 + x] = i32::from(v as i16);
            }
        }
        let mut out = [0; 16];
        for y in 0..4 {
            let made = step([
                half[y * 4],
                half[y * 4 + 1],
                half[y * 4 + 2],
                half[y * 4 + 3],
            ]);
            for (x, v) in made.into_iter().enumerate() {
                out[y * 4 + x] = (v + 4) >> 3;
            }
        }
        out
    }
    #[test]
    fn blocks_are_those_of_the_book() {
        let mut rng = Rng(9);
        for round in 0..3000 {
            // (Up to where 16 bits hold every sum: samples with a sign, times eight, are far below.)
            let most = [30, 400, 2000][round % 3];
            let many = 1 + rng.below(16);
            let mut c = [0i16; 16];
            for v in &mut c[..many] {
                *v = rng.below(2 * most) as i16 - most as i16;
            }
            let before: Vec<u8> = (0..4 * 9).map(|_| rng.below(256) as u8).collect();
            let mut out = before.clone();
            add(&c, if many == 1 { 1 } else { 16 }, &mut out, 9);
            let more = book(&c);
            for (i, v) in out.iter().enumerate() {
                let (x, y, was) = (i % 9, i / 9, i32::from(before[i]));
                let right = if x < 4 {
                    (was + more[y * 4 + x]).clamp(0, 255)
                } else {
                    was
                };
                assert_eq!(i32::from(*v), right, "{x} {y} of {c:?}");
            }
        }
    }
}
