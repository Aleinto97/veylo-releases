//! Blocks taken from other pictures (8.5.3.3): between their samples, and two of them mixed.
//!
//! A block is worked out in strips of 8 or 16 samples, whichever hold it: with a width known
//! beforehand the processor takes a whole line in one or two steps. What lies to the right of a block
//! may be written to, for nothing is there yet.

use super::super::bands::{Frame, Sample};
use super::tables::{CHROMA, LUMA};
use super::transform::Wide;

/// A block of up to 64 x 64 samples on its way: with 14 bits, whatever the picture has.
pub(super) type Made<T> = [[T; 64]; 64];

/// The most lines, and samples to each line of a strip, that are read for a block.
const MOST: usize = 64 + 7;
const LINE: usize = 16 + 7;

/// Room to work in, kept from one block to the next: what is in it is nobody's.
pub(super) struct Work<S, T> {
    own: [S; MOST * LINE],
    /// Lines already worked out across, of a block that needs both ways.
    half: [[T; 16]; MOST],
}
impl<S: Sample, T: Wide> Default for Work<S, T> {
    fn default() -> Self {
        Self {
            own: [S::default(); MOST * LINE],
            half: [[T::default(); 16]; MOST],
        }
    }
}

/// For the first `W` places of each line of `out` from `x` on, what `of` makes of the numbers that
/// are there in `N` blocks: each begins at a line and a column. (Never a part of what calls it, which
/// knows that the blocks lie in one another: with that the compiler no longer takes a line of each at
/// once.)
#[inline(never)]
fn each<A: Copy, B, const N: usize, const W: usize, const L: usize, const O: usize>(
    from: [(&[&[A; L]], usize); N],
    out: &mut [[B; O]],
    x: usize,
    of: impl Fn([A; N]) -> B,
) {
    let from = from.map(|(lines, x)| (&lines[..out.len()], x.min(L - W)));
    for (y, out) in out.iter_mut().enumerate() {
        let lines = from.map(|(lines, x)| &lines[y][x..x + W]);
        let out = &mut out[x..x + W];
        for x in 0..W {
            out[x] = of(lines.map(|line| line[x]));
        }
    }
}

/// `N` samples weighed, the sum divided by `2^down`.
#[inline(always)]
fn weigh<S: Sample, T: Wide, const N: usize>(v: [S; N], by: [i16; N], down: u32) -> T {
    if S::SMALL {
        // 16 bits hold any sum of samples of 8 bits.
        let mut sum = 0i16;
        for i in 0..N {
            sum = sum.wrapping_add((v[i].get() as i16).wrapping_mul(by[i]));
        }
        T::of(i32::from(sum))
    } else {
        let mut sum = 0;
        for i in 0..N {
            sum += v[i].get() * i32::from(by[i]);
        }
        T::of(sum >> down)
    }
}
/// The same for lines worked out across already.
#[inline(always)]
fn weigh_again<T: Wide, const N: usize>(v: [T; N], by: [i16; N]) -> T {
    let mut sum = 0i32;
    for i in 0..N {
        sum = sum.wrapping_add(v[i].get().wrapping_mul(i32::from(by[i])));
    }
    T::of(sum >> 6)
}

/// Where a block is taken from.
pub(super) struct From<'a, S: Sample, N> {
    pub frame: &'a Frame<S, N>,
    /// The plane, and the bits of its samples.
    pub c: usize,
    pub depth: u32,
    /// The first sample, and which part of one it lies beyond it.
    pub at: (i32, i32),
    pub part: (usize, usize),
    pub wide: usize,
    pub high: usize,
}
impl<S: Sample, N> From<'_, S, N> {
    /// Works a block out as [`Made`].
    pub fn make<T: Wide>(&self, work: &mut Work<S, T>, out: &mut Made<T>) {
        let luma = self.c == 0;
        for x in (0..self.wide).step_by(16) {
            match (self.wide - x > 8, luma) {
                (true, true) => self.strip::<T, 8, 16, 23>(x, &LUMA, work, out),
                (false, true) => self.strip::<T, 8, 8, 15>(x, &LUMA, work, out),
                (true, false) => self.strip::<T, 4, 16, 19>(x, &CHROMA, work, out),
                (false, false) => self.strip::<T, 4, 8, 11>(x, &CHROMA, work, out),
            }
        }
    }
    fn strip<T: Wide, const TAPS: usize, const W: usize, const L: usize>(
        &self,
        x: usize,
        weights: &[[i16; TAPS]],
        work: &mut Work<S, T>,
        out: &mut Made<T>,
    ) {
        if self.high > 16 {
            self.strip_of::<T, TAPS, W, L, { 64 + 7 }>(x, weights, work, out);
        } else {
            self.strip_of::<T, TAPS, W, L, { 16 + 7 }>(x, weights, work, out);
        }
    }
    /// `W` samples wide, for which `L` are read, of up to `H` lines.
    fn strip_of<T: Wide, const TAPS: usize, const W: usize, const L: usize, const H: usize>(
        &self,
        x: usize,
        weights: &[[i16; TAPS]],
        work: &mut Work<S, T>,
        out: &mut Made<T>,
    ) {
        let (dx, dy) = self.part;
        let high = self.high;
        let out = &mut out[..high];
        let before = TAPS / 2 - 1;
        let more = TAPS - 1;
        // (How many lines above the block and below it are needed, and samples beside it.)
        let (up, lines) = if dy == 0 { (0, high) } else { (before, high + more) };
        let corner = (
            self.at.0 + (x as i32 - before as i32),
            self.at.1 - up as i32,
        );
        let Work { own, half } = work;
        let around: [&[S; L]; H] = self.frame.lines(self.c, corner, lines, own);
        let down = self.depth.min(12) - 8;
        let column = |by: usize| -> [(&[&[S; L]], usize); TAPS] {
            std::array::from_fn(|i| (&around[..], by + i))
        };
        match (dx, dy) {
            (0, 0) => {
                let up = 14u32.saturating_sub(self.depth).max(2);
                each::<_, _, 1, W, L, 64>([(&around, before)], out, x, |[v]| T::of(v.get() << up));
            }
            (_, 0) => {
                let by = weights[dx];
                each::<_, _, TAPS, W, L, 64>(column(0), out, x, |v| weigh(v, by, down));
            }
            (0, _) => {
                let by = weights[dy];
                let from = std::array::from_fn(|i| (&around[i..], before));
                each::<_, _, TAPS, W, L, 64>(from, out, x, |v| weigh(v, by, down));
            }
            _ => {
                let by = weights[dx];
                let half = &mut half[..lines];
                each::<_, _, TAPS, W, L, 16>(column(0), half, 0, |v| weigh(v, by, down));
                let by = weights[dy];
                let half: [&[T; 16]; H] = std::array::from_fn(|i| &half[i.min(lines - 1)]);
                let from = std::array::from_fn(|i| (&half[i..], 0));
                each::<_, _, TAPS, W, 16, 64>(from, out, x, |v| weigh_again(v, by));
            }
        }
    }
    /// Writes a block that lies on whole samples to where it belongs, as it is.
    pub fn copy(&self, out: &mut [S], stride: usize) {
        let (frame, c, at, high) = (self.frame, self.c, self.at, self.high);
        match self.wide {
            ..=8 => frame.copy_to::<8>(c, at, high, out, stride),
            ..=16 => frame.copy_to::<16>(c, at, high, out, stride),
            ..=32 => frame.copy_to::<32>(c, at, high, out, stride),
            _ => frame.copy_to::<64>(c, at, high, out, stride),
        }
    }
}

