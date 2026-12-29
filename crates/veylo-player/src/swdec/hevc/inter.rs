//! Blocks taken from other pictures (8.5.3.3): between their samples, and two of them mixed.
//!
//! A block is worked out in strips of 8, 16, 32 or 64 samples, whichever hold it: with a width known
//! beforehand the processor takes many samples of a line at once. What lies to the right of a block
//! may be written to, for nothing is there yet.

use super::super::bands::{Frame, Sample};
#[cfg(target_arch = "x86_64")]
use super::super::kit::Avx2;
use super::super::kit::{Eights, Kit, Usual};
use super::tables::{CHROMA, LUMA};
use super::transform::Wide;

/// A block of up to 64 x 64 samples on its way: with 14 bits, whatever the picture has.
pub(super) type Made<T> = [[T; 64]; 64];

/// The most lines, and samples to each, that are read for a block.
const MOST: usize = 64 + 7;

/// Room to work in, kept from one block to the next: what is in it is nobody's.
pub(super) struct Work<S, T> {
    own: [S; MOST * MOST],
    /// Lines already worked out across, of a block that needs both ways.
    half: [T; MOST * 64],
}
impl<S: Sample, T: Wide> Default for Work<S, T> {
    fn default() -> Self {
        Self {
            own: [S::default(); MOST * MOST],
            half: [T::default(); MOST * 64],
        }
    }
}

/// Where the lines of a block go once they are worked out.
pub(super) trait End<T> {
    /// `W` places of line `y` from `x` on, `E` times eight at once: `of` works them out.
    fn line<K: Kit, const W: usize, const E: usize>(
        &mut self,
        kit: K,
        x: usize,
        y: usize,
        of: impl Fn(usize) -> Eights<T, E>,
    );
}
/// They are kept, for the block is mixed with another one, or weighed.
pub(super) struct Keep<'a, T>(pub &'a mut Made<T>);
impl<T: Wide> End<T> for Keep<'_, T> {
    #[inline(always)]
    fn line<K: Kit, const W: usize, const E: usize>(
        &mut self,
        _: K,
        x: usize,
        y: usize,
        of: impl Fn(usize) -> Eights<T, E>,
    ) {
        let line = self.0[y & 63].get_mut(x..);
        if let Some(line) = line.and_then(|line| line.first_chunk_mut::<W>()) {
            for (i, out) in tiles_mut::<T, W, E>(line).iter_mut().enumerate() {
                *out = of(i);
            }
        }
    }
}
/// Where a block goes: from the first sample of `out` on, whose lines lie `stride` apart.
pub(super) struct To<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    pub depth: u32,
}
impl<S: Sample> To<'_, S> {
    #[inline(always)]
    fn at<const W: usize>(&mut self, x: usize, y: usize) -> Option<&mut [S; W]> {
        self.out.get_mut(y * self.stride + x..)?.first_chunk_mut()
    }
    /// The largest sample.
    fn top(&self) -> i32 {
        (1 << self.depth) - 1
    }
    /// By how much a block on its way is divided (as a power of two).
    #[inline(always)]
    fn down(&self) -> u32 {
        match S::SMALL {
            true => 6,
            false => 14u32.saturating_sub(self.depth).max(2),
        }
    }
}
/// A block alone goes to the picture at once.
pub(super) struct Put<'a, S>(pub To<'a, S>);
impl<S: Sample, T: Wide> End<T> for Put<'_, S> {
    #[inline(always)]
    fn line<K: Kit, const W: usize, const E: usize>(
        &mut self,
        kit: K,
        x: usize,
        y: usize,
        of: impl Fn(usize) -> Eights<T, E>,
    ) {
        let (down, top) = (self.0.down(), self.0.top());
        if let Some(line) = self.0.at::<W>(x, y) {
            for (i, out) in tiles_mut::<S, W, E>(line).iter_mut().enumerate() {
                *out = T::settle(kit, of(i), [[T::default(); 8]; E], down, top);
            }
        }
    }
}
/// The second of two: their mean goes there.
pub(super) struct Mix<'a, S, T>(pub To<'a, S>, pub &'a Made<T>);
impl<S: Sample, T: Wide> End<T> for Mix<'_, S, T> {
    #[inline(always)]
    fn line<K: Kit, const W: usize, const E: usize>(
        &mut self,
        kit: K,
        x: usize,
        y: usize,
        of: impl Fn(usize) -> Eights<T, E>,
    ) {
        let (down, top) = (self.0.down() + 1, self.0.top());
        let other = self.1[y & 63]
            .get(x..)
            .and_then(|line| line.first_chunk::<W>());
        if let (Some(line), Some(other)) = (self.0.at::<W>(x, y), other) {
            let lines = tiles_mut::<S, W, E>(line).iter_mut();
            let others = other.as_chunks::<8>().0.as_chunks::<E>().0;
            for (i, (out, other)) in lines.zip(others).enumerate() {
                *out = T::settle(kit, of(i), *other, down, top);
            }
        }
    }
}

