//! The filter over the edges of blocks and of transforms (8.8): a row of blocks of 64 x 64 after the
//! other, once all of it is made. In each of them the upright edges come first, then the level ones.

use super::super::bands::{Sample, Shape};
use super::super::lanes::{turned, I16x8};
use super::tables::{HIGH, WIDE};

/// What the filter asks about a block of 8 x 8.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Unit {
    /// Of the block it is part of.
    pub size: u8,
    pub tx: [u8; 2],
    /// The edges of its transforms are smoothed, too, not only its own.
    pub inside: bool,
    pub level: u8,
}
/// Blocks of 16 x 16.
const SIXTEEN: u8 = 6;

/// How strongly edges are smoothed, by level.
pub(super) struct Smooth {
    /// How far neighbours may differ for an edge to be one of coding: next to each other, and across
    /// the edge; and from where on they are rough.
    limits: [[i16; 3]; 64],
    depth: u32,
    /// The picture, in blocks of 8 x 8.
    pub rows: usize,
    pub columns: usize,
}
/// The lines of a plane that a row of blocks changes: its own, and the last ones of the row above.
pub(super) struct Lines<'a, S> {
    pub now: &'a mut [S],
    pub before: &'a mut [S],
    pub stride: usize,
}
impl<S: Sample> Lines<'_, S> {
    /// Eight samples from place `x` of line `y - 8` on.
    #[inline(always)]
    fn at(&mut self, x: usize, y: usize) -> Option<&mut [S; 8]> {
        let (plane, y) = match y.checked_sub(8) {
            Some(y) => (&mut *self.now, y),
            None => {
                let lines = self.before.len() / self.stride;
                (&mut *self.before, (lines + y).checked_sub(8)?)
            }
        };
        plane.get_mut(y * self.stride + x..)?.first_chunk_mut()
    }
}

impl Smooth {
    pub fn new(sharpness: u8, depth: u32, (rows, columns): (usize, usize)) -> Self {
        let less = match sharpness {
            0 => 0,
            1..=4 => 1,
            _ => 2,
        };
        let mut limits = [[0; 3]; 64];
        for (level, out) in limits.iter_mut().enumerate() {
            let level = level as i16;
            let mut limit = level >> less;
            if sharpness > 0 {
                limit = limit.min(9 - i16::from(sharpness));
            }
            let limit = limit.max(1);
            *out = [limit, 2 * (level + 2) + limit, level >> 4].map(|v| v << (depth - 8));
        }
        Self {
            limits,
            depth,
            rows,
            columns,
        }
    }

    /// Smooths a row of blocks of 64 x 64. `units`: what is in it, eight lines of them, `across` to a
    /// line. `planes`: which ones there are, with their lines.
    pub fn row<S: Sample>(
        &self,
        row: usize,
        units: &[Unit],
        across: usize,
        shape: Shape,
        planes: &mut [Lines<S>],
    ) {
        for first in (0..self.columns).step_by(8) {
            for (c, lines) in planes.iter_mut().enumerate() {
                let halved = shape.halved(c).map(|v| v as usize);
                self.block::<S, false>((row, first), units, across, c, halved, lines);
                self.block::<S, true>((row, first), units, across, c, halved, lines);
            }
        }
    }
    /// The upright edges of a block of 64 x 64, or its level ones.
    fn block<S: Sample, const LEVEL: bool>(
        &self,
        (row, first): (usize, usize),
        units: &[Unit],
        across: usize,
        c: usize,
        halved: [usize; 2],
        lines: &mut Lines<S>,
    ) {
        let half = halved[usize::from(LEVEL)];
        for y in (0..8.min(self.rows - row)).step_by(1 << halved[1]) {
            let line = &units[y * across..][..across];
            for x in (first..self.columns.min(first + 8)).step_by(1 << halved[0]) {
                let unit = &line[x];
                if unit.level == 0 {
                    continue;
                }
                let tx = unit.tx[usize::from(c > 0)];
                // Of chroma at half the size, blocks have twice that side at least.
                let size = usize::from(match half {
                    0 => unit.size,
                    _ => unit.size.max(SIXTEEN),
                });
                let (at, long, end) = match LEVEL {
                    false => (x, WIDE[size], self.columns),
                    true => (row + y, HIGH[size], self.rows),
                };
                // Its place in the block of 64 x 64, in edges of blocks of 8 x 8 of the plane.
                let place = (at & 7) >> half;
                let own = at % usize::from(long) == 0;
                let edge = place * 2 % (1 << tx) == 0 && unit.inside;
                let limits = &self.limits[usize::from(unit.level) & 63];
                let (px, py) = ((x << 3) >> halved[0], (y << 3) >> halved[1]);
                if at > 0 && (own || edge) {
                    let mut reach = match tx {
                        0 if place % 4 == 0 => 1,
                        tx => tx.min(2),
                    };
                    // (A wide one would look beyond the picture.)
                    if half == 1 && at + 1 == end {
                        reach = reach.min(1);
                    }
                    self.edge::<S, LEVEL>(lines, px, py, reach, limits);
                }
                // Between transforms of 4 x 4. (Of chroma at half the size the one after the last
                // block of 8 x 8 lies beyond the picture; and none is smoothed along that column.)
                let beyond = half == 1 && at + 1 == end;
                let last = LEVEL && halved[0] == 1 && x + 1 == self.columns;
                if tx == 0 && unit.inside && !beyond && !last {
                    let (px, py) = if LEVEL { (px, py + 4) } else { (px + 4, py) };
                    self.edge::<S, LEVEL>(lines, px, py, 0, limits);
                }
            }
        }
    }

