//! The filter that smooths the edges of blocks (8.7.2), a row of coding tree blocks at a time: first
//! the upright ones, then those between lines.

use super::super::bands::Sample;
use super::super::lanes::{turned, I16x8};
use super::picture::{Kind, Maker, Slice};
use super::tables::{chroma_qp, BETA, TC};
use super::tree::mark;
use crate::bitstream::hevc::{Pps, SliceSegmentHeader, Sps};

/// How a slice wants its edges.
#[derive(Clone, Debug)]
pub(super) struct Smooth {
    /// Not at all.
    pub off: bool,
    /// For each quantiser, from [`LOWEST`] on: how flat a stretch of an edge of luma must be, and how
    /// far its samples may be moved where its strength is 0, 1 and 2.
    luma: Box<[[i32; 4]]>,
    /// What is added to the quantiser that says how far samples of chroma may be moved.
    tc: i32,
    /// And to that of either plane.
    chroma: [i32; 2],
    /// Chroma has half the lines and columns, and so a scale of its own.
    halved: bool,
}
/// The lowest quantiser there is, with 16 bits to a sample.
const LOWEST: i32 = -48;
impl Smooth {
    pub fn new(header: &SliceSegmentHeader, pps: &Pps, sps: &Sps) -> Self {
        // (A stream that is right has no others; a damaged one may have any.)
        let beta = header.slice_beta_offset_div2.clamp(-6, 6) * 2;
        let tc = header.slice_tc_offset_div2.clamp(-6, 6) * 2;
        let deeper = sps.bit_depth_luma() - 8;
        let row = |qp: i32| {
            let tc = |more: i32| i32::from(TC[(qp + more + tc).clamp(0, 53) as usize]) << deeper;
            let beta = BETA[(qp + beta).clamp(0, 51) as usize];
            [i32::from(beta) << deeper, 0, tc(0), tc(2)]
        };
        Self {
            off: header.slice_deblocking_filter_disabled_flag,
            luma: (LOWEST..=51).map(row).collect(),
            tc,
            chroma: [pps.pps_cb_qp_offset, pps.pps_cr_qp_offset],
            halved: sps.chroma_array_type() == 1,
        }
    }
    #[inline(always)]
    fn luma(&self, qp: i32) -> &[i32; 4] {
        &self.luma[(qp - LOWEST).clamp(0, 51 - LOWEST) as usize]
    }
    fn chroma(&self, qp: i32, plane: usize, depth: u32) -> i32 {
        let qp = qp + self.chroma[plane];
        let qp = if self.halved {
            chroma_qp(qp)
        } else {
            qp.min(51)
        };
        let tc = TC[(qp + 2 + self.tc).clamp(0, 53) as usize];
        i32::from(tc) << (depth - 8)
    }
}

/// Where blocks of a row begin whose edges may have to be smoothed: a bit for each 4 samples along
/// an edge, first for the edges of transforms, then for those of parts taken from elsewhere.
#[derive(Default)]
pub(super) struct Edges {
    /// The upright ones, by column of 8 samples: the bits go down the row.
    pub upright: Vec<[u16; 2]>,
    /// Those between lines, by line of 8 samples and coding tree block: the bits go across it.
    pub level: Vec<[u16; 2]>,
}
impl Edges {
    /// None yet in a row of so many coding tree blocks of `2^ctb` samples.
    pub fn clear(&mut self, columns: usize, ctb: u32) {
        for edges in [&mut self.upright, &mut self.level] {
            edges.clear();
            edges.resize(columns << (ctb - 3), [0; 2]);
        }
    }
    /// None in one of the blocks.
    pub fn clear_block(&mut self, column: usize, columns: usize, ctb: u32) {
        for i in 0..1 << (ctb - 3) {
            self.upright[(column << (ctb - 3)) + i] = [0; 2];
            self.level[i * columns + column] = [0; 2];
        }
    }
}

