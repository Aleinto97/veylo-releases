//! Blocks taken from other pictures, as VP8 and VP9 do it (8.5.2.3 and 8.5.2.4 of the latter, 18.3 of
//! the former): between their samples, and the mean of two.
//!
//! A block is worked out in strips of 8, 16, 32 or 64 samples, whichever hold it: with a width known
//! beforehand the processor takes many samples of a line at once. What lies to the right of a block
//! may be written to, for nothing is there yet.

use super::bands::{Frame, Lines, Sample};
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
use super::kit::Best;
use super::kit::{put, Eights, Kit, Usual};
use super::rows::{Rows, RowsMut};

/// The most lines, and samples to each, that are read for a block of 64 x 64. (Of the samples one
/// more than are needed: so they are read by eights.)
const MOST: usize = 64 + 8;

/// For four filters the weights of the eight samples around each sixteenth of the way from one sample
/// to the next.
pub(super) type Filters = [[[i16; 8]; 16]; 4];

/// Room to work in, kept from one block to the next.
pub(super) struct Work<S: Sample> {
    filters: &'static Filters,
    room: Room<S>,
    way: Way<S>,
}
/// (What is in it is nobody's.)
struct Room<S> {
    own: [S; MOST * MOST],
    /// Lines already worked out across, of a block that needs both ways.
    half: [S; MOST * 64],
}
impl<S: Sample> Work<S> {
    pub fn new(filters: &'static Filters) -> Self {
        Self {
            filters,
            room: Room {
                own: [S::default(); MOST * MOST],
                half: [S::default(); MOST * 64],
            },
            way: Way::new(filters),
        }
    }
}

/// The weights of every filter for every sixteenth between two samples, as a processor wants them.
type Weights<S, K> = [[<S as Sample>::Taps<K>; 16]; 4];
fn weights<S: Sample, K: Kit>(kit: K, filters: &Filters) -> Box<Weights<S, K>> {
    Box::new(filters.map(|filter| filter.map(|by| S::taps(kit, &by))))
}
/// The sums of lines, the way this processor makes them best.
struct Way<S: Sample> {
    usual: Box<Weights<S, Usual>>,
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_endian = "little")
    ))]
    best: Option<(Best, Box<Weights<S, Best>>)>,
}
impl<S: Sample> Way<S> {
    fn new(filters: &Filters) -> Self {
        Self {
            usual: weights::<S, Usual>(Usual, filters),
            #[cfg(any(
                target_arch = "x86_64",
                all(target_arch = "aarch64", target_endian = "little")
            ))]
            best: Best::there().map(|kit| (kit, weights::<S, Best>(kit, filters))),
        }
    }
}
/// A strip of a block in one plane.
struct Strip<'a, S> {
    /// What it is made of: from three samples before it on where it lies between samples, and from
    /// three lines above it on where it lies between lines.
    lines: Lines<'a, S>,
    /// Which part of a sample lies between, across and down, in sixteenths.
    part: [usize; 2],
    /// Where it goes: from the first sample of the first line on.
    out: &'a mut [S],
    stride: usize,
    high: usize,
    /// The largest sample.
    top: i32,
    /// What is left is the mean of what was there and of this.
    second: bool,
}
impl<S: Sample> Way<S> {
    /// Works a strip of `W` samples out, for which `L` are read; `N`, which are `E` times eight, at
    /// once. `FEW`: only the first four count.
    #[inline(always)]
    fn make<const W: usize, const L: usize, const N: usize, const E: usize, const FEW: bool>(
        &self,
        filter: usize,
        strip: Strip<S>,
        half: &mut [S],
    ) {
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        if let Some((kit, weights)) = &self.best {
            // SAFETY: the processor has what the function is made for.
            return unsafe { best::<S, W, L, N, E, FEW>(*kit, &weights[filter], strip, half) };
        }
        usual::<S, W, L, N, E, FEW>(&self.usual[filter], strip, half);
    }
}
#[inline(never)]
fn usual<
    S: Sample,
    const W: usize,
    const L: usize,
    const N: usize,
    const E: usize,
    const FEW: bool,
>(
    weights: &[S::Taps<Usual>; 16],
    strip: Strip<S>,
    half: &mut [S],
) {
    made::<S, Usual, W, L, N, E, FEW>(Usual, weights, strip, half);
}
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2"))]
#[cfg_attr(target_arch = "aarch64", target_feature(enable = "dotprod"))]
#[inline(never)]
fn best<
    S: Sample,
    const W: usize,
    const L: usize,
    const N: usize,
    const E: usize,
    const FEW: bool,