/// What a block from another picture is multiplied with (in parts of `2^shift`) and moved by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Weight {
    pub by: i32,
    pub offset: i32,
}

/// Where a block goes: from the first sample of `out` on, whose lines lie `stride` apart.
pub(super) struct To<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    pub wide: usize,
    pub high: usize,
    pub depth: u32,
}
impl<S: Sample> To<'_, S> {
    /// Eight samples of a line at a time.
    #[inline(always)]
    fn each(&mut self, mut of: impl FnMut(usize, usize) -> [S; 8]) {
        let wide = self.wide.div_ceil(8);
        for (y, line) in self.out.chunks_mut(self.stride).take(self.high).enumerate() {
            for (x, out) in line.as_chunks_mut::<8>().0[..wide].iter_mut().enumerate() {
                *out = of(y, x);
            }
        }
    }
    /// A block alone.
    pub fn put<T: Wide>(&mut self, made: &Made<T>) {
        let down = 14u32.saturating_sub(self.depth).max(2);
        let top = (1 << self.depth) - 1;
        self.each(|y, x| {
            let made = &made[y].as_chunks::<8>().0[x];
            let mut out = [S::default(); 8];
            for i in 0..8 {
                out[i] = made[i].settle(T::default(), down, top);
            }
            out
        });
    }
    /// The mean of two.
    pub fn mix<T: Wide>(&mut self, made: &[Made<T>; 2]) {
        let down = 15u32.saturating_sub(self.depth).max(3);
        let top = (1 << self.depth) - 1;
        self.each(|y, x| {
            let [one, two] = [0, 1].map(|i| &made[i][y].as_chunks::<8>().0[x]);
            let mut out = [S::default(); 8];
            for i in 0..8 {
                out[i] = one[i].settle(two[i], down, top);
            }
            out
        });
    }
    /// One that weighs otherwise, in parts of `2^shift`.
    pub fn put_weighed<T: Wide>(&mut self, made: &Made<T>, weight: Weight, shift: u32) {
        let down = shift + 14u32.saturating_sub(self.depth).max(2);
        let top = (1 << self.depth) - 1;
        self.each(|y, x| {
            let made = &made[y].as_chunks::<8>().0[x];
            let mut out = [S::default(); 8];
            for i in 0..8 {
                let v = made[i].weighed(weight.by, T::default(), 0, 1 << (down - 1), down);
                out[i] = S::of((v + weight.offset).clamp(0, top));
            }
            out
        });
    }
    pub fn mix_weighed<T: Wide>(&mut self, made: &[Made<T>; 2], weights: [Weight; 2], shift: u32) {
        let down = shift + 14u32.saturating_sub(self.depth).max(2);
        let top = (1 << self.depth) - 1;
        let more = (weights[0].offset + weights[1].offset + 1) << down;
        let [by_one, by_two] = weights.map(|weight| weight.by);
        self.each(|y, x| {
            let [one, two] = [0, 1].map(|i| &made[i][y].as_chunks::<8>().0[x]);
            let mut out = [S::default(); 8];
            for i in 0..8 {
                let v = one[i].weighed(by_one, two[i], by_two, more, down + 1);
                out[i] = S::of(v.clamp(0, top));
            }
            out
        });
    }
}