/// How an edge of eight samples is smoothed, which are two stretches.
#[derive(Clone, Copy, Debug)]
struct Two {
    /// How flat it must be for that, and how far a sample of either stretch may be moved.
    beta: i32,
    tc: [i32; 2],
    /// The samples before the edge are to stay as they are, and those behind it.
    keep: [bool; 2],
}

impl<K: Kind> Maker<'_, K> {
    /// The row at hand, and the lowest lines of the one above.
    pub fn smooth_row(&mut self) {
        let some = |maker: &Self| {
            let slices = &maker.plan.slices;
            slices.iter().any(|slice| !slice.smooth.off)
        };
        if !some(self) {
            return;
        }
        for upright in [true, false] {
            for x in 0..self.columns {
                let at = self.row * self.columns + x;
                let Some(slice) = self.slice_of(at).filter(|slice| !slice.smooth.off) else {
                    continue;
                };
                self.smooth_block(slice, x, upright);
            }
        }
    }

    /// The edges of one kind of a coding tree block.
    fn smooth_block(&mut self, slice: &Slice<K>, x: usize, upright: bool) {
        let eights = 1usize << (self.ctb - 3);
        let x4 = x * eights * 2;
        // The other block along an edge, and what lies before it.
        let (along, back) = if upright { (self.w4, 1) } else { (1, self.w4) };
        for i in 0..eights {
            let edges = &self.own.edges;
            let [transforms, parts] = match upright {
                true => edges.upright[x * eights + i],
                false => edges.level[i * self.columns + x],
            };
            // Two stretches at a time, which lie in one block of 8 x 8 on either side.
            let mut left = transforms | parts;
            while left != 0 {
                let first = left.trailing_zeros() & !1;
                let of = |edges: u16| [edges >> first & 1 != 0, edges >> first & 2 != 0];
                let (some, transforms) = (of(left), of(transforms));
                left &= !(3 << first);
                let at = match upright {
                    true => (x4 + 2 * i, first as usize),
                    false => (x4 + first as usize, 2 * i),
                };
                let q = (at.1 + 1) * self.w4 + at.0;
                let strengths = [0, 1].map(|i| match some[i] {
                    true => self.strength(q + i * along, back, transforms[i]),
                    false => 0,
                });
                if strengths != [0; 2] {
                    self.smooth_two(slice, at, strengths, upright);
                }
            }
        }
    }
    /// How strongly the edge before a block of 4 x 4 is smoothed: 0 not at all, 2 the most.
    #[inline(always)]
    fn strength(&self, q: usize, back: usize, transform: bool) -> usize {
        let p = q - back;
        let both = self.own.marks[q] | self.own.marks[p];
        if both & mark::STILL != 0 {
            2
        } else if transform & (both & mark::FILLED != 0) {
            1
        } else {
            usize::from(self.own.moves.apart(p, q))
        }
    }

    /// Two stretches of an edge, by the place of the first one in blocks of 4 x 4.
    fn smooth_two(
        &mut self,
        slice: &Slice<K>,
        (x4, y4): (usize, usize),
        strengths: [usize; 2],
        upright: bool,
    ) {
        let q = (y4 / 2 + 1) * self.w8 + x4 / 2;
        let p = q - if upright { 1 } else { self.w8 };
        let (p, q) = (self.own.units[p], self.own.units[q]);
        let qp = (i32::from(p.qp) + i32::from(q.qp) + 1) >> 1;
        let keep = [p.plain, q.plain];
        if keep == [true; 2] {
            return;
        }
        let row = slice.smooth.luma(qp);
        let two = Two {
            beta: row[0],
            tc: strengths.map(|strength| row[1 + strength]),
            keep,
        };
        if two.tc != [0; 2] {
            let (top, small) = (self.top[0], self.depth[0] <= 10);
            let mut cut = self.cut(0, (x4 * 4, y4 * 4), upright);
            if small {
                cut.smooth(upright, |v| luma(v, &two, top));
            } else {
                cut.smooth(upright, |v| luma_deep(v, &two, top));
            }
        }
        // Chroma only where a block is made from its own picture, and at every eighth sample.
        if self.planes == 1 || !strengths.contains(&2) {
            return;
        }
        let halved = self.halved;
        let place = if upright {
            x4 >> halved[0]
        } else {
            y4 >> halved[1]
        };
        if place & 1 != 0 {
            return;
        }
        for c in 1..3 {
            let tc = slice.smooth.chroma(qp, c - 1, self.depth[1]);
            if tc == 0 {
                continue;
            }
            let tcs = strengths.map(|strength| if strength == 2 { tc } else { 0 });
            let at = ((x4 * 4) >> halved[0], (y4 * 4) >> halved[1]);
            let top = self.top[1];
            let mut cut = self.cut(c, at, upright);
            // (Half as long where chroma has half the samples along the edge.)
            if halved[usize::from(upright)] == 1 {
                cut.smooth_chroma::<4>(top, upright, tcs, keep);
            } else {
                cut.smooth_chroma::<8>(top, upright, tcs, keep);
            }
        }
    }
    /// The place of a sample of the row at hand, by its column and line there.
    fn cut(&mut self, c: usize, (x, line): (usize, usize), upright: bool) -> Cut<'_, K::S> {
        let stride = self.stride[c];
        let own = &mut *self.own;
        // Lines above the first one of the row are the last ones of the row before.
        let over = !upright && line == 0;
        let high = (1usize << self.ctb) >> if c == 0 { 0 } else { self.halved[1] };
        Cut {
            stride,
            at: (line + 1) * stride + x,
            over: over.then_some((high + 1) * stride + x),
            own: &mut own.now[c],
            before: &mut own.before[c],
        }
    }
}

