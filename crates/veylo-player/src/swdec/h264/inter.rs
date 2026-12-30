//! Blocks taken from other pictures (8.4.2): between their samples, and two of them mixed.
//!
//! A block is worked out 8 or 16 samples wide, whichever holds it: with a width known beforehand the
//! processor takes a whole line in one or two steps. What lies beyond the block is nobody's.

use super::super::bands::Sample;
use super::slice::Reference;

/// A block of up to 16 x 16 samples.
pub(super) type Block<S> = [[S; 16]; 16];

/// Lines and columns more than the block that a filter of six samples needs, before it and in all.
const BEFORE: usize = 2;
const MORE: usize = 5;
/// The most lines, and samples to each of them, that are read for a block.
const MOST: usize = 16 + MORE;

/// Room to work in, kept from one block to the next: what is in it is nobody's. (To clear it for each
/// takes longer than many a block.)
pub(super) struct Room<S> {
    /// What is taken from either list.
    pub made: [Block<S>; 2],
    pub work: Work<S>,
}
pub(super) struct Work<S> {
    other: Block<S>,
    own: [S; MOST * MOST],
    sums: Sums,
}
/// Lines of sums, of each kind there is.
#[derive(Clone, Copy)]
pub(super) struct Sums {
    short: [[i16; 16]; MOST],
    moved: [[u16; 16]; MOST],
    deep: [[i32; 16]; MOST],
}
impl<S: Sample> Room<S> {
    pub fn new() -> Self {
        Self {
            made: [[[S::default(); 16]; 16]; 2],
            work: Work {
                other: [[S::default(); 16]; 16],
                own: [S::default(); MOST * MOST],
                sums: Sums {
                    short: [[0; 16]; MOST],
                    moved: [[0; 16]; MOST],
                    deep: [[0; 16]; MOST],
                },
            },
        }
    }
}

/// How sums of samples are kept: in 16 bits for those of 8 bits and, moved up so that none is below
/// 0, of up to 10; and in 32 for deeper ones.
pub(super) trait Sum: Copy {
    fn room(sums: &mut Sums) -> &mut [[Self; 16]; MOST];
    /// Six samples in a row, the two in the middle weighing the most.
    fn six<S: Sample>(v: [S; 6]) -> Self;
    /// A 32nd of it, as a sample.
    fn sample<S: Sample>(self, top: i32) -> S;
    /// The same six again of six such sums, as a sample.
    fn again<S: Sample>(v: [Self; 6], top: i32) -> S;
}
impl Sum for i16 {
    fn room(sums: &mut Sums) -> &mut [[Self; 16]; MOST] {
        &mut sums.short
    }
    #[inline(always)]
    fn six<S: Sample>(v: [S; 6]) -> Self {
        let [a, b, c, d, e, f] = v.map(|v| v.get() as Self);
        a + f + 20 * (c + d) - 5 * (b + e)
    }
    #[inline(always)]
    fn sample<S: Sample>(self, top: i32) -> S {
        S::of(i32::from(((self + 16) >> 5).max(0).min(top as Self)))
    }
    #[inline(always)]
    fn again<S: Sample>(v: [Self; 6], top: i32) -> S {
        i32::again(v.map(i32::from), top)
    }
}
impl Sum for u16 {
    fn room(sums: &mut Sums) -> &mut [[Self; 16]; MOST] {
        &mut sums.moved
    }
    #[inline(always)]
    fn six<S: Sample>(v: [S; 6]) -> Self {
        let [a, b, c, d, e, f] = v.map(|v| v.get() as Self);
        a + f + 20 * (c + d) + 10_240 - 5 * (b + e)
    }
    #[inline(always)]
    fn sample<S: Sample>(self, top: i32) -> S {
        let v = ((self + 16) >> 5) as i16 - 320;
        S::of(i32::from(v.max(0).min(top as i16)))
    }
    #[inline(always)]
    fn again<S: Sample>(v: [Self; 6], top: i32) -> S {
        i32::again(v.map(|v| i32::from(v) - 10_240), top)
    }
}
impl Sum for i32 {
    fn room(sums: &mut Sums) -> &mut [[Self; 16]; MOST] {
        &mut sums.deep
    }
    #[inline(always)]
    fn six<S: Sample>(v: [S; 6]) -> Self {
        let [a, b, c, d, e, f] = v.map(Sample::get);
        a + f + 20 * (c + d) - 5 * (b + e)
    }
    #[inline(always)]
    fn sample<S: Sample>(self, top: i32) -> S {
        S::of(((self + 16) >> 5).clamp(0, top))
    }
    #[inline(always)]
    fn again<S: Sample>([a, b, c, d, e, f]: [Self; 6], top: i32) -> S {
        let sum = a + f + 20 * (c + d) - 5 * (b + e);
        S::of(((sum + 512) >> 10).clamp(0, top))
    }
}

