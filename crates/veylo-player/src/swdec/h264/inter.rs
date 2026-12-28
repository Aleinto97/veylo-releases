//! Blocks taken from other pictures (8.4.2): between their samples, and two of them mixed.
//!
//! A block is worked out 8 or 16 samples wide, whichever holds it: with a width known beforehand the
//! processor takes a whole line in one or two steps. What lies beyond the block is nobody's.

use super::frame::Sample;
use super::slice::Reference;

/// A block of up to 16 x 16 samples.
pub(super) type Block<S> = [[S; 16]; 16];

/// Lines and columns more than the block that a filter of six samples needs, before it.
const BEFORE: usize = 2;
const MORE: usize = 5;
type Around<S> = [[S; 24]; 16 + MORE];

/// How sums of samples are kept: in 16 bits for those of up to 10 bits, moved up so that none is
/// below 0, and in 32 for deeper ones.
pub(super) trait Sum: Copy + Default {
    /// How far up, times 32: what the weights of six samples come to.
    const MOVED: i32;
    /// Six samples in a row, the two in the middle weighing the most.
    fn six<S: Sample>(v: [S; 6]) -> Self;
    /// A 32nd of it, as a sample.
    fn sample<S: Sample>(self, top: i32) -> S;
    fn wide(self) -> i32;
    /// Four samples, whose weights come to 64, as one.
    fn four<S: Sample>(v: [S; 4], weights: [i32; 4]) -> S;
}
impl Sum for u16 {
    const MOVED: i32 = 10_240 * 32;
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
    fn wide(self) -> i32 {
        i32::from(self)
    }
    #[inline(always)]
    fn four<S: Sample>(v: [S; 4], weights: [i32; 4]) -> S {
        let each = |i: usize| v[i].get() as Self * weights[i] as Self;
        S::of(i32::from((each(0) + each(1) + each(2) + each(3) + 32) >> 6))
    }
}
impl Sum for i32 {
    const MOVED: i32 = 0;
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
    fn wide(self) -> i32 {
        self
    }
    #[inline(always)]
    fn four<S: Sample>(v: [S; 4], weights: [i32; 4]) -> S {
        let each = |i: usize| v[i].get() * weights[i];
        S::of((each(0) + each(1) + each(2) + each(3) + 32) >> 6)
    }
}

/// Luma: `wide` x `high` samples at `at`, which is in quarters of a sample.
pub(super) fn luma<S: Sample>(
    from: &Reference<S>,
    at: (i32, i32),
    (wide, high): (usize, usize),
    top: i32,
    out: &mut Block<S>,
) {
    match (top < 1 << 10, wide > 8) {
        (true, true) => luma_of::<S, u16, 16>(from, at, high, top, out),
        (true, false) => luma_of::<S, u16, 8>(from, at, high, top, out),
        (false, true) => luma_of::<S, i32, 16>(from, at, high, top, out),
        (false, false) => luma_of::<S, i32, 8>(from, at, high, top, out),
    }
}
fn luma_of<S: Sample, T: Sum, const W: usize>(
    from: &Reference<S>,
    at: (i32, i32),
    high: usize,
    top: i32,
    out: &mut Block<S>,
) {
    let (x, y) = (at.0 >> 2, at.1 >> 2);
    let (dx, dy) = (at.0 & 3, at.1 & 3);
    if dx == 0 && dy == 0 {
        return from.frame.copy(from.part, 0, (x, y), &mut out[..high]);
    }
    let mut around: Around<S> = [[S::default(); 24]; 16 + MORE];
    let corner = (x - BEFORE as i32, y - BEFORE as i32);
    from.frame
        .copy(from.part, 0, corner, &mut around[..high + MORE]);
    // Between two samples side by side, of line `y`; and between two lines.
    let across = |y: usize, out: &mut Block<S>| {
        for (out, line) in out[..high].iter_mut().zip(&around[BEFORE + y..]) {
            for x in 0..W {
                out[x] = T::six(std::array::from_fn(|i| line[x + i])).sample(top);
            }
        }
    };
    let down = |x: usize, out: &mut Block<S>| {
        for (out, lines) in out[..high].iter_mut().zip(around.array_windows::<6>()) {
            for i in 0..W {
                out[i] = T::six(std::array::from_fn(|l| lines[l][BEFORE + x + i])).sample(top);
            }
        }
    };
    // Between four: first across, not yet rounded, then down.
    let middle = |out: &mut Block<S>| {
        let mut half = [[T::default(); W]; 16 + MORE];
        for (half, line) in half[..high + MORE].iter_mut().zip(&around) {
            for x in 0..W {
                half[x] = T::six(std::array::from_fn(|i| line[x + i]));
            }
        }
        for (out, lines) in out[..high].iter_mut().zip(half.array_windows::<6>()) {
            for x in 0..W {
                let [a, b, c, d, e, f]: [i32; 6] = std::array::from_fn(|l| lines[l][x].wide());
                let v = a + f + 20 * (c + d) - 5 * (b + e) - T::MOVED;
                out[x] = S::of(((v + 512) >> 10).clamp(0, top));
            }
        }
    };
    let whole = |x: usize, y: usize, out: &mut Block<S>| {
        for (out, line) in out[..high].iter_mut().zip(&around[BEFORE + y..]) {
            for i in 0..W {
                out[i] = line[BEFORE + x + i];
            }
        }
    };
    // A quarter is the mean of the two nearest ones of these.
    let mut other: Block<S> = [[S::default(); 16]; 16];
    let right = usize::from(dx == 3);
    let below = usize::from(dy == 3);
    match (dx, dy) {
        (2, 0) => return across(0, out),
        (0, 2) => return down(0, out),
        (2, 2) => return middle(out),
        (_, 0) => {
            across(0, out);
            whole(right, 0, &mut other);
        }
        (0, _) => {
            down(0, out);
            whole(0, below, &mut other);
        }
        (2, _) => {
            middle(out);
            across(below, &mut other);
        }
        (_, 2) => {
            middle(out);
            down(right, &mut other);
        }
        _ => {
            across(below, out);
            down(right, &mut other);
        }
    }
    means::<S, W>(out, &other, high);
}

