//! Blocks taken from other pictures (8.5.2.3, 8.5.2.4): between their samples, and the mean of two.
//!
//! A block is worked out in strips of 8, 16, 32 or 64 samples, whichever hold it: with a width known
//! beforehand the processor takes many samples of a line at once. What lies to the right of a block
//! may be written to, for nothing is there yet.

use super::super::bands::{Frame, Sample};
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
use super::super::kit::Best;
use super::super::kit::{Eights, Kit, Usual};
use super::tables::FILTERS;

/// The most lines, and samples to each, that are read for a block of 64 x 64. (Of the samples one
/// more than are needed: so they are read by eights.)
const MOST: usize = 64 + 8;

/// The weights of every filter for every sixteenth between two samples, as a processor wants them.
type Weights<S, K> = [[<S as Sample>::Taps<K>; 16]; 4];
fn weights<S: Sample, K: Kit>(kit: K) -> Box<Weights<S, K>> {
    Box::new(FILTERS.map(|filter| filter.map(|by| S::taps(kit, &by))))
}
/// Room to work in, kept from one block to the next.
pub(super) struct Work<S: Sample> {
    room: Room<S>,
    usual: Box<Weights<S, Usual>>,
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_endian = "little")
    ))]
    best: Option<(Best, Box<Weights<S, Best>>)>,
}
/// (What is in it is nobody's.)
struct Room<S> {
    own: [S; MOST * MOST],
    /// Lines already worked out across, of a block that needs both ways.
    half: [S; MOST * 64],
}
impl<S: Sample> Default for Work<S> {
    fn default() -> Self {
        Self {
            room: Room {
                own: [S::default(); MOST * MOST],
                half: [S::default(); MOST * 64],
            },
            usual: weights::<S, Usual>(Usual),
            #[cfg(any(
                target_arch = "x86_64",
                all(target_arch = "aarch64", target_endian = "little")
            ))]
            best: Best::there().map(|kit| (kit, weights::<S, Best>(kit))),
        }
    }
}

/// Where a block goes: from sample `x` of the first line of `out` on.
pub(super) struct To<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    pub x: usize,
    /// The largest sample.
    pub top: i32,
    /// There is one already: what is left is the mean of the two.
    pub second: bool,
}
impl<S: Sample> To<'_, S> {
    /// `W` samples of each line from the block's sample `x` on.
    #[inline(always)]
    fn lines<const W: usize>(&mut self, x: usize) -> impl Iterator<Item = &mut [S; W]> {
        let x = self.x + x;
        let lines = self.out.chunks_exact_mut(self.stride);
        lines.map(move |line| line[x..].first_chunk_mut().expect("lines have room"))
    }
}
/// What was worked out goes there.
#[inline(always)]
fn put<S: Sample, const E: usize>(out: &mut Eights<S, E>, made: &Eights<S, E>, second: bool) {
    *out = if second { S::means(out, made) } else { *made };
}
/// Samples of a line, `E` times eight at a time.
#[inline(always)]
fn tiles<S, const W: usize, const E: usize>(line: &[S; W]) -> &[Eights<S, E>] {
    line.as_chunks().0.as_chunks().0
}
#[inline(always)]
fn tiles_mut<S, const W: usize, const E: usize>(line: &mut [S; W]) -> &mut [Eights<S, E>] {
    line.as_chunks_mut().0.as_chunks_mut().0
}