/// For the first `W` places of each line of `out`, what `of` makes of the numbers that are there in
/// `N` blocks: each begins at a line and a column. (Never a part of what calls it, which knows that
/// the blocks lie in one another: with that the compiler no longer takes a line of each at once.)
#[inline(never)]
fn each<A: Copy, B, const N: usize, const W: usize, const LINE: usize, const OUT: usize>(
    from: [(&[&[A; LINE]], usize); N],
    out: &mut [[B; OUT]],
    of: impl Fn([A; N]) -> B,
) {
    let from = from.map(|(lines, x)| (&lines[..out.len()], x.min(LINE - W)));
    for (y, out) in out.iter_mut().enumerate() {
        let lines = from.map(|(lines, x)| &lines[y][x..x + W]);
        for x in 0..W {
            out[x] = of(lines.map(|line| line[x]));
        }
    }
}

/// Luma, or a plane of chroma that is made like it: `wide` x `high` samples at `at`, which is in quarters of
/// a sample.
pub(super) fn luma<S: Sample>(
    from: &Reference<S>,
    c: usize,
    at: (i32, i32),
    (wide, high): (usize, usize),
    top: i32,
    work: &mut Work<S>,
    out: &mut Block<S>,
) {
    let out = &mut out[..high];
    match (top, wide > 8) {
        (..=255, true) => luma_of::<S, i16, 16, 21>(from, c, at, top, work, out),
        (..=255, false) => luma_of::<S, i16, 8, 13>(from, c, at, top, work, out),
        (..=1023, true) => luma_of::<S, u16, 16, 21>(from, c, at, top, work, out),
        (..=1023, false) => luma_of::<S, u16, 8, 13>(from, c, at, top, work, out),
        (_, true) => luma_of::<S, i32, 16, 21>(from, c, at, top, work, out),
        (_, false) => luma_of::<S, i32, 8, 13>(from, c, at, top, work, out),
    }
}
/// `W` samples wide, for which `LINE` are read.
fn luma_of<S: Sample, T: Sum, const W: usize, const LINE: usize>(
    from: &Reference<S>,
    c: usize,
    at: (i32, i32),
    top: i32,
    work: &mut Work<S>,
    out: &mut [[S; 16]],
) {
    let (x, y) = (at.0 >> 2, at.1 >> 2);
    let (dx, dy) = (at.0 & 3, at.1 & 3);
    if dx == 0 && dy == 0 {
        return from.frame.copy(from.part, c, (x, y), out);
    }
    let high = out.len();
    let Work { other, own, sums } = work;
    let corner = (x - BEFORE as i32, y - BEFORE as i32);
    let around: [&[S; LINE]; MOST] = from.frame.lines(from.part, c, corner, high + MORE, own);
    // Between two samples side by side, of line `y`; and between two lines.
    let across = |y: usize, out: &mut [[S; 16]]| {
        let six = std::array::from_fn(|i| (&around[BEFORE + y..], i));
        each::<_, _, 6, W, LINE, 16>(six, out, |v| T::six(v).sample(top));
    };
    let down = |x: usize, out: &mut [[S; 16]]| {
        let six = std::array::from_fn(|i| (&around[i..], BEFORE + x));
        each::<_, _, 6, W, LINE, 16>(six, out, |v| T::six(v).sample(top));
    };
    // Between four: first across, not yet rounded, then down.
    let mut middle = |out: &mut [[S; 16]]| {
        let sums = T::room(sums);
        let six = std::array::from_fn(|i| (&around[..], i));
        each::<_, _, 6, W, LINE, 16>(six, &mut sums[..high + MORE], T::six);
        let sums: [&[T; 16]; MOST] = std::array::from_fn(|i| &sums[i]);
        let six = std::array::from_fn(|i| (&sums[i..], 0));
        each::<_, _, 6, W, 16, 16>(six, out, |v| T::again(v, top));
    };
    // A quarter is the mean of the two nearest ones of these.
    let (right, below) = (usize::from(dx == 3), usize::from(dy == 3));
    match (dx, dy) {
        (_, 0) => across(0, out),
        (0, _) => down(0, out),
        (2, _) | (_, 2) => middle(out),
        _ => across(below, out),
    }
    let whole = |x: usize, y: usize, out: &mut [[S; 16]]| {
        for (out, line) in out.iter_mut().zip(&around[BEFORE + y..]) {
            mean_line::<S, W>(out, &line[BEFORE + x..]);
        }
    };
    match (dx, dy) {
        (2, 0) | (0, 2) | (2, 2) => {}
        (_, 0) => whole(right, 0, out),
        (0, _) => whole(0, below, out),
        (2, _) => {
            across(below, &mut other[..high]);
            means::<S, W>(out, other);
        }
        _ => {
            down(right, &mut other[..high]);
            means::<S, W>(out, other);
        }
    }
}