    /// Eight samples along an edge that lies before place `x` or above line `y`.
    #[inline(always)]
    fn edge<S: Sample, const LEVEL: bool>(
        &self,
        lines: &mut Lines<S>,
        x: usize,
        y: usize,
        reach: u8,
        limits: &[i16; 3],
    ) {
        // (Less a half of the largest: so 16 bits hold every sum, and the ends are those of the
        // narrow filter.)
        let half = I16x8::all(1 << (self.depth - 1));
        let none = I16x8::all(0);
        let of = |line: &[S; 8]| S::lanes(line).sub(half);
        let to = |v: I16x8| S::of_lanes(v.add(half));
        let (mut p, mut q) = ([none; 8], [none; 8]);
        let y = y + 8;
        if LEVEL {
            let far = if reach == 2 { 8 } else { 4 };
            for i in 0..far {
                let (Some(one), Some(two)) = (
                    lines.at(x, y - 1 - i).map(|line| of(line)),
                    lines.at(x, y + i).map(|line| of(line)),
                ) else {
                    return;
                };
                (p[i], q[i]) = (one, two);
            }
            let far = self.smooth(&mut p, &mut q, reach, limits);
            for i in 0..far {
                if let Some(line) = lines.at(x, y - 1 - i) {
                    *line = to(p[i]);
                }
                if let Some(line) = lines.at(x, y + i) {
                    *line = to(q[i]);
                }
            }
            return;
        }
        let take = |lines: &mut Lines<S>, x: usize| {
            let mut rows = [none; 8];
            for (i, row) in rows.iter_mut().enumerate() {
                if let Some(line) = lines.at(x, y + i) {
                    *row = of(line);
                }
            }
            turned(rows)
        };
        let put = |lines: &mut Lines<S>, x: usize, columns: [I16x8; 8]| {
            for (i, row) in turned(columns).into_iter().enumerate() {
                if let Some(line) = lines.at(x, y + i) {
                    *line = to(row);
                }
            }
        };
        if reach == 2 {
            p = take(lines, x - 8);
            p.reverse();
            q = take(lines, x);
        } else {
            let near = take(lines, x - 4);
            for i in 0..4 {
                (p[i], q[i]) = (near[3 - i], near[4 + i]);
            }
        }
        match self.smooth(&mut p, &mut q, reach, limits) {
            0 => {}
            1..=3 => put(
                lines,
                x - 4,
                [p[3], p[2], p[1], p[0], q[0], q[1], q[2], q[3]],
            ),
            _ => {
                p.reverse();
                put(lines, x - 8, p);
                put(lines, x, q);
            }
        }
    }