/// Where a block is taken from, or the two of both planes of chroma.
pub(super) struct From<'a, S: Sample> {
    pub frame: &'a Frame<S, ()>,
    /// The first plane.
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
    /// Works a block out, for each of the planes.
    pub fn make(&self, work: &mut Work<S>, to: &mut [To<S>]) {
        if self.step != [16; 2] {
            for (i, to) in to.iter_mut().enumerate() {
                self.scaled(self.c + i, &mut work.room, to);
            }
            return;
        }
        let mut x = 0;
        while x < self.wide {
            macro_rules! strip {
                ($w:literal, $e:literal) => {{
                    self.strip::<$w, { $w + 8 }, $e>(x, work, to);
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
        to: &mut [To<S>],
    ) {
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        if let Some((kit, weights)) = &work.best {
            // SAFETY: the processor has what the function is made for.
            return unsafe { self.strip_best::<W, L, E>(*kit, weights, x, &mut work.room, to) };
        }
        self.strip_usual::<W, L, E>(&work.usual, x, &mut work.room, to);
    }
    #[inline(never)]
    fn strip_usual<const W: usize, const L: usize, const E: usize>(
        &self,
        weights: &Weights<S, Usual>,
        x: usize,
        room: &mut Room<S>,
        to: &mut [To<S>],
    ) {
        self.strip_with::<Usual, W, L, E>(Usual, weights, x, room, to);
    }
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_endian = "little")
    ))]
    #[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2"))]
    #[cfg_attr(target_arch = "aarch64", target_feature(enable = "dotprod"))]
    #[inline(never)]
    fn strip_best<const W: usize, const L: usize, const E: usize>(
        &self,
        kit: Best,
        weights: &Weights<S, Best>,
        x: usize,
        room: &mut Room<S>,
        to: &mut [To<S>],
    ) {
        self.strip_with::<Best, W, L, E>(kit, weights, x, room, to);
    }
    #[inline(always)]
    fn strip_with<K: Kit, const W: usize, const L: usize, const E: usize>(
        &self,
        kit: K,
        weights: &Weights<S, K>,
        x: usize,
        room: &mut Room<S>,
        to: &mut [To<S>],
    ) {
        let weights = &weights[usize::from(self.filter) & 3];
        let [dx, dy] = self.at.map(|at| (at & 15) as usize);
        let at = ((self.at[0] >> 4) + x as i32, self.at[1] >> 4);
        let (frame, high) = (self.frame, self.high);
        let Room { own, half } = room;
        for (c, to) in (self.c..).zip(to) {
            let (top, second) = (to.top, to.second);
            match (dx, dy) {
                (0, 0) => {
                    let mut out = to.lines::<W>(x);
                    frame.lines::<W>(c, at, high, own).each::<W>(|line| {
                        let Some(out) = out.next() else { return };
                        for (out, line) in tiles_mut::<S, W, E>(out).iter_mut().zip(tiles(line)) {
                            put(out, line, second);
                        }
                    });
                }
                (_, 0) => {
                    // (A copy: so they are read once, not for every line.)
                    let by = &{ weights[dx] };
                    let mut out = to.lines::<W>(x);
                    let lines = frame.lines::<L>(c, (at.0 - 3, at.1), high, own);
                    lines.each::<L>(|line| {
                        let Some(out) = out.next() else { return };
                        for (i, out) in tiles_mut::<S, W, E>(out).iter_mut().enumerate() {
                            put(
                                out,
                                &S::along::<K, E>(kit, &line[i * 8 * E..], by, top),
                                second,
                            );
                        }
                    });
                }
                (0, _) => {
                    let lines = frame.lines::<W>(c, (at.0, at.1 - 3), high + 7, own);
                    let none = [S::default(); W];
                    let mut all = [&none; MOST];
                    let mut places = all.iter_mut();
                    lines.each::<W>(|line| {
                        if let Some(place) = places.next() {
                            *place = line;
                        }
                    });
                    let all = all[..high + 7].iter().copied();
                    down::<S, K, W, E>(kit, all, &weights[dy], x, to);
                }
                _ => {
                    let by = &{ weights[dx] };
                    let half = &mut half.as_chunks_mut::<W>().0[..high + 7];
                    let lines = frame.lines::<L>(c, (at.0 - 3, at.1 - 3), high + 7, own);
                    let mut rows = half.iter_mut();
                    lines.each::<L>(|line| {
                        let Some(out) = rows.next() else { return };
                        for (i, out) in tiles_mut::<S, W, E>(out).iter_mut().enumerate() {
                            *out = S::along::<K, E>(kit, &line[i * 8 * E..], by, top);
                        }
                    });
                    down::<S, K, W, E>(kit, half.iter(), &weights[dy], x, to);
                }
            }
        }
    }
    /// From a picture of another size: each sample has a place of its own between those there. (One
    /// after the other: few films change their size, and those only for a moment.)
    fn scaled(&self, c: usize, room: &mut Room<S>, to: &mut To<S>) {
        let filters = &FILTERS[usize::from(self.filter) & 3];
        let sum = |of: &dyn Fn(usize) -> i32, by: &[i16; 8]| {
            let sum: i32 = (0..8).map(|k| of(k) * i32::from(by[k])).sum();
            S::of(((sum + 64) >> 7).clamp(0, to.top))
        };
        let shape = self.frame.shape;
        let last = [shape.wide(c), shape.high(c)].map(|v| v as i32 - 1);
        let ([x, y], [step_x, step_y]) = (self.at, self.step);
        // The eight lines around the one at hand, by turns in the same places.
        let half = &mut room.half;
        let mut there = 0;
        for row in 0..self.high {
            let place = (y & 15) + step_y * row as i32;
            let from = (place >> 4) as usize;
            while there < from + 8 {
                let source = ((y >> 4) + there as i32 - 3).clamp(0, last[1]) as usize;
                let line = self.frame.line(c, source);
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
            let out = &mut to.out[row * to.stride + to.x..][..self.wide];
            for (x, out) in out.iter_mut().enumerate() {
                let v = sum(&|k| half[(from + k) % 8 * 64 + x].get(), by);
                *out = if to.second { out.mean(v) } else { v };
            }
        }
    }
}
/// All lines of a strip of `W` samples from the block's sample `x` on, worked out of those above and
/// below them: `E` times eight columns after the other, so that a processor keeps its eight lines at
/// hand.
#[inline(always)]
fn down<'a, S: Sample, K: Kit, const W: usize, const E: usize>(
    kit: K,
    lines: impl Iterator<Item = &'a [S; W]> + Clone,
    by: &S::Taps<K>,
    x: usize,
    to: &mut To<S>,
) {
    let (top, second) = (to.top, to.second);
    let by = &{ *by };
    for i in 0..W / (8 * E) {
        let mut out = to.lines::<W>(x);
        let from = lines.clone().map(|line| &tiles(line)[i]);
        S::down::<K, E>(kit, from, by, top, |made| {
            if let Some(out) = out.next() {
                put(&mut tiles_mut(out)[i], &made, second);
            }
        });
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
            let to = To {
                out: &mut out,
                stride: 80,
                x: 0,
                top,
                second,
            };
            from.make(&mut work, &mut [to]);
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