/// Chroma: up to 8 x `high` samples at `at`, which is in eighths of a sample.
pub(super) fn chroma<S: Sample>(
    from: &Reference<S>,
    c: usize,
    at: (i32, i32),
    high: usize,
    top: i32,
    work: &mut Work<S>,
    out: &mut Block<S>,
) {
    match high {
        ..=8 => chroma_of::<S, 9>(from, c, at, high, top, work, out),
        _ => chroma_of::<S, 17>(from, c, at, high, top, work, out),
    }
}
/// `LINES`: one more than it has at most.
#[inline(always)]
fn chroma_of<S: Sample, const LINES: usize>(
    from: &Reference<S>,
    c: usize,
    at: (i32, i32),
    high: usize,
    top: i32,
    work: &mut Work<S>,
    out: &mut Block<S>,
) {
    let (x, y) = (at.0 >> 3, at.1 >> 3);
    let (dx, dy) = (at.0 & 7, at.1 & 7);
    let out = &mut out[..high];
    if dx == 0 && dy == 0 {
        return from.frame.copy(from.part, c, (x, y), out);
    }
    let around: [&[S; 9]; LINES] = from
        .frame
        .lines(from.part, c, (x, y), high + 1, &mut work.own);
    let weights = [(8 - dx) * (8 - dy), dx * (8 - dy), (8 - dx) * dy, dx * dy];
    let four = std::array::from_fn(|i| (&around[i / 2..], i % 2));
    if top <= 1023 {
        let weights = weights.map(|w| w as u16);
        each::<_, _, 4, 8, 9, 16>(four, out, |v| {
            let part = |i: usize| v[i].get() as u16 * weights[i];
            S::of(i32::from((part(0) + part(1) + part(2) + part(3) + 32) >> 6))
        });
    } else {
        each::<_, _, 4, 8, 9, 16>(four, out, |v| {
            let part = |i: usize| v[i].get() * weights[i];
            S::of((part(0) + part(1) + part(2) + part(3) + 32) >> 6)
        });
    }
}

#[inline(always)]
fn mean_line<S: Sample, const W: usize>(out: &mut [S; 16], other: &[S]) {
    let other = &other[..W];
    for x in 0..W {
        out[x] = out[x].mean(other[x]);
    }
}
fn means<S: Sample, const W: usize>(out: &mut [[S; 16]], other: &[[S; 16]]) {
    for (out, other) in out.iter_mut().zip(other) {
        mean_line::<S, W>(out, other);
    }
}

/// What a block, or two mixed, are multiplied with and moved by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Weight {
    pub by: [i32; 2],
    pub offset: [i32; 2],
    /// In parts of `2^shift`.
    pub shift: u32,
}
impl Weight {
    /// By how much both together are moved.
    fn offset(&self) -> i32 {
        (self.offset[0] + self.offset[1] + 1) >> 1
    }
}

/// Whether 16 bits hold whatever samples come to with these weights, before they are moved down by
/// `shift` and after `offset` is added: with 8 bits to a sample nearly any that a stream may have.
fn fits(by: [i32; 2], shift: u32, offset: i32, top: i32) -> bool {
    let most = by.map(|by| by.max(0) * top).iter().sum::<i32>() + ((1 << shift) >> 1);
    let least = by.map(|by| by.min(0) * top).iter().sum::<i32>();
    let all = [
        most,
        least,
        (most >> shift) + offset,
        (least >> shift) + offset,
    ];
    all.iter().all(|v| i16::try_from(*v).is_ok())
}
/// The two ways to weigh, in 16 and in 32 bits.
macro_rules! weights {
    ($weigh:ident, $mix:ident, $int:ty) => {
        fn $weigh<S: Sample>(out: &mut [[S; 16]], (by, offset, shift): (i32, i32, u32), top: i32) {
            let [offset, half, top] = [offset, (1 << shift) >> 1, top].map(|v| v as $int);
            for v in out.as_flattened_mut() {
                let v_by = <$int>::from(v.get() as i16).wrapping_mul(<$int>::from(by as i16));
                let moved = (v_by.wrapping_add(half) >> shift).wrapping_add(offset);
                *v = S::of(i32::from(moved.max(0).min(top)));
            }
        }
        fn $mix<S: Sample>(out: &mut [[S; 16]], other: &[[S; 16]], weight: &Weight, top: i32) {
            let Weight { by, shift, .. } = weight;
            let [offset, half, top] = [weight.offset(), 1 << shift, top].map(|v| v as $int);
            let by = by.map(|by| by as i16);
            for (v, w) in out.as_flattened_mut().iter_mut().zip(other.as_flattened()) {
                let each = |v: S, by: i16| <$int>::from(v.get() as i16).wrapping_mul(by.into());
                let sum = each(*v, by[0]).wrapping_add(each(*w, by[1]));
                let moved = (sum.wrapping_add(half) >> (shift + 1)).wrapping_add(offset);
                *v = S::of(i32::from(moved.max(0).min(top)));
            }
        }
    };
}
weights!(weigh_16, mix_16, i16);
weights!(weigh_32, mix_32, i32);