/// Where an edge lies in a plane.
struct Cut<'a, S> {
    /// From one line to the next.
    stride: usize,
    /// The first sample behind the edge.
    at: usize,
    /// Where that would be in the row before, if the other side is there.
    over: Option<usize>,
    own: &'a mut [S],
    before: &'a mut [S],
}
impl<S: Sample> Cut<'_, S> {
    /// Smooths eight samples of an edge: `with` gets the lines from p3 to q3, and says whether it
    /// changed anything.
    #[inline(always)]
    fn smooth(&mut self, upright: bool, with: impl Fn(&mut [I16x8; 8]) -> bool) {
        let stride = self.stride;
        let mut v = [I16x8::all(0); 8];
        if upright {
            let first = self.at - 4;
            for (v, line) in v.iter_mut().zip(self.own[first..].chunks(stride)) {
                if let Some(line) = line.first_chunk() {
                    *v = S::lanes(line);
                }
            }
            v = turned(v);
            if !with(&mut v) {
                return;
            }
            for (v, line) in turned(v)
                .into_iter()
                .zip(self.own[first..].chunks_mut(stride))
            {
                if let Some(line) = line.first_chunk_mut() {
                    *line = S::of_lanes(v);
                }
            }
            return;
        }
        for (i, v) in v.iter_mut().enumerate() {
            let line = match (i.checked_sub(4), self.over) {
                (Some(i), _) => &self.own[self.at + i * stride..],
                (None, Some(over)) => &self.before[over - (4 - i) * stride..],
                (None, None) => &self.own[self.at - (4 - i) * stride..],
            };
            let Some(line) = line.first_chunk() else {
                return;
            };
            *v = S::lanes(line);
        }
        if !with(&mut v) {
            return;
        }
        for (i, v) in v.into_iter().enumerate().take(7).skip(1) {
            let line = match (i.checked_sub(4), self.over) {
                (Some(i), _) => &mut self.own[self.at + i * stride..],
                (None, Some(over)) => &mut self.before[over - (4 - i) * stride..],
                (None, None) => &mut self.own[self.at - (4 - i) * stride..],
            };
            if let Some(line) = line.first_chunk_mut() {
                *line = S::of_lanes(v);
            }
        }
    }
    /// The same for chroma, of which one sample on either side is changed.
    fn smooth_chroma<const N: usize>(
        &mut self,
        top: i32,
        upright: bool,
        tcs: [i32; 2],
        keep: [bool; 2],
    ) {
        let tc: [i32; N] = std::array::from_fn(|i| tcs[i / (N / 2)]);
        let change = |v: [[i32; N]; 4]| -> [[i32; N]; 2] {
            let [p1, p0, q0, q1] = v;
            let mut out = [p0, q0];
            for i in 0..N {
                let by = (((q0[i] - p0[i]) << 2) + p1[i] - q1[i] + 4) >> 3;
                let by = by.max(-tc[i]).min(tc[i]);
                out[0][i] = (p0[i] + by).max(0).min(top);
                out[1][i] = (q0[i] - by).max(0).min(top);
            }
            if keep[0] {
                out[0] = p0;
            }
            if keep[1] {
                out[1] = q0;
            }
            out
        };
        let stride = self.stride;
        if upright {
            let first = self.at - 2;
            let mut v = [[0i32; N]; 4];
            for (k, line) in self.own[first..].chunks(stride).take(N).enumerate() {
                for i in 0..4 {
                    v[i][k] = line[i].get();
                }
            }
            let out = change(v);
            for (k, line) in self.own[first..].chunks_mut(stride).take(N).enumerate() {
                line[1] = S::of(out[0][k]);
                line[2] = S::of(out[1][k]);
            }
            return;
        }
        let read = |plane: &[S], at: usize| -> [i32; N] {
            let line = plane[at..].first_chunk::<N>();
            line.map_or([0; N], |line| line.map(S::get))
        };
        let write = |plane: &mut [S], at: usize, v: [i32; N]| {
            if let Some(line) = plane[at..].first_chunk_mut::<N>() {
                *line = v.map(S::of);
            }
        };
        let (at, own) = (self.at, &mut *self.own);
        let (q0, q1) = (read(own, at), read(own, at + stride));
        let (above, over) = match self.over {
            Some(over) => (&mut *self.before, over),
            None => {
                let (p1, p0) = (read(own, at - 2 * stride), read(own, at - stride));
                let out = change([p1, p0, q0, q1]);
                write(own, at - stride, out[0]);
                write(own, at, out[1]);
                return;
            }
        };
        let (p1, p0) = (read(above, over - 2 * stride), read(above, over - stride));
        let out = change([p1, p0, q0, q1]);
        write(above, over - stride, out[0]);
        write(own, at, out[1]);
    }
}

