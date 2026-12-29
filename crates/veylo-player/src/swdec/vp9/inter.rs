//! Blocks taken from other pictures (8.5.2.3, 8.5.2.4): between their samples, and the mean of two.
//!
//! A block is worked out in strips of 8, 16, 32 or 64 samples, whichever hold it: with a width known
//! beforehand the processor takes many samples of a line at once. What lies to the right of a block
//! may be written to, for nothing is there yet.

use super::super::bands::{Frame, Sample};
#[cfg(target_arch = "x86_64")]
use super::super::kit::Avx2;
use super::super::kit::{Eights, Kit, Usual};
use super::tables::FILTERS;

/// The most lines, and samples to each, that are read for a block of 64 x 64.
const MOST: usize = 64 + 7;

/// Room to work in, kept from one block to the next: what is in it is nobody's.
pub(super) struct Work<S> {
    own: [S; MOST * MOST],
    /// Lines already worked out across, of a block that needs both ways.
    half: [S; MOST * 64],
}
impl<S: Sample> Default for Work<S> {
    fn default() -> Self {
        Self {
            own: [S::default(); MOST * MOST],
            half: [S::default(); MOST * 64],
        }
    }
}

/// Where a block goes: from the first sample of `out` on, whose lines lie `stride` apart.
pub(super) struct To<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    /// The largest sample.
    pub top: i32,
    /// There is one already: what is left is the mean of the two.
    pub second: bool,
}
impl<S: Sample> To<'_, S> {
    /// `W` samples of line `y` from `x` on, `E` times eight at once: `of` works them out.
    #[inline(always)]
    fn line<const W: usize, const E: usize>(
        &mut self,
        x: usize,
        y: usize,
        of: impl Fn(usize) -> Eights<S, E>,
    ) {
        let line = self.out.get_mut(y * self.stride + x..);
        let Some(line) = line.and_then(|line| line.first_chunk_mut::<W>()) else {
            return;
        };
        let lines = line.as_chunks_mut::<8>().0.as_chunks_mut::<E>().0;
        for (i, out) in lines.iter_mut().enumerate() {
            let made = of(i);
            if self.second {
                for (out, made) in out.as_flattened_mut().iter_mut().zip(made.as_flattened()) {
                    *out = out.mean(*made);
                }
            } else {
                *out = made;
            }
        }
    }
}

/// `E` times eight samples of a line.
#[inline(always)]
fn tiles<S, const L: usize, const E: usize>(line: &[S; L], at: usize) -> &[[S; 8]; E] {
    let eights = line[at..at + 8 * E].as_chunks::<8>().0;
    eights.first_chunk().expect("as many")
}