pub(super) fn weigh<S: Sample>(out: &mut Block<S>, high: usize, weight: (i32, i32, u32), top: i32) {
    let out = &mut out[..high];
    let (by, offset, shift) = weight;
    // (Most change nothing: only a few pictures of a list are fainter than others.)
    if by == 1 << shift && offset == 0 {
        return;
    }
    if fits([by, 0], shift, offset, top) {
        weigh_16(out, weight, top);
    } else {
        weigh_32(out, weight, top);
    }
}

/// Two blocks become one, in `out`.
pub(super) fn mix<S: Sample>(
    out: &mut Block<S>,
    other: &Block<S>,
    (wide, high): (usize, usize),
    weight: Option<&Weight>,
    top: i32,
) {
    let (out, other) = (&mut out[..high], &other[..high]);
    let even = |w: &Weight| w.by == [1 << w.shift; 2] && w.offset == [0; 2];
    match weight.filter(|w| !even(w)) {
        None if wide > 8 => means::<S, 16>(out, other),
        None => means::<S, 8>(out, other),
        Some(w) if fits(w.by, w.shift + 1, w.offset(), top) => mix_16(out, other, w, top),
        Some(w) => mix_32(out, other, w, top),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Blocks weigh what the standard says, whether 16 bits hold it or not.
    #[test]
    fn blocks_are_weighed_right() {
        fn some<S: Sample>(rng: &mut Rng, top: i32) -> Block<S> {
            // (Often as dark or as bright as can be, where sums are the largest.)
            let mut one = || match rng.below(4) {
                0 => 0,
                1 => top,
                _ => rng.below(top as usize + 1) as i32,
            };
            std::array::from_fn(|_| std::array::from_fn(|_| S::of(one())))
        }
        fn check<S: Sample + std::fmt::Debug>(rng: &mut Rng, top: i32) {
            let shift = rng.below(8) as u32;
            let mut by = || match rng.below(3) {
                0 => 1 << shift,
                _ => rng.below(256) as i32 - 128,
            };
            let by = [by(), by()];
            let offset = [0, 1].map(|_| rng.below(3) as i32 * (rng.below(256) as i32 - 128) / 2);
            let (one, two): (Block<S>, Block<S>) = (some(rng, top), some(rng, top));
            let half = (1 << shift) >> 1;
            let mut out = one;
            weigh(&mut out, 16, (by[0], offset[0], shift), top);
            for (out, v) in out.as_flattened().iter().zip(one.as_flattened()) {
                let right = ((v.get() * by[0] + half) >> shift) + offset[0];
                assert_eq!(out.get(), right.clamp(0, top), "{v:?} {by:?} {shift}");
            }
            let mut out = one;
            mix(
                &mut out,
                &two,
                (16, 16),
                Some(&Weight { by, offset, shift }),
                top,
            );
            let both = one.as_flattened().iter().zip(two.as_flattened());
            for (out, (v, w)) in out.as_flattened().iter().zip(both) {
                let sum = v.get() * by[0] + w.get() * by[1] + (1 << shift);
                let right = (sum >> (shift + 1)) + ((offset[0] + offset[1] + 1) >> 1);
                assert_eq!(out.get(), right.clamp(0, top), "{v:?} {w:?} {by:?} {shift}");
            }
        }
        let mut rng = Rng(7);
        for _ in 0..3000 {
            check::<u8>(&mut rng, 255);
            check::<u16>(&mut rng, 1023);
            check::<u16>(&mut rng, 16_383);
        }
    }
}