/// `v`: the lines from p3 to q3, eight places of each, which are two stretches (8.7.2.5.3 and
/// 8.7.2.5.7). Says whether anything changed. (All eight are worked out at once, the weak way and
/// the strong one, and each takes what is for it.)
#[inline(always)]
fn luma(v: &mut [I16x8; 8], two: &Two, top: i32) -> bool {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = *v;
    let all = I16x8::all;
    let (nothing, top, beta) = (all(0), all(top as i16), two.beta as i16);
    let tc = all(two.tc[0] as i16).mix_low_4(all(two.tc[1] as i16));
    // How much each place bends, on either side. What a stretch is, its first and last place say.
    let bend = |a: I16x8, b: I16x8, c: I16x8| a.sub(b).add(c.sub(b)).abs();
    let bends = [bend(p2, p1, p0), bend(q2, q1, q0)];
    let sides = bends.map(|bend| bend.add(bend.turned_in_four()).first_of_four());
    let on = sides[0].add(sides[1]).less(all(beta)).and(nothing.less(tc));
    if !on.any() {
        return false;
    }
    // Flat on either side, and no more than a small step between: that is smoothed strongly.
    let twice = |v: I16x8| v.add(v);
    let flat = twice(bends[0].add(bends[1])).less(all(beta >> 2));
    let far = p3.sub(p0).abs().add(q0.sub(q3).abs());
    let flat = flat.and(far.less(all(beta >> 3)));
    let most = twice(twice(tc)).add(tc).add(all(1)).down::<1>();
    let flat = flat.and(p0.sub(q0).abs().less(most));
    let strong = flat.and(flat.turned_in_four()).first_of_four().and(on);

    let by = q0.sub(p0).mul(all(9)).sub(q1.sub(p1).mul(all(3)));
    let by = by.add(all(8)).down::<4>();
    let weak = strong.choose(nothing, by.abs().less(tc.mul(all(10))).and(on));
    if weak.any() {
        let by = by.within(tc.neg(), tc).and(weak);
        let next = |far: I16x8, near: I16x8, it: I16x8, by: I16x8, side: I16x8| {
            let on = side.less(all((beta + (beta >> 1)) >> 3)).and(weak);
            let most = tc.down::<1>().and(on);
            let mean = far.add(near).add(all(1)).down::<1>();
            let by = mean.sub(it).add(by).down::<1>().within(most.neg(), most);
            it.add(by).within(nothing, top)
        };
        v[2] = next(p2, p0, p1, by, sides[0]);
        v[3] = p0.add(by).within(nothing, top);
        v[4] = q0.sub(by).within(nothing, top);
        v[5] = next(q2, q0, q1, by.neg(), sides[1]);
    }
    if strong.any() {
        let most = twice(tc);
        let near = |new: I16x8, old: I16x8| new.within(old.sub(most), old.add(most));
        let middle = p0.add(q0);
        let (p, q) = (middle.add(p1), middle.add(q1));
        let sum = p.add(q1);
        // Three samples on either side, each from up to five around it.
        let made = [
            twice(p3.add(p2)).add(p2).add(p).add(all(4)).down::<3>(),
            p2.add(p).add(all(2)).down::<2>(),
            p2.add(sum).add(p).add(all(4)).down::<3>(),
            q2.add(sum).add(q).add(all(4)).down::<3>(),
            q2.add(q).add(all(2)).down::<2>(),
            twice(q3.add(q2)).add(q2).add(q).add(all(4)).down::<3>(),
        ];
        for ((v, made), old) in v[1..7].iter_mut().zip(made).zip([p2, p1, p0, q0, q1, q2]) {
            *v = strong.choose(near(made, old), *v);
        }
    }
    if two.keep[0] {
        (v[1], v[2], v[3]) = (p2, p1, p0);
    }
    if two.keep[1] {
        (v[4], v[5], v[6]) = (q0, q1, q2);
    }
    true
}

