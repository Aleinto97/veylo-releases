//! The filter over the edges of blocks and of transforms (7.14): a row of superblocks after the other,
//! once all of it is made: first its upright edges, then the level ones.

use super::super::kit::widest;
use super::super::lanes::U8x16;
use super::super::rows::RowsMut;
use super::super::smooth::{Row, Smoothed};

/// What is to be done with four samples along an edge: the level in the lower six bits (0: nothing),
/// and above them how far: over 4 samples (0), over 8, or 6 in chroma (1), or over 14 (2).
type Kind = u8;

/// The most units that lie one below the other in a row of superblocks.
const DEEP: usize = 32;
/// Those of one row of superblocks, by units of 4 x 4 samples of a plane.
#[derive(Default)]
pub(super) struct Edges {
    /// Of each plane the upright ones, column by column with room for [`DEEP`] in each, and the level
    /// ones, line by line: those every unit begins with.
    kinds: [[Vec<Kind>; 2]; 3],
    /// How many units there are in a line, and on the picture, for luma and for chroma.
    stride: [usize; 2],
    wide: [usize; 2],
}
/// What lies on the near side of edges to come, unit by unit: how long its transform is towards them (0
/// for 4 samples, 64 for 8, 128 for more: as [`Kind`] has it), and how strongly its edges are smoothed,
/// in luma or in either plane of chroma. (With room for sixteen more.)
#[derive(Default)]
struct Line {
    long: Vec<u8>,
    levels: [Vec<u8>; 2],
}
impl Line {
    fn clear(&mut self, many: usize) {
        let [one, other] = &mut self.levels;
        for line in [&mut self.long, one, other] {
            line.clear();
            line.resize(many + 16, 0);
        }
    }
}
/// What they lie between: what is above each column, and to the left of each line, of luma and of
/// chroma.
#[derive(Default)]
pub(super) struct Sides {
    above: [Line; 2],
    left: [Line; 2],
}
/// A transform, or many of one size that have no edges between them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Outline {
    /// It is of chroma.
    pub chroma: bool,
    /// Where it lies in the row of superblocks, and its size, in units.
    pub at: [usize; 2],
    pub size: [usize; 2],
    /// How long one is, across and down, in units.
    pub tx: [usize; 2],
    /// Its left edge and its upper one are smoothed.
    pub edges: [bool; 2],
    /// Upright ones of luma, level ones, and those of either chroma plane.
    pub levels: [u8; 4],
}
/// How many units of a plane there are in a line, and with those that blocks may lie in beyond it.
/// `wide`: samples of luma.
fn units(wide: usize, c: usize, halved: u32) -> (usize, usize) {
    let wide = wide.div_ceil(4 << if c > 0 { halved } else { 0 });
    (wide, wide + 32)
}
impl Sides {
    /// Makes ready for a picture.
    pub fn begin(&mut self, wide: usize, halved: u32) {
        for (c, above) in self.above.iter_mut().enumerate() {
            above.clear(units(wide, c, halved).1);
        }
    }
    /// And for a row of superblocks.
    pub fn row(&mut self) {
        self.left.iter_mut().for_each(|left| left.clear(DEEP));
    }
}
impl Edges {
    /// Makes ready for a row of superblocks of so many lines of units of luma. `wide`: samples of luma to
    /// a line of the picture.
    pub fn begin(&mut self, wide: usize, halved: u32, lines: usize) {
        for c in 0..2 {
            (self.wide[c], self.stride[c]) = units(wide, c, halved);
        }
        for (c, kinds) in self.kinds.iter_mut().enumerate() {
            for (kinds, high) in kinds.iter_mut().zip([DEEP, lines]) {
                kinds.clear();
                kinds.resize(self.stride[usize::from(c > 0)] * high, 0);
            }
        }
    }
    /// Adds the edges of a transform (7.14.2).
    pub fn add(&mut self, sides: &mut Sides, of: &Outline) {
        let ([x, y], [wide, high], c) = (of.at, of.size, usize::from(of.chroma));
        let most = if of.chroma { 1 } else { 2 };
        let [luma, one, other] = &mut self.kinds;
        // Its left edge, and then its upper one.
        for (way, line, first, many, at) in [
            (0, &mut sides.left[c], y, high, x * DEEP + y),
            (1, &mut sides.above[c], x, wide, y * self.stride[c] + x),
        ] {
            let long = (of.tx[way].ilog2() as u8).min(most) << 6;
            let smoothed = of.edges[way];
            let Line {
                long: longs,
                levels: [first_levels, others],
            } = line;
            let longs = &mut longs[first..];
            let edge = |kinds: &mut [Kind], levels: &mut [u8], level: u8| {
                between(kinds, longs, levels, many, (long, level), smoothed);
            };
            if c == 0 {
                edge(
                    &mut luma[way][at..],
                    &mut first_levels[first..],
                    of.levels[way],
                );
            } else {
                edge(
                    &mut one[way][at..],
                    &mut first_levels[first..],
                    of.levels[2],
                );
                edge(&mut other[way][at..], &mut others[first..], of.levels[3]);
            }
            for i in (0..many).step_by(16) {
                let longs = longs[i..].first_chunk_mut().expect("room");
                let old = U8x16::of(*longs);
                *longs = first_of(many - i).choose(U8x16::all(long), old).get();
            }
        }
    }
}
/// All ones for so many of sixteen, zeros for the others.
#[inline(always)]
fn first_of(many: usize) -> U8x16 {
    const FIRST: [[u8; 16]; 17] = {
        let (mut all, mut i) = ([[0; 16]; 17], 0);
        while i < 17 * 16 {
            all[i / 16][i % 16] = if i % 16 < i / 16 { 255 } else { 0 };
            i += 1;
        }
        all
    };
    U8x16::of(FIRST[many.min(16)])
}
/// Notes what is to be done with an edge of so many units, if it is `smoothed`: `longs` and `levels` are
/// those of the units before it, `own` those of the units behind it, whose level takes the other's
/// place.
#[inline(always)]
fn between(
    kinds: &mut [Kind],
    longs: &[u8],
    levels: &mut [u8],
    many: usize,
    (long, level): (u8, u8),
    smoothed: bool,
) {
    for i in (0..many).step_by(16) {
        let which = first_of(many - i);
        let levels = levels[i..].first_chunk_mut().expect("room");
        let before = U8x16::of(*levels);
        if smoothed {
            // The level is that of this side, or, if there is none, of the other one; and where there
            // is none at all, nothing is to be done.
            let longs = U8x16::of(*longs[i..].first_chunk().expect("room"));
            let long = longs.min_8(U8x16::all(long));
            let new = match level {
                0 => before.add_8(long).and_not(before.up_to(U8x16::all(0))),
                level => long.add_8(U8x16::all(level)),
            };
            let kinds = kinds[i..].first_chunk_mut().expect("room");
            *kinds = which.choose(new, U8x16::of(*kinds)).get();
        }
        *levels = which.choose(U8x16::all(level), before).get();
    }
}