/// Where a block is taken from.
pub(super) struct From<'a, S: Sample> {
    pub frame: &'a Frame<S, ()>,
    pub c: usize,
    /// Its first sample, in sixteenths: across, and down.
    pub at: [i32; 2],
    /// How far it is from one to the next: 16, but for a picture of another size.
    pub step: [i32; 2],
    pub filter: u8,
    pub wide: usize,
    pub high: usize,
}
impl<S: Sample> From<'_, S> {
    /// Works a block out.
    pub fn make(&self, work: &mut Work<S>, to: &mut To<S>) {
        if self.step != [16; 2] {
            return self.scaled(work, to);
        }
        let mut x = 0;
        while x < self.wide {
            macro_rules! strip {
                ($w:literal, $e:literal) => {{
                    self.strip::<$w, { $w + 7 }, $e>(x, work, to);
                    x += $w;
                }};
            }
            match self.wide - x {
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
    fn strip<const W: usize, const L: usize, const E: usize>(
        &self,
        x: usize,
        work: &mut Work<S>,
        to: &mut To<S>,
    ) {
        #[cfg(target_arch = "x86_64")]
        if let Some(kit) = Avx2::there() {
            // SAFETY: the processor has what the function is made for.
            return unsafe { self.strip_wide::<W, L, E>(kit, x, work, to) };
        }
        self.strip_usual::<W, L, E>(x, work, to);
    }
    #[inline(never)]
    fn strip_usual<const W: usize, const L: usize, const E: usize>(
        &self,
        x: usize,
        work: &mut Work<S>,
        to: &mut To<S>,
    ) {
        self.strip_with::<Usual, W, L, E>(Usual, x, work, to);
    }
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline(never)]
    fn strip_wide<const W: usize, const L: usize, const E: usize>(
        &self,
        kit: Avx2,
        x: usize,
        work: &mut Work<S>,
        to: &mut To<S>,
    ) {
        self.strip_with::<Avx2, W, L, E>(kit, x, work, to);
    }
    #[inline(always)]
    fn strip_with<K: Kit, const W: usize, const L: usize, const E: usize>(
        &self,
        kit: K,
        x: usize,
        work: &mut Work<S>,
        to: &mut To<S>,
    ) {
        let filters = &FILTERS[usize::from(self.filter) & 3];
        let [dx, dy] = self.at.map(|at| (at & 15) as usize);
        let at = ((self.at[0] >> 4) + x as i32, self.at[1] >> 4);
        let (frame, c, high, top) = (self.frame, self.c, self.high, to.top);
        let Work { own, half } = work;
        match (dx, dy) {
            (0, 0) => {
                let mut y = 0;
                frame.lines::<W>(c, at, high, own).each::<W>(|line| {
                    to.line::<W, E>(x, y, |i| *tiles(line, i * 8 * E));
                    y += 1;
                });
            }
            (_, 0) => {
                let by = S::taps(kit, &filters[dx]);
                let mut y = 0;
                let lines = frame.lines::<L>(c, (at.0 - 3, at.1), high, own);
                lines.each::<L>(|line| {
                    to.line::<W, E>(x, y, |i| {
                        let from = std::array::from_fn(|k| tiles(line, i * 8 * E + k));
                        S::blend::<K, E>(kit, from, &by, top)
                    });
                    y += 1;
                });
            }
            (0, _) => {
                let by = S::taps(kit, &filters[dy]);
                let lines = frame.lines::<W>(c, (at.0, at.1 - 3), high + 7, own);
                let none = [S::default(); W];
                let mut window = [&none; 8];
                let mut there = 0;
                lines.each::<W>(|line| {
                    window.rotate_left(1);
                    window[7] = line;
                    there += 1;
                    if there >= 8 {
                        to.line::<W, E>(x, there - 8, |i| {
                            let from = window.map(|line| tiles(line, i * 8 * E));
                            S::blend::<K, E>(kit, from, &by, top)
                        });
                    }
                });
            }
            _ => {
                let by = S::taps(kit, &filters[dx]);
                let (half, _) = half.as_chunks_mut::<W>();
                let half = &mut half[..high + 7];
                let lines = frame.lines::<L>(c, (at.0 - 3, at.1 - 3), high + 7, own);
                let mut rows = half.iter_mut();
                lines.each::<L>(|line| {
                    let Some(half) = rows.next() else {
                        return;
                    };
                    let eights = half.as_chunks_mut::<8>().0.as_chunks_mut::<E>().0;
                    for (i, out) in eights.iter_mut().enumerate() {
                        let from = std::array::from_fn(|k| tiles(line, i * 8 * E + k));
                        *out = S::blend::<K, E>(kit, from, &by, top);
                    }
                });
                let by = S::taps(kit, &filters[dy]);
                for (y, lines) in half.array_windows::<8>().enumerate() {
                    to.line::<W, E>(x, y, |i| {
                        let from = std::array::from_fn(|k| tiles(&lines[k], i * 8 * E));
                        S::blend::<K, E>(kit, from, &by, top)
                    });
                }
            }
        }
    }
    /// From a picture of another size: each sample has a place of its own between those there. (One
    /// after the other: few films change their size, and those only for a moment.)
    fn scaled(&self, work: &mut Work<S>, to: &mut To<S>) {
        let filters = &FILTERS[usize::from(self.filter) & 3];
        let sum = |of: &dyn Fn(usize) -> i32, by: &[i16; 8]| {
            let sum: i32 = (0..8).map(|k| of(k) * i32::from(by[k])).sum();
            S::of(((sum + 64) >> 7).clamp(0, to.top))
        };
        let shape = self.frame.shape;
        let last = [shape.wide(self.c), shape.high(self.c)].map(|v| v as i32 - 1);
        let ([x, y], [step_x, step_y]) = (self.at, self.step);
        // The eight lines around the one at hand, by turns in the same places.
        let half = &mut work.half;
        let mut there = 0;
        for row in 0..self.high {
            let place = (y & 15) + step_y * row as i32;
            let from = (place >> 4) as usize;
            while there < from + 8 {
                let source = ((y >> 4) + there as i32 - 3).clamp(0, last[1]) as usize;
                let line = self.frame.line(self.c, source);
                for (i, out) in half[there % 8 * 64..][..self.wide].iter_mut().enumerate() {
                    let place = x + step_x * i as i32;
                    let of = |k: usize| {
                        let at = (place >> 4) + k as i32 - 3;
                        line[at.clamp(0, last[0]) as usize].get()
                    };
                    *out = sum(&of, &filters[(place & 15) as usize]);
                }
                there += 1;
            }
            let by = &filters[(place & 15) as usize];
            for x in 0..self.wide {
                let v = sum(&|k| half[(from + k) % 8 * 64 + x].get(), by);
                let out = &mut to.out[row * to.stride + x];
                *out = if to.second { out.mean(v) } else { v };
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;
    use crate::swdec::bands::{Shape, Shelf};
    use std::sync::Arc;

    /// Blocks are those of the standard's two sums, wherever they lie and whatever their size.
    fn check<S: Sample>(depth: u32) {
        let mut rng = Rng(31);
        let shape = Shape {
            wide: 90,
            high: 75,
            planes: 3,
            halved: [1, 1],
            band: 6,
            room: 16,
        };
        let shelf: Arc<Shelf<S>> = Arc::default();
        let frame = Frame::<S, ()>::new(shape, 1, 0, &shelf);
        for i in 0..shape.bands() {
            let mut band = shelf.take(shape);
            for v in band.iter_mut().flatten() {
                *v = S::of(match rng.below(3) {
                    0 => 0,
                    1 => (1 << depth) - 1,
                    _ => rng.below(1 << depth) as i32,
                });
            }
            frame.give(i, band);
        }
        let mut work = Work::default();
        let top = (1 << depth) - 1;
        for round in 0..900 {
            let c = rng.below(2);
            let last = [shape.wide(c) as i32 - 1, shape.high(c) as i32 - 1];
            let step = match round % 3 {
                0 => [16, 16],
                _ => [0, 1].map(|_| 1 + rng.below(80) as i32),
            };
            let from = From {
                frame: &frame,
                c,
                at: last.map(|last| rng.below(16 * (last as usize + 160)) as i32 - 1280),
                step,
                filter: rng.below(4) as u8,
                wide: [4, 8, 16, 32, 64, 40][rng.below(6)],
                high: [4, 8, 16, 32, 64][rng.below(5)],
            };
            let at = match round % 2 {
                0 => from.at,
                _ => from.at.map(|v| if rng.below(2) == 0 { v & !15 } else { v }),
            };
            let from = From { at, ..from };
            let second = rng.below(2) == 1;
            let first: Vec<S> = (0..64 * 80)
                .map(|_| S::of(rng.below(1 << depth) as i32))
                .collect();
            let mut out = first.clone();
            let mut to = To {
                out: &mut out,
                stride: 80,
                top,
                second,
            };
            from.make(&mut work, &mut to);
            let filters = &FILTERS[usize::from(from.filter)];
            let ([x, y], [sx, sy]) = (from.at, from.step);
            let round = |sum: i32| ((sum + 64) >> 7).clamp(0, top);
            let line = |r: i32, i: i32| {
                let p = x + sx * i;
                let source = frame.line(c, ((y >> 4) + r - 3).clamp(0, last[1]) as usize);
                let each = (0..8).map(|t| {
                    let at = ((p >> 4) + t - 3).clamp(0, last[0]) as usize;
                    i32::from(filters[(p & 15) as usize][t as usize]) * source[at].get()
                });
                round(each.sum())
            };
            for r in 0..from.high {
                for i in 0..from.wide {
                    let p = (y & 15) + sy * r as i32;
                    let each = (0..8).map(|t| {
                        let by = filters[(p & 15) as usize][t as usize];
                        i32::from(by) * line((p >> 4) + t, i as i32)
                    });
                    let v = round(each.sum());
                    let old = first[r * 80 + i].get();
                    let right = if second { (old + v + 1) >> 1 } else { v };
                    let made = out[r * 80 + i].get();
                    assert_eq!(made, right, "{:?} {step:?} {i}, {r}", from.at);
                }
            }
        }
    }
    #[test]
    fn blocks_are_the_two_sums_of_the_book() {
        check::<u8>(8);
        check::<u16>(10);
        check::<u16>(12);
    }
}