/// The same for samples of more than 10 bits, whose sums 16 bits do not hold.
#[inline(never)]
fn luma_deep(v: &mut [I16x8; 8], two: &Two, top: i32) -> bool {
    // (Samples of 16 bits have no sign.)
    let old = v.map(|line| line.get().map(|v| i32::from(v as u16)));
    let mut new = old;
    let mut changed = false;
    for s in 0..2 {
        let (a, b) = (s * 4, s * 4 + 3);
        let (beta, tc) = (two.beta, two.tc[s]);
        // How much a place bends, on either side.
        let bend = |[far, middle, near]: [usize; 3], i: usize| {
            (old[far][i] - 2 * old[middle][i] + old[near][i]).abs()
        };
        let bends = [a, b].map(|i| [bend([1, 2, 3], i), bend([6, 5, 4], i)]);
        let sides = [0, 1].map(|side| bends[0][side] + bends[1][side]);
        if sides[0] + sides[1] >= beta || tc == 0 {
            continue;
        }
        changed = true;
        let apart = |one: usize, other: usize, i: usize| (old[one][i] - old[other][i]).abs();
        let flat = |i: usize, bends: [i32; 2]| {
            2 * (bends[0] + bends[1]) < beta >> 2
                && apart(0, 3, i) + apart(4, 7, i) < beta >> 3
                && apart(3, 4, i) < (5 * tc + 1) >> 1
        };
        let strong = flat(a, bends[0]) && flat(b, bends[1]);
        let beyond = sides.map(|bend| bend < (beta + (beta >> 1)) >> 3);
        for i in a..=b {
            let [p3, p2, p1, p0, q0, q1, q2, q3] = old.map(|line| line[i]);
            if strong {
                let near = |new: i32, old: i32| new.clamp(old - 2 * tc, old + 2 * tc);
                let (p, q) = (p1 + p0 + q0, p0 + q0 + q1);
                new[1][i] = near((2 * p3 + 3 * p2 + p + 4) >> 3, p2);
                new[2][i] = near((p2 + p + 2) >> 2, p1);
                new[3][i] = near((p2 + 2 * p + q1 + 4) >> 3, p0);
                new[4][i] = near((q2 + 2 * q + p1 + 4) >> 3, q0);
                new[5][i] = near((q2 + q + 2) >> 2, q1);
                new[6][i] = near((2 * q3 + 3 * q2 + q + 4) >> 3, q2);
                continue;
            }
            let by = (9 * (q0 - p0) - 3 * (q1 - p1) + 8) >> 4;
            if by.abs() >= tc * 10 {
                continue;
            }
            let by = by.clamp(-tc, tc);
            let next = |far: i32, near: i32, it: i32, by: i32| {
                let by = (((far + near + 1) >> 1) - it + by) >> 1;
                (it + by.clamp(-(tc >> 1), tc >> 1)).clamp(0, top)
            };
            if beyond[0] {
                new[2][i] = next(p2, p0, p1, by);
            }
            new[3][i] = (p0 + by).clamp(0, top);
            new[4][i] = (q0 - by).clamp(0, top);
            if beyond[1] {
                new[5][i] = next(q2, q0, q1, -by);
            }
        }
    }
    if two.keep[0] {
        new[..4].copy_from_slice(&old[..4]);
    }
    if two.keep[1] {
        new[4..].copy_from_slice(&old[4..]);
    }
    *v = new.map(|line| I16x8::of(line.map(|v| v as i16)));
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Lines across an edge: often nearly flat on either side, as an edge that is smoothed is.
    fn edge(rng: &mut Rng, depth: u32) -> [[i32; 8]; 8] {
        let top = (1i32 << depth) - 1;
        let middle = rng.below(top as usize + 1) as i32;
        let rough = 1usize << rng.below(depth as usize - 3);
        let step = rng.below(4 * rough) as i32;
        std::array::from_fn(|line| {
            std::array::from_fn(|_| {
                let v = middle + rng.below(rough) as i32 + if line < 4 { 0 } else { step };
                v.min(top)
            })
        })
    }

    #[test]
    fn eight_lanes_smooth_an_edge_as_the_rule_says() {
        let mut rng = Rng(7);
        let mut changed = 0;
        for round in 0..20_000 {
            let depth = 8 + 2 * (round % 2);
            let mut one = edge(&mut rng, depth).map(|line| I16x8::of(line.map(|v| v as i16)));
            let mut other = one;
            let old = one.map(I16x8::get);
            let two = Two {
                beta: (rng.below(65) << (depth - 8)) as i32,
                tc: [0, 1]
                    .map(|_| rng.below(25) as i32)
                    .map(|v| v << (depth - 8)),
                keep: [rng.below(8) == 0, rng.below(8) == 0],
            };
            let top = (1 << depth) - 1;
            luma(&mut one, &two, top);
            luma_deep(&mut other, &two, top);
            assert_eq!(
                one.map(I16x8::get),
                other.map(I16x8::get),
                "{two:?} {old:?}"
            );
            changed += u32::from(one.map(I16x8::get) != old);
        }
        assert!(changed > 5_000, "{changed}");
    }
    #[test]
    fn a_sample_of_sixteen_bits_has_no_sign() {
        let mut lines = [
            40_000u16, 40_000, 40_000, 40_000, 40_800, 40_800, 40_800, 40_800,
        ]
        .map(|v| I16x8::of([v as i16; 8]));
        let two = Two {
            beta: 64 << 8,
            tc: [24 << 8; 2],
            keep: [false; 2],
        };
        assert!(luma_deep(&mut lines, &two, 0xffff));
        let lines = lines.map(|line| line.get()[0] as u16);
        assert_eq!(
            lines,
            [40_000, 40_100, 40_200, 40_300, 40_500, 40_600, 40_700, 40_800]
        );
    }
}