>(
    kit: Best,
    weights: &[S::Taps<Best>; 16],
    strip: Strip<S>,
    half: &mut [S],
) {
    made::<S, Best, W, L, N, E, FEW>(kit, weights, strip, half);
}
#[inline(always)]
fn made<
    S: Sample,
    K: Kit,
    const W: usize,
    const L: usize,
    const N: usize,
    const E: usize,
    const FEW: bool,
>(
    kit: K,
    weights: &[S::Taps<K>; 16],
    strip: Strip<S>,
    half: &mut [S],
) {
    let Strip {
        lines,
        part: [dx, dy],
        out,
        stride,
        high,
        top,
        second,
    } = strip;
    match (dx, dy) {
        (0, 0) => {
            for (y, lines) in lines.parts::<W>() {
                let out = RowsMut::<S, W>::new(&mut out[y * stride..], stride, lines.many());
                for (line, out) in lines.onto(out) {
                    let tiles = tiles::<S, W, E>(line).iter();
                    for (out, line) in tiles_mut::<S, W, E>(out).iter_mut().zip(tiles) {
                        put(out, line, second);
                    }
                }
            }
        }
        (_, 0) => {
            for (y, lines) in lines.parts::<L>() {
                let out = RowsMut::<S, W>::new(&mut out[y * stride..], stride, lines.many());
                across::<S, K, L, W, E, FEW>(kit, &weights[dx], lines, out, top, second);
            }
        }
        _ => {
            // (They are in one piece where nothing is worked out across.)
            let (from, apart) = match dx {
                0 => lines.first(),
                _ => {
                    for (y, lines) in lines.parts::<L>() {
                        let half = RowsMut::<S, W>::new(&mut half[y * W..], W, lines.many());
                        across::<S, K, L, W, E, FEW>(kit, &weights[dx], lines, half, top, false);
                    }
                    (&half[..], W)
                }
            };
            let by = &{ weights[dy] };
            for x in (0..W).step_by(N) {
                let mut lines = Rows::<S, N>::new(&from[x..], apart, high + 7);
                let out = RowsMut::<S, N>::new(&mut out[x..], stride, high);
                let Some(before) = lines.some::<7>() else {
                    return;
                };
                let before = before.map(|line| &tiles::<S, N, E>(line)[0]);
                let both = lines.onto(out);
                let both = both.map(|(line, out)| (&tiles(line)[0], &mut tiles_mut(out)[0]));
                S::down::<K, E, FEW>(kit, before, both, by, top, second);
            }
        }
    }
}
/// `W` samples of each line, worked out of the `L` that begin three before them.
#[inline(always)]
fn across<S: Sample, K: Kit, const L: usize, const W: usize, const E: usize, const FEW: bool>(
    kit: K,
    by: &S::Taps<K>,
    lines: Rows<S, L>,
    out: RowsMut<S, W>,
    top: i32,
    second: bool,
) {
    // (A copy: so they are read once, not for every line.)
    let by = &{ *by };
    for (line, out) in lines.onto(out) {
        for (i, out) in tiles_mut::<S, W, E>(out).iter_mut().enumerate() {
            put(
                out,
                &S::along::<K, E, FEW>(kit, &line[i * 8 * E..], by, top),
                second,
            );
        }
    }
}

/// Where a block goes: from the first sample of `out` on.
pub(super) struct To<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    /// The largest sample.
    pub top: i32,
    /// There is one already: what is left is the mean of the two.
    pub second: bool,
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