    /// Eight times the samples before an edge and behind it, the nearest first (8.8.5). `reach`: by
    /// the narrow filter alone (0), also by that over 8 samples (1), or by that over 16 (2). Says how
    /// many on either side are changed.
    #[inline(always)]
    fn smooth(
        &self,
        p: &mut [I16x8; 8],
        q: &mut [I16x8; 8],
        reach: u8,
        limits: &[i16; 3],
    ) -> usize {
        let [limit, across, rough] = limits.map(I16x8::all);
        let over = |a: I16x8, b: I16x8, most: I16x8| most.less(a.sub(b).abs());
        // (All ones is less than zeros: the least of two says whether either is.)
        let step = p[0].sub(q[0]).abs();
        let step = step.add(step).add(p[1].sub(q[1]).abs().down::<1>());
        let mut off = across.less(step);
        for side in [&*p, &*q] {
            for i in 0..3 {
                off = off.min(over(side[i + 1], side[i], limit));
            }
        }
        if !off.add(I16x8::all(1)).any() {
            return 0;
        }
        let none = I16x8::all(0);
        let all = I16x8::all(-1);
        let one = I16x8::all(1 << (self.depth - 8));
        let far = |from: std::ops::Range<usize>| {
            let each = from.map(|i| over(p[i], p[0], one).min(over(q[i], q[0], one)));
            each.fold(none, I16x8::min)
        };
        // Where not even the filter over 8 samples is to work, and where not that over 16.
        let steep = if reach > 0 { off.min(far(1..4)) } else { all };
        let steeper = if reach > 1 { steep.min(far(4..8)) } else { all };
        let some = |not: I16x8| not.add(I16x8::all(1)).any();
        let (p_old, q_old) = (*p, *q);
        let mut far = 2;
        if off.choose(none, steep).any() {
            let ends = 1i16 << (self.depth - 1);
            let (least, most) = (I16x8::all(-ends), I16x8::all(ends - 1));
            let within = |v: I16x8| v.within(least, most);
            let high = over(p[1], p[0], rough).min(over(q[1], q[0], rough));
            let inner = q[0].sub(p[0]);
            let by = high.and(within(p[1].sub(q[1])));
            let by = within(by.add(inner).add(inner).add(inner));
            let one = within(by.add(I16x8::all(4))).down::<3>();
            let two = within(by.add(I16x8::all(3))).down::<3>();
            let outer = high.choose(none, one.add(I16x8::all(1)).down::<1>());
            q[0] = within(q[0].sub(one));
            p[0] = within(p[0].add(two));
            q[1] = within(q[1].sub(outer));
            p[1] = within(p[1].add(outer));
        }
        if some(steep) {
            far = 3;
            let made = wide::<4, 3>(&p_old, &q_old, 4);
            for i in 0..3 {
                p[i] = steep.choose(p[i], made[2 - i].down::<3>());
                q[i] = steep.choose(q[i], made[3 + i].down::<3>());
            }
        }
        if some(steeper) {
            far = 7;
            let made = wide::<8, 7>(&p_old, &q_old, 8);
            for i in 0..7 {
                p[i] = steeper.choose(p[i], made[6 - i].down::<4>());
                q[i] = steeper.choose(q[i], made[7 + i].down::<4>());
            }
        }
        for i in 0..far {
            p[i] = off.choose(p_old[i], p[i]);
            q[i] = off.choose(q_old[i], q[i]);
        }
        far
    }
}
/// The sums of `2 * H` neighbours of each sample, itself twice and those beyond the last one `H - 1`
/// steps from the edge as that one; from the farthest changed before the edge to that behind it.
#[inline(always)]
fn wide<const H: usize, const N: usize>(p: &[I16x8; 8], q: &[I16x8; 8], round: i16) -> [I16x8; 14] {
    // Place `i` counts from the farthest one before the edge.
    let v = |i: usize| if i < H { p[H - 1 - i] } else { q[i - H] };
    let last = 2 * H - 1;
    // Around place 1: the first one counts `N` times.
    let mut sum = I16x8::all(round).add(v(1));
    for _ in 0..N {
        sum = sum.add(v(0));
    }
    for i in 1..=H {
        sum = sum.add(v(i));
    }
    let mut out = [sum; 14];
    for i in 1..2 * N {
        // From around place `i` to around place `i + 1`.
        sum = sum.sub(v(i)).add(v(i + 1));
        sum = sum
            .sub(v(i.saturating_sub(N)))
            .add(v((i + 1 + N).min(last)));
        out[i] = sum;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Samples across an edge as the standard has them smoothed (8.8.5): `v[8]` is the first one
    /// behind it.
    fn book(v: &mut [i32; 16], size: u8, [limit, blimit, thresh]: [i32; 3], depth: u32) {
        let (p, q) = (|i: usize| 7 - i, |i: usize| 8 + i);
        let d = |a: usize, b: usize| (v[a] - v[b]).abs();
        let high = d(p(1), p(0)) > thresh || d(q(1), q(0)) > thresh;
        let near = (0..3).all(|i| d(p(i + 1), p(i)) <= limit && d(q(i + 1), q(i)) <= limit);
        if !near || d(p(0), q(0)) * 2 + d(p(1), q(1)) / 2 > blimit {
            return;
        }
        let one = 1 << (depth - 8);
        let flat = |r: std::ops::Range<usize>| {
            r.into_iter()
                .all(|i| d(p(i), p(0)) <= one && d(q(i), q(0)) <= one)
        };
        let log2 = match size {
            _ if size == 0 || !flat(1..4) => 0,
            _ if size == 1 || !flat(4..8) => 3,
            _ => 4,
        };
        if log2 == 0 {
            let half = 0x80 << (depth - 8);
            let clamp = |v: i32| v.clamp(-(1 << (depth - 1)), (1 << (depth - 1)) - 1);
            let [ps1, ps0, qs0, qs1] = [v[p(1)], v[p(0)], v[q(0)], v[q(1)]].map(|v| v - half);
            let filter = if high { clamp(ps1 - qs1) } else { 0 };
            let filter = clamp(filter + 3 * (qs0 - ps0));
            let one = clamp(filter + 4) >> 3;
            let two = clamp(filter + 3) >> 3;
            v[q(0)] = clamp(qs0 - one) + half;
            v[p(0)] = clamp(ps0 + two) + half;
            if !high {
                let filter = (one + 1) >> 1;
                v[q(1)] = clamp(qs1 - filter) + half;
                v[p(1)] = clamp(ps1 + filter) + half;
            }
            return;
        }
        let n = (1i32 << (log2 - 1)) - 1;
        let old = *v;
        let at = |i: i32| old[(8 + i) as usize];
        for i in -n..n {
            let near: i32 = (-n..=n).map(|j| at((i + j).clamp(-(n + 1), n))).sum();
            v[(8 + i) as usize] = (at(i) + near + (1 << (log2 - 1))) >> log2;
        }
    }

    fn check<S: Sample>(depth: u32) {
        let mut rng = Rng(17);
        let mut changed = [0; 3];
        for round in 0..6000 {
            let sharpness = rng.below(8) as u8;
            let smooth = Smooth::new(sharpness, depth, (8, 8));
            let level = 1 + rng.below(63);
            let limits = &smooth.limits[level];
            let (reach, level_edge) = ((round % 3) as u8, round % 2 == 0);
            // Two flat sides, more or less.
            let top = (1usize << depth) - 1;
            let (rough, high) = ([1, 2, 5, 40][rng.below(4)], rng.below(30) << (depth - 8));
            let base = rng.below(top - high);
            let stride = 24;
            let mut lines: Vec<S> = (0..stride * 24)
                .map(|i| {
                    let (x, y) = (i % stride, i / stride);
                    let behind = if level_edge { y >= 8 } else { x >= 8 };
                    let v =
                        base + if behind { high } else { 0 } + (rng.below(rough) << (depth - 8));
                    S::of(v.min(top) as i32)
                })
                .collect();
            let first = lines.clone();
            let (before, now) = lines.split_at_mut(stride * 8);
            let mut planes = Lines {
                now,
                before,
                stride,
            };
            if level_edge {
                smooth.edge::<S, true>(&mut planes, 8, 0, reach, limits);
            } else {
                smooth.edge::<S, false>(&mut planes, 8, 0, reach, limits);
            }
            let mut right = first.clone();
            for k in 0..8 {
                let at = |i: usize| match level_edge {
                    true => i * stride + 8 + k,
                    false => (8 + k) * stride + i,
                };
                let mut v = std::array::from_fn(|i| first[at(i)].get());
                let old = v;
                book(&mut v, reach, limits.map(i32::from), depth);
                changed[usize::from(reach)] += usize::from(v != old);
                (0..16).for_each(|i| right[at(i)] = S::of(v[i]));
            }
            let same = lines.iter().zip(&right).all(|(a, b)| a.get() == b.get());
            assert!(same, "{reach}, level {level_edge}, {limits:?}, {depth}");
        }
        assert!(changed.iter().all(|many| *many > 1000), "{changed:?}");
    }
    #[test]
    fn edges_are_smoothed_as_the_book_says() {
        check::<u8>(8);
        check::<u16>(8);
        check::<u16>(10);
        check::<u16>(12);
    }
}