/// How strongly edges are smoothed, by level.
pub(super) struct Smooth {
    /// How far neighbours may differ for an edge to be one of coding: next to each other, and across
    /// the edge; and from where on they are rough. (Of level 0 none may: then nothing changes.)
    limits: [[u8; 64]; 3],
    depth: u32,
}
impl Smooth {
    pub fn new(sharpness: u8, depth: u32) -> Self {
        let less = match sharpness {
            0 => 0,
            1..=4 => 1,
            _ => 2,
        };
        let mut limits = [[0; 64]; 3];
        for level in 1..64 {
            let mut limit = level >> less;
            if sharpness > 0 {
                limit = limit.min(9 - sharpness);
            }
            let limit = limit.max(1);
            let at = usize::from(level);
            limits[0][at] = limit;
            limits[1][at] = 2 * (level + 2) + limit;
            limits[2][at] = level >> 4;
        }
        Self { limits, depth }
    }
    /// Smooths plane `c` of a row of superblocks. `lines`: from its first line on, which lies `first`
    /// samples in, for the lines above it change, too; `high`: how many lines of units there are.
    pub fn row<S: Smoothed>(
        &self,
        edges: &Edges,
        c: usize,
        lines: &mut [S],
        first: usize,
        stride: usize,
        high: usize,
    ) {
        let of = usize::from(c > 0);
        let (wide, units) = (edges.wide[of], edges.stride[of]);
        let [upright, level] = &edges.kinds[c];
        let (kinds, size) = (&level[..units * high], [wide, units]);
        if c == 0 {
            widest(
                #[inline(always)]
                || self.upright::<S, false>(upright, [wide, high], &mut lines[first..], stride),
            );
            widest(
                #[inline(always)]
                || self.level::<S, false>(kinds, size, lines, first, stride),
            );
        } else {
            widest(
                #[inline(always)]
                || self.upright::<S, true>(upright, [wide, high], &mut lines[first..], stride),
            );
            widest(
                #[inline(always)]
                || self.level::<S, true>(kinds, size, lines, first, stride),
            );
        }
    }
    /// Four lines of units at a time, from left to right.
    #[inline(always)]
    fn upright<S: Smoothed, const CHROMA: bool>(
        &self,
        kinds: &[Kind],
        [wide, high]: [usize; 2],
        lines: &mut [S],
        stride: usize,
    ) {
        for (y, lines) in (0..high).step_by(4).zip(lines.chunks_mut(16 * stride)) {
            // (No unit below the last one counts.)
            let some = u32::MAX >> (8 * (4 - (high - y).min(4)));
            let columns = kinds.chunks_exact(DEEP).take(wide);
            for (x, column) in columns.enumerate() {
                let four = column[y..].first_chunk().expect("four units");
                let four = u32::from_le_bytes(*four) & some;
                if four == 0 {
                    continue;
                }
                let kinds = four.to_le_bytes();
                let reach = kinds.iter().fold(0, |all, kind| all.max(kind >> 6));
                if reach == 2 && !CHROMA {
                    self.columns::<S, 7, 16, false>(lines, x * 4 - 8, stride, kinds);
                } else {
                    self.columns::<S, 4, 8, CHROMA>(lines, x * 4 - 4, stride, kinds);
                }
            }
        }
    }
    /// The edge in the middle of `W` columns from `x` on, by `K` of them on either side.
    #[inline(always)]
    fn columns<S: Smoothed, const K: usize, const W: usize, const CHROMA: bool>(
        &self,
        lines: &mut [S],
        x: usize,
        stride: usize,
        kinds: [Kind; 4],
    ) {
        let rows = RowsMut::<S, W>::new(&mut lines[x..], stride, 16).some::<16>();
        let mut rows: [&mut [S; W]; 16] = rows.expect("as many");
        let mut eights = [[S::Row::none(); 8]; 2];
        for (i, eight) in eights[..W / 8].iter_mut().enumerate() {
            *eight = S::columns(std::array::from_fn(|y| {
                *rows[y][i * 8..].first_chunk().expect("eight")
            }));
        }
        let all = |i: usize| eights[(i / 8) & 1][i % 8];
        let mut p: [S::Row; K] = std::array::from_fn(|i| all(W / 2 - 1 - i));
        let mut q: [S::Row; K] = std::array::from_fn(|i| all(W / 2 + i));
        let changed = smooth::<S::Row, K, CHROMA>(&mut p, &mut q, kinds, self);
        if changed == 0 {
            return;
        }
        for i in 0..changed.min(K) {
            let (before, behind) = (W / 2 - 1 - i, W / 2 + i);
            eights[(before / 8) & 1][before % 8] = p[i];
            eights[(behind / 8) & 1][behind % 8] = q[i];
        }
        if W == 16 && changed <= 4 {
            // (Only the inner ones: four of either eight.)
            let [one, two] = eights;
            let inner = [
                one[4], one[5], one[6], one[7], two[0], two[1], two[2], two[3],
            ];
            for (row, new) in rows.iter_mut().zip(S::rows(inner)) {
                *row[4..].first_chunk_mut().expect("eight") = new;
            }
            return;
        }
        for (i, eight) in eights[..W / 8].iter().enumerate() {
            for (row, new) in rows.iter_mut().zip(S::rows(*eight)) {
                *row[i * 8..].first_chunk_mut().expect("eight") = new;
            }
        }
    }
    /// Four units side by side at a time, line by line.
    #[inline(always)]
    fn level<S: Smoothed, const CHROMA: bool>(
        &self,
        kinds: &[Kind],
        [wide, units]: [usize; 2],
        lines: &mut [S],
        first: usize,
        stride: usize,
    ) {
        for (y, kinds) in kinds.chunks_exact(units).enumerate() {
            let at = first + y * 4 * stride;
            // (Beyond the picture's side nothing is said.)
            let fours = kinds.as_chunks::<4>().0;
            for (x, four) in fours.iter().enumerate().take(wide.div_ceil(4)) {
                if *four == [0; 4] {
                    continue;
                }
                let mut four = *four;
                for (i, kind) in four.iter_mut().enumerate() {
                    *kind = if x * 4 + i < wide { *kind } else { 0 };
                }
                let at = at + x * 16;
                let reach = four.iter().fold(0, |all, kind| all.max(kind >> 6));
                if reach == 2 && !CHROMA {
                    self.lines::<S, 7, 14, false>(lines, at - 7 * stride, stride, four);
                } else if reach > 0 {
                    self.lines::<S, 4, 8, CHROMA>(lines, at - 4 * stride, stride, four);
                } else {
                    self.lines::<S, 2, 4, CHROMA>(lines, at - 2 * stride, stride, four);
                }
            }
        }
    }
    /// The edge in the middle of `H` lines, `K` on either side.
    #[inline(always)]
    fn lines<S: Smoothed, const K: usize, const H: usize, const CHROMA: bool>(
        &self,
        lines: &mut [S],
        at: usize,
        stride: usize,
        kinds: [Kind; 4],
    ) {
        let rows = RowsMut::<S, 16>::new(&mut lines[at..], stride, H).some::<H>();
        let rows: [&mut [S; 16]; H] = rows.expect("as many");
        let mut p: [S::Row; K] = std::array::from_fn(|i| S::row(rows[K - 1 - i]));
        let mut q: [S::Row; K] = std::array::from_fn(|i| S::row(rows[K + i]));
        let changed = smooth::<S::Row, K, CHROMA>(&mut p, &mut q, kinds, self);
        for i in 0..changed.min(K) {
            *rows[K - 1 - i] = S::out(p[i]);
            *rows[K + i] = S::out(q[i]);
        }
    }
}