/// Where a block is taken from, or both of chroma.
pub(super) struct From<'a, S: Sample> {
    pub frame: &'a Frame<S, ()>,
    /// Its first sample, in sixteenths: across, and down.
    pub at: [i32; 2],
    /// How far it is from one to the next: 16, but for a picture of another size.
    pub step: [i32; 2],
    pub filter: u8,
    pub wide: usize,
    pub high: usize,
}
impl<S: Sample> From<'_, S> {
    /// Works a block of plane `c` out.
    pub fn make(&self, work: &mut Work<S>, c: usize, mut to: To<S>) {
        if self.step != [16; 2] {
            self.scaled(c, work, &mut to);
            return;
        }
        let mut x = 0;
        while x < self.wide {
            // (A strip that is worked out sixteen samples at a time, or eight.)
            macro_rules! strip {
                ($w:literal, $n:literal, $e:literal, $few:literal) => {{
                    self.strip::<$w, { $w + 8 }, $n, $e, $few>(x, work, c, &mut to);
                    x += $w;
                }};
            }
            match self.wide - x {
                64.. => strip!(64, 16, 2, false),
                32.. => strip!(32, 16, 2, false),
                9.. => strip!(16, 16, 2, false),
                5.. => strip!(8, 8, 1, false),
                _ => strip!(8, 8, 1, true),
            }
        }
    }
    /// `W` samples wide, for which `L` are read, and `N`, which are `E` times eight, worked out at
    /// once.
    #[inline(never)]
    fn strip<const W: usize, const L: usize, const N: usize, const E: usize, const FEW: bool>(
        &self,
        x: usize,
        work: &mut Work<S>,
        c: usize,
        to: &mut To<S>,
    ) {
        let part = self.at.map(|at| (at & 15) as usize);
        // What lies around it counts where it lies between samples, or between lines.
        let [before, above] = part.map(|part| if part == 0 { 0 } else { 3 });
        let at = (
            (self.at[0] >> 4) + x as i32 - before,
            (self.at[1] >> 4) - above,
        );
        let many = self.high + if above == 0 { 0 } else { 7 };
        let Work { room, way, .. } = work;
        let own = &mut room.own;
        let lines = match (before, above) {
            (0, 0) => self.frame.lines::<W>(c, at, many, own),
            (0, _) => self.frame.in_one::<W>(c, at, many, own),
            _ => self.frame.lines::<L>(c, at, many, own),
        };
        let strip = Strip {
            lines,
            part,
            out: &mut to.out[x..],
            stride: to.stride,
            high: self.high,
            top: to.top,
            second: to.second,
        };
        way.make::<W, L, N, E, FEW>(usize::from(self.filter) & 3, strip, &mut room.half);
    }
    /// From a picture of another size: each sample has a place of its own between those there. (One
    /// after the other: few films change their size, and those only for a moment.)
    fn scaled(&self, c: usize, work: &mut Work<S>, to: &mut To<S>) {
        let filters = &work.filters[usize::from(self.filter) & 3];
        let sum = |of: &dyn Fn(usize) -> i32, by: &[i16; 8]| {
            let sum: i32 = (0..8).map(|k| of(k) * i32::from(by[k])).sum();
            S::of(((sum + 64) >> 7).clamp(0, to.top))
        };
        let shape = self.frame.shape;
        let last = [shape.wide(c), shape.high(c)].map(|v| v as i32 - 1);
        let ([x, y], [step_x, step_y]) = (self.at, self.step);
        // The eight lines around the one at hand, by turns in the same places.
        let half = &mut work.room.half;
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
            let out = &mut to.out[row * to.stride..][..self.wide];
            for (x, out) in out.iter_mut().enumerate() {
                let v = sum(&|k| half[(from + k) % 8 * 64 + x].get(), by);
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
    use crate::swdec::{vp8, vp9};
    use std::sync::Arc;

    /// Blocks are those of the standard's two sums, wherever they lie and whatever their size.
    /// `step`: every how many-th sixteenth there is a filter for.
    fn check<S: Sample>(depth: u32, all: &'static Filters, step: i32) {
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
        let mut work = Work::new(all);
        let top = (1 << depth) - 1;
        for round in 0..900 {
            let c = rng.below(2);
            let last = [shape.wide(c) as i32 - 1, shape.high(c) as i32 - 1];
            let far = match round % 3 {
                0 => [16, 16],
                _ => [0, 1].map(|_| step * (1 + rng.below(80) as i32)),
            };
            let from = From {
                frame: &frame,
                at: last.map(|last| rng.below(16 * (last as usize + 160)) as i32 - 1280),
                step: far,
                filter: rng.below(4) as u8,
                wide: [4, 8, 16, 32, 64, 40][rng.below(6)],
                high: [4, 8, 16, 32, 64][rng.below(5)],
            };
            let at = match round % 2 {
                0 => from.at,
                _ => from.at.map(|v| if rng.below(2) == 0 { v & !15 } else { v }),
            };
            let at = at.map(|v| v / step * step);
            let from = From { at, ..from };
            let second = rng.below(2) == 1;
            let first: Vec<S> = (0..64 * 80)
                .map(|_| S::of(rng.below(1 << depth) as i32))
                .collect();
            let mut out = first.clone();
            let to = To {
                out: &mut out,
                stride: 80,
                top,
                second,
            };
            from.make(&mut work, c, to);
            let filters = &all[usize::from(from.filter)];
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
                    assert_eq!(made, right, "{:?} {far:?} {i}, {r}", from.at);
                }
            }
        }
    }
    #[test]
    fn blocks_are_the_two_sums_of_the_book() {
        for depth in [10, 12] {
            check::<u16>(depth, &vp9::tables::FILTERS, 1);
        }
        check::<u8>(8, &vp9::tables::FILTERS, 1);
        check::<u8>(8, &vp8::tables::BETWEEN, 2);
    }
}