/// Chroma: `wide` x `high` samples at `at`, which is in eighths of a sample.
pub(super) fn chroma<S: Sample>(
    from: &Reference<S>,
    c: usize,
    at: (i32, i32),
    high: usize,
    top: i32,
    out: &mut Block<S>,
) {
    if top < 1 << 10 {
        chroma_of::<S, u16>(from, c, at, high, out);
    } else {
        chroma_of::<S, i32>(from, c, at, high, out);
    }
}
fn chroma_of<S: Sample, T: Sum>(
    from: &Reference<S>,
    c: usize,
    at: (i32, i32),
    high: usize,
    out: &mut Block<S>,
) {
    let (x, y) = (at.0 >> 3, at.1 >> 3);
    let (dx, dy) = (at.0 & 7, at.1 & 7);
    if dx == 0 && dy == 0 {
        return from.frame.copy(from.part, c, (x, y), &mut out[..high]);
    }
    let mut around = [[S::default(); 16]; 9];
    from.frame
        .copy(from.part, c, (x, y), &mut around[..high + 1]);
    let weights = [(8 - dx) * (8 - dy), dx * (8 - dy), (8 - dx) * dy, dx * dy];
    for (out, [one, two]) in out[..high].iter_mut().zip(around.array_windows::<2>()) {
        for x in 0..8 {
            out[x] = T::four([one[x], one[x + 1], two[x], two[x + 1]], weights);
        }
    }
}

fn means<S: Sample, const W: usize>(out: &mut Block<S>, other: &Block<S>, high: usize) {
    for (out, other) in out[..high].iter_mut().zip(other) {
        for x in 0..W {
            out[x] = out[x].mean(other[x]);
        }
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

pub(super) fn weigh<S: Sample>(
    out: &mut Block<S>,
    high: usize,
    (by, offset, shift): (i32, i32, u32),
    top: i32,
) {
    let half = (1 << shift) >> 1;
    for line in &mut out[..high] {
        for v in line {
            *v = S::of((((v.get() * by + half) >> shift) + offset).clamp(0, top));
        }
    }
}

/// Two blocks become one, in `out`.
pub(super) fn mix<S: Sample>(
    out: &mut Block<S>,
    other: &Block<S>,
    high: usize,
    weight: Option<&Weight>,
    top: i32,
) {
    let Some(Weight { by, offset, shift }) = weight else {
        return means::<S, 16>(out, other, high);
    };
    let (half, offset) = (1 << shift, (offset[0] + offset[1] + 1) >> 1);
    for (out, other) in out[..high].iter_mut().zip(other) {
        for (v, w) in out.iter_mut().zip(other) {
            let sum = v.get() * by[0] + w.get() * by[1] + half;
            *v = S::of(((sum >> (shift + 1)) + offset).clamp(0, top));
        }
    }
}