/// Sixteen times the samples before an edge and behind it, the nearest first (7.14.6): four of each
/// kind. Says how many on either side are changed. (`K`: seven on either side where one of them
/// reaches over 14, four or two elsewhere.)
#[inline(always)]
fn smooth<R: Row, const K: usize, const CHROMA: bool>(
    p: &mut [R; K],
    q: &mut [R; K],
    kinds: [Kind; 4],
    with: &Smooth,
) -> usize {
    let depth = with.depth;
    let limit = |which: usize| {
        let limits = &with.limits[which];
        R::fours(kinds.map(|kind| limits[usize::from(kind & 63)]), depth)
    };
    let near = p[1].apart(p[0]).most(q[1].apart(q[0]));
    let mut far = near;
    // Where the wider filters may work.
    let mut wide = R::none();
    if K > 2 {
        wide = R::marks(kinds.map(|kind| kind >> 6 > 0));
        let mut outer = p[2].apart(p[1]).most(q[2].apart(q[1]));
        if !CHROMA {
            outer = outer.most(p[3].apart(p[2])).most(q[3].apart(q[2]));
        }
        far = far.most(outer.both(wide));
    }
    let step = p[0].apart(q[0]).step(p[1].apart(q[1]));
    let on = far.up_to(limit(0)).both(step.up_to(limit(1)));
    if !on.any() {
        return 0;
    }
    let one = R::fours([1; 4], depth);
    let like_the_first = |from: std::ops::Range<usize>, first: R| {
        let each = from.map(|i| p[i].apart(p[0]).most(q[i].apart(q[0])));
        each.fold(first, R::most).up_to(one)
    };
    let mut flat = R::none();
    if K > 2 {
        let last = if CHROMA { 3 } else { 4 };
        flat = like_the_first(2..last, near).both(on).both(wide);
    }
    let some_flat = K > 2 && flat.any();
    let mut flatter = R::none();
    if K == 7 && some_flat {
        let reach = R::marks(kinds.map(|kind| kind >> 6 == 2));
        flatter = like_the_first(4..7, R::none()).both(flat).both(reach);
    }
    let (p_old, q_old) = (*p, *q);
    if !some_flat || on.but(flat).any() {
        let rough = near.up_to(limit(2));
        [p[1], p[0], q[0], q[1]] = R::narrow([p[1], p[0], q[0], q[1]], on, on.but(rough), depth);
    }
    if !some_flat {
        return 2;
    }
    if CHROMA {
        if let (Some(p_old), Some(q_old)) = (p_old.first_chunk(), q_old.first_chunk()) {
            let made = R::wide_6(p_old, q_old);
            for i in 0..2 {
                p[i] = flat.choose(made[1 - i], p[i]);
                q[i] = flat.choose(made[2 + i], q[i]);
            }
        }
        return 2;
    }
    if let (Some(p_old), Some(q_old)) = (p_old.first_chunk(), q_old.first_chunk()) {
        let made = R::wide_8(p_old, q_old);
        for i in 0..3 {
            p[i] = flat.choose(made[2 - i], p[i]);
            q[i] = flat.choose(made[3 + i], q[i]);
        }
    }
    if !flatter.any() {
        return 3;
    }
    if let (Some(p_old), Some(q_old)) = (p_old.first_chunk(), q_old.first_chunk()) {
        let made = R::wide_14(p_old, q_old);
        for i in 0..6 {
            p[i] = flatter.choose(made[5 - i], p[i]);
            q[i] = flatter.choose(made[6 + i], q[i]);
        }
    }
    6
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// One line of samples across an edge as the standard smooths it (7.14.6).
    fn book(all: &mut [i32], at: usize, step: usize, kind: Kind, chroma: bool, with: &Smooth) {
        let level = usize::from(kind & 63);
        let depth = with.depth;
        let [limit, across, rough] =
            [0, 1, 2].map(|which| i32::from(with.limits[which][level]) << (depth - 8));
        let reach = kind >> 6;
        let old = all.to_vec();
        let q = |i: usize| old[at + i * step];
        let p = |i: usize| old[at - (i + 1) * step];
        let far = |a: i32, b: i32| (a - b).abs();
        let near = far(p(1), p(0)).max(far(q(1), q(0)));
        let mut most = near;
        if reach > 0 {
            most = most.max(far(p(2), p(1))).max(far(q(2), q(1)));
            if !chroma {
                most = most.max(far(p(3), p(2))).max(far(q(3), q(2)));
            }
        }
        if level == 0 || most > limit || 2 * far(p(0), q(0)) + far(p(1), q(1)) / 2 > across {
            return;
        }
        let one = 1 << (depth - 8);
        let flat = |range: std::ops::Range<usize>| {
            range.fold(0, |v, i| v.max(far(p(i), p(0))).max(far(q(i), q(0)))) <= one
        };
        // How many samples on either side are changed.
        let many = match (reach, chroma) {
            (0, _) => 0,
            (_, true) if flat(1..3) => 2,
            (_, true) => 0,
            _ if !flat(1..4) => 0,
            (2, _) if flat(4..7) => 6,
            _ => 3,
        };
        if many == 0 {
            let half = 128 << (depth - 8);
            let cut = |v: i32| v.clamp(-half, half - 1);
            let [p1, p0, q0, q1] = [p(1), p(0), q(0), q(1)].map(|v| v - half);
            let is_rough = near > rough;
            let by = if is_rough { cut(p1 - q1) } else { 0 };
            let by = cut(by + 3 * (q0 - p0));
            let (ahead, back) = (cut(by + 4) >> 3, cut(by + 3) >> 3);
            all[at] = cut(q0 - ahead) + half;
            all[at - step] = cut(p0 + back) + half;
            if !is_rough {
                let outer = (ahead + 1) >> 1;
                all[at + step] = cut(q1 - outer) + half;
                all[at - 2 * step] = cut(p1 + outer) + half;
            }
            return;
        }
        let n = many;
        let twice = if many == 3 { 0 } else { 1 };
        let down = if many == 6 { 4 } else { 3 };
        let sample = |i: i32| {
            if i < 0 {
                p((-1 - i) as usize)
            } else {
                q(i as usize)
            }
        };
        for i in -n..n {
            let sum: i32 = (-n..=n)
                .map(|j| sample((i + j).clamp(-n - 1, n)) * if j.abs() <= twice { 2 } else { 1 })
                .sum();
            all[(at as isize + i as isize * step as isize) as usize] =
                (sum + (1 << down >> 1)) >> down;
        }
    }
    /// Planes of all kinds of edges, as the standard smooths them one line of samples after the other.
    fn check<S: Smoothed>(depth: u32) {
        let mut rng = Rng(41);
        for round in 0..160 {
            let chroma = round % 2 == 1;
            let c = usize::from(chroma);
            let (wide, high) = (4 * (5 + rng.below(20)), 5 + rng.below(4));
            let mut edges = Edges::default();
            edges.begin(wide << c, c as u32, 16);
            let units = edges.stride[c];
            // Edges as transforms have them: no wide one next to a near one.
            for way in 0..2 {
                for along in 0..if way == 0 { high } else { wide / 4 } {
                    let mut across = 0;
                    let all = if way == 0 { wide / 4 } else { high };
                    let mut before = 0;
                    while across < all {
                        let long = [1, 2, 4, 4][rng.below(4)].min(all - across);
                        let reach =
                            (long.ilog2() as u8)
                                .min(before)
                                .min(if chroma { 1 } else { 2 });
                        if across > 0 && rng.below(5) > 0 {
                            let level = [0, 1, 20, 40, 63][rng.below(5)];
                            let kind = if level == 0 { 0 } else { level | reach << 6 };
                            let (x, y) = if way == 0 {
                                (across, along)
                            } else {
                                (along, across)
                            };
                            edges.kinds[c][way][if way == 0 {
                                x * DEEP + y
                            } else {
                                y * units + x
                            }] = kind;
                        }
                        before = long.ilog2() as u8;
                        across += long;
                    }
                }
            }
            let stride = wide.next_multiple_of(16) + 16;
            let first = 8 * stride;
            let rough = [1, 3, 12, 60][rng.below(4)] << (depth - 8);
            let mut v = 100 << (depth - 8);
            let all: Vec<S> = (0..stride * (8 + high.next_multiple_of(4) * 4 + 8))
                .map(|_| {
                    v += rng.below(2 * rough + 1) as i32 - rough as i32;
                    v = v.clamp(0, (1 << depth) - 1);
                    S::of(if rng.below(30) == 0 {
                        rng.below(1 << depth) as i32
                    } else {
                        v
                    })
                })
                .collect();
            let with = Smooth::new(rng.below(8) as u8, depth);
            let mut right: Vec<i32> = all.iter().map(|v| v.get()).collect();
            for way in 0..2 {
                let (across, along) = if way == 0 { (1, stride) } else { (stride, 1) };
                for y in 0..high {
                    for x in 0..wide / 4 {
                        let kind = edges.kinds[c][way][if way == 0 {
                            x * DEEP + y
                        } else {
                            y * units + x
                        }];
                        let at = first + y * 4 * stride + x * 4;
                        for i in 0..if kind == 0 { 0 } else { 4 } {
                            book(&mut right, at + i * along, across, kind, chroma, &with);
                        }
                    }
                }
            }
            let mut own = all.clone();
            with.row(&edges, c, &mut own, first, stride, high);
            for y in 0..8 + high * 4 {
                for x in 0..wide {
                    let at = y * stride + x;
                    assert_eq!(
                        own[at].get(),
                        right[at],
                        "round {round} at {x}, {y} of {depth}"
                    );
                }
            }
        }
    }
    #[test]
    fn edges_are_smoothed_as_the_book_says() {
        check::<u8>(8);
        check::<u16>(10);
        check::<u16>(12);
    }
}