/// `E` times eight numbers of a line of them.
#[inline(always)]
fn tiles<S, const L: usize, const E: usize>(line: &[S; L], at: usize) -> &[[S; 8]; E] {
    let eights = line[at..at + 8 * E].as_chunks::<8>().0;
    eights.first_chunk().expect("as many")
}
/// All of a line, `E` times eight at a time.
#[inline(always)]
fn tiles_mut<S, const W: usize, const E: usize>(line: &mut [S; W]) -> &mut [[[S; 8]; E]] {
    line.as_chunks_mut::<8>().0.as_chunks_mut::<E>().0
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
    /// Works a block out.
    pub fn make<T: Wide>(&self, work: &mut Work<S, T>, mut end: impl End<T>) {
        let mut x = 0;
        while x < self.wide {
            let left = self.wide - x;
            macro_rules! strip {
                ($w:literal, $e:literal) => {{
                    if self.c == 0 {
                        self.strip::<T, 8, $w, { $w + 7 }, $e>(x, &LUMA, work, &mut end);
                    } else {
                        self.strip::<T, 4, $w, { $w + 3 }, $e>(x, &CHROMA, work, &mut end);
                    }
                    x += $w;
                }};
            }
            match left {
                64.. => strip!(64, 2),
                32.. => strip!(32, 2),
                9.. => strip!(16, 2),
                _ => strip!(8, 1),
            }
        }
    }
    /// `W` samples wide, for which `L` are read, and `E` times eight worked out at once, as this
    /// processor does it best.
    #[inline(always)]
    fn strip<T: Wide, const TAPS: usize, const W: usize, const L: usize, const E: usize>(
        &self,
        x: usize,
        weights: &[[i16; TAPS]],
        work: &mut Work<S, T>,
        end: &mut impl End<T>,
    ) {
        #[cfg(target_arch = "x86_64")]
        if let Some(kit) = Avx2::there() {
            // SAFETY: the processor has what the function is made for.
            return unsafe { self.strip_wide::<T, TAPS, W, L, E>(kit, x, weights, work, end) };
        }
        self.strip_usual::<T, TAPS, W, L, E>(x, weights, work, end);
    }
    #[inline(never)]
    fn strip_usual<T: Wide, const TAPS: usize, const W: usize, const L: usize, const E: usize>(
        &self,
        x: usize,
        weights: &[[i16; TAPS]],
        work: &mut Work<S, T>,
        end: &mut impl End<T>,
    ) {
        self.strip_with::<Usual, T, TAPS, W, L, E>(Usual, x, weights, work, end);
    }
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline(never)]
    fn strip_wide<T: Wide, const TAPS: usize, const W: usize, const L: usize, const E: usize>(
        &self,
        kit: Avx2,
        x: usize,
        weights: &[[i16; TAPS]],
        work: &mut Work<S, T>,
        end: &mut impl End<T>,
    ) {
        self.strip_with::<Avx2, T, TAPS, W, L, E>(kit, x, weights, work, end);
    }
    #[inline(always)]
    fn strip_with<
        K: Kit,
        T: Wide,
        const TAPS: usize,
        const W: usize,
        const L: usize,
        const E: usize,
    >(
        &self,
        kit: K,
        x: usize,
        weights: &[[i16; TAPS]],
        work: &mut Work<S, T>,
        end: &mut impl End<T>,
    ) {
        let (dx, dy) = self.part;
        let high = self.high;
        let Work { own, half } = work;
        let (before, more) = (TAPS / 2 - 1, TAPS - 1);
        let at = (self.at.0 + x as i32, self.at.1);
        let (frame, c) = (self.frame, self.c);
        let down = self.depth.min(12) - 8;
        // (How many lines above the block are needed, and samples before it.)
        let ahead = before as i32;
        match (dx, dy) {
            (0, 0) => {
                let up = 14u32.saturating_sub(self.depth).max(2);
                let mut y = 0;
                frame.lines::<W>(c, at, high, own).each::<W>(|line| {
                    end.line::<K, W, E>(kit, x, y, |i| {
                        let from: &Eights<S, E> = tiles(line, i * 8 * E);
                        from.map(|v| v.map(|v| T::of(v.get() << up)))
                    });
                    y += 1;
                });
            }
            (_, 0) => {
                let by = T::weights::<K, S, TAPS>(kit, &weights[dx]);
                let mut y = 0;
                let lines = frame.lines::<L>(c, (at.0 - ahead, at.1), high, own);
                lines.each::<L>(|line| {
                    end.line::<K, W, E>(kit, x, y, |i| {
                        let from = std::array::from_fn(|k| tiles(line, i * 8 * E + k));
                        T::weigh_samples::<K, S, TAPS, E>(kit, from, &by, down)
                    });
                    y += 1;
                });
            }
            (0, _) => {
                let by = T::weights::<K, S, TAPS>(kit, &weights[dy]);
                let lines = frame.lines::<W>(c, (at.0, at.1 - ahead), high + more, own);
                let none = [S::default(); W];
                let mut window = [&none; TAPS];
                let mut there = 0;
                lines.each::<W>(|line| {
                    window.rotate_left(1);
                    window[TAPS - 1] = line;
                    there += 1;
                    if there >= TAPS {
                        end.line::<K, W, E>(kit, x, there - TAPS, |i| {
                            let from = window.map(|line| tiles(line, i * 8 * E));
                            T::weigh_samples::<K, S, TAPS, E>(kit, from, &by, down)
                        });
                    }
                });
            }
            _ => {
                let by = T::weights::<K, S, TAPS>(kit, &weights[dx]);
                let (half, _) = half.as_chunks_mut::<W>();
                let half = &mut half[..high + more];
                let corner = (at.0 - ahead, at.1 - ahead);
                let lines = frame.lines::<L>(c, corner, high + more, own);
                let mut rows = half.iter_mut();
                lines.each::<L>(|line| {
                    let Some(half) = rows.next() else {
                        return;
                    };
                    for (i, out) in tiles_mut::<T, W, E>(half).iter_mut().enumerate() {
                        let from = std::array::from_fn(|k| tiles(line, i * 8 * E + k));
                        *out = T::weigh_samples::<K, S, TAPS, E>(kit, from, &by, down);
                    }
                });
                let by = T::again::<K, TAPS>(kit, &weights[dy]);
                for (y, lines) in half.array_windows::<TAPS>().enumerate() {
                    end.line::<K, W, E>(kit, x, y, |i| {
                        let from = std::array::from_fn(|k| tiles(&lines[k], i * 8 * E));
                        T::weigh_again::<K, TAPS, E>(kit, from, &by)
                    });
                }
            }
        }
    }
    /// Writes a block that lies on whole samples to where it belongs, as it is.
    pub fn copy(&self, to: To<S>) {
        let (frame, c, at, high) = (self.frame, self.c, self.at, self.high);
        match self.wide {
            0..=8 => frame.copy_to::<8>(c, at, high, to.out, to.stride),
            9..=16 => frame.copy_to::<16>(c, at, high, to.out, to.stride),
            17..=32 => frame.copy_to::<32>(c, at, high, to.out, to.stride),
            _ => frame.copy_to::<64>(c, at, high, to.out, to.stride),
        }
    }
}
/// What a block from another picture is multiplied with (in parts of `2^shift`) and moved by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Weight {
    pub by: i32,
    pub offset: i32,
}
impl<S: Sample> To<'_, S> {
    /// Eight samples of a line at a time.
    #[inline(always)]
    fn each(&mut self, (wide, high): (usize, usize), of: impl Fn(usize, usize) -> [S; 8]) {
        let wide = wide.div_ceil(8);
        for (y, line) in self.out.chunks_mut(self.stride).take(high).enumerate() {
            for (x, out) in line.as_chunks_mut::<8>().0[..wide].iter_mut().enumerate() {
                *out = of(y, x);
            }
        }
    }
    /// One that weighs otherwise, in parts of `2^shift`.
    pub fn put_weighed<T: Wide>(
        &mut self,
        made: &Made<T>,
        size: (usize, usize),
        weight: Weight,
        shift: u32,
    ) {
        let (down, top) = (shift + self.down(), self.top());
        self.each(size, |y, x| {
            let made = &made[y].as_chunks::<8>().0[x];
            let mut out = [S::default(); 8];
            for i in 0..8 {
                let v = made[i].weighed(weight.by, T::default(), 0, 1 << (down - 1), down);
                out[i] = S::of((v + weight.offset).clamp(0, top));
            }
            out
        });
    }
    /// Two of them.
    pub fn mix_weighed<T: Wide>(
        &mut self,
        made: &[Made<T>; 2],
        size: (usize, usize),
        weights: [Weight; 2],
        shift: u32,
    ) {
        let (down, top) = (shift + self.down(), self.top());
        let more = (weights[0].offset + weights[1].offset + 1) << down;
        let [by_one, by_two] = weights.map(|weight| weight.by);
        self.each(size, |y, x| {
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
