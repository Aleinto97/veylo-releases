//! The filter that smooths the edges of blocks (8.7.2), a row of coding tree blocks at a time: first
//! the upright ones, then those between lines.

use super::super::bands::Sample;
use super::super::lanes::{turned, I16x8};
use super::motion::Motion;
use super::picture::{Kind, Maker, Slice};
use super::tables::{chroma_qp, BETA, TC};
use super::tree::mark;
use crate::bitstream::hevc::{Pps, SliceSegmentHeader, Sps};

/// How a slice wants its edges.
#[derive(Clone, Copy, Debug)]
pub(super) struct Smooth {
    /// Not at all.
    pub off: bool,
    /// What is added to the quantisers that say how much.
    beta: i32,
    tc: i32,
    /// And to that of either plane of chroma.
    chroma: [i32; 2],
    /// Chroma has half the lines and columns, and so a scale of its own.
    halved: bool,
}
impl Smooth {
    pub fn new(header: &SliceSegmentHeader, pps: &Pps, sps: &Sps) -> Self {
        Self {
            off: header.slice_deblocking_filter_disabled_flag,
            // (A stream that is right has no others; a damaged one may have any.)
            beta: header.slice_beta_offset_div2.clamp(-6, 6) * 2,
            tc: header.slice_tc_offset_div2.clamp(-6, 6) * 2,
            chroma: [pps.pps_cb_qp_offset, pps.pps_cr_qp_offset],
            halved: sps.chroma_array_type() == 1,
        }
    }
    /// How flat a stretch of an edge of luma must be, and how far its samples may be moved.
    #[inline(always)]
    fn luma(&self, qp: i32, strength: i32, depth: u32) -> (i32, i32) {
        let beta = BETA[(qp + self.beta).clamp(0, 51) as usize];
        let tc = TC[(qp + 2 * (strength - 1) + self.tc).clamp(0, 53) as usize];
        (
            i32::from(beta) << (depth - 8),
            i32::from(tc) << (depth - 8),
        )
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

/// Whether two blocks move so differently that their edge shows.
fn apart(p: &Motion, q: &Motion) -> bool {
    if p == q {
        return false;
    }
    let far = |a: [i16; 2], b: [i16; 2]| {
        let by = |i: usize| (i32::from(a[i]) - i32::from(b[i])).abs() >= 4;
        by(0) | by(1)
    };
    let two = |m: &Motion| m.refs[0] >= 0 && m.refs[1] >= 0;
    match (two(p), two(q)) {
        (true, true) => {
            let straight = p.seats == q.seats && !far(p.far[0], q.far[0]) && !far(p.far[1], q.far[1]);
            let crossed = p.seats[0] == q.seats[1]
                && p.seats[1] == q.seats[0]
                && !far(p.far[0], q.far[1])
                && !far(p.far[1], q.far[0]);
            !straight && !crossed
        }
        (false, false) => {
            let [a, b] = [p, q].map(|m| usize::from(m.refs[0] < 0));
            p.seats[a] != q.seats[b] || far(p.far[a], q.far[b])
        }
        _ => true,
    }
}

/// What two stretches of an edge, of four samples each, are smoothed with.
#[derive(Clone, Copy, Debug, Default)]
struct Two {
    beta: [i32; 2],
    tc: [i32; 2],
    /// The samples before the edge are to stay as they are, and those behind it.
    keep: [bool; 2],
}
impl Two {
    fn nothing(&self) -> bool {
        self.beta == [0; 2] && self.tc == [0; 2]
    }
}

impl<K: Kind> Maker<'_, K> {
    /// The row at hand, and the lowest lines of the one above.
    pub fn smooth_row(&mut self) {
        let side = 1usize << self.ctb;
        let some = |maker: &Self| {
            let slices = &maker.plan.slices;
            slices.iter().any(|slice| !slice.smooth.off)
        };
        if !some(self) {
            return;
        }
        // (The last row of a picture may have fewer lines.)
        let lines = side.min(self.high as usize - self.y0 as usize);
        for upright in [true, false] {
            for x in 0..self.columns {
                let at = self.row * self.columns + x;
                let Some(slice) = self.slice_of(at).filter(|slice| !slice.smooth.off) else {
                    continue;
                };
                self.smooth_block(slice, x, lines, upright);
            }
        }
    }

    /// The edges of one kind of a coding tree block.
    fn smooth_block(&mut self, slice: &Slice<K>, x: usize, lines: usize, upright: bool) {
        let side = 1usize << self.ctb;
        let wide = side.min(self.wide as usize - (x << self.ctb));
        let (w4, first) = (self.w4, (x << self.ctb) >> 2);
        let any = match upright {
            true => mark::LEFT | mark::LEFT_PART,
            false => mark::TOP | mark::TOP_PART,
        };
        // An edge lies at every second block of 4 x 4 at most; two blocks of it at a time.
        let (across, down) = (wide / 4, lines / 4);
        for (i, k) in (0..down / 2).flat_map(|i| (0..across / 2).map(move |k| (i, k))) {
            let (y4, x4) = (i * 2, k * 2);
            let at = (y4 + 1) * w4 + first + x4;
            // The other block along the edge, and what lies before it.
            let (along, back) = if upright { (w4, 1) } else { (1, w4) };
            let marks = &self.own.marks;
            if (marks[at] | marks[at + along]) & any == 0 {
                continue;
            }
            let strengths = [at, at + along].map(|at| self.strength(at, at - back, any));
            if strengths == [0; 2] {
                continue;
            }
            self.smooth_two(slice, (first + x4, y4), strengths, upright);
        }
    }
    /// How strongly the edge before a block of 4 x 4 is smoothed: 0 not at all, 2 the most.
    #[inline(always)]
    fn strength(&self, q: usize, p: usize, any: u8) -> i32 {
        let marks = &self.own.marks;
        let (edge, both) = (marks[q] & any, marks[q] | marks[p]);
        if edge == 0 {
            0
        } else if both & mark::STILL != 0 {
            2
        } else if edge & (mark::LEFT | mark::TOP) != 0 && both & mark::FILLED != 0 {
            1
        } else {
            i32::from(apart(&self.own.motion[p], &self.own.motion[q]))
        }
    }

    /// Two stretches of an edge, by the place of the first one in blocks of 4 x 4.
    fn smooth_two(
        &mut self,
        slice: &Slice<K>,
        (x4, y4): (usize, usize),
        strengths: [i32; 2],
        upright: bool,
    ) {
        // Both lie in one block of 8 x 8, on either side.
        let q = (y4 / 2 + 1) * self.w8 + x4 / 2;
        let p = q - if upright { 1 } else { self.w8 };
        let (p, q) = (self.own.units[p], self.own.units[q]);
        let qp = (i32::from(p.qp) + i32::from(q.qp) + 1) >> 1;
        let keep = [p.plain, q.plain];
        if keep == [true; 2] {
            return;
        }
        let mut two = Two {
            keep,
            ..Two::default()
        };
        for i in 0..2 {
            if strengths[i] > 0 {
                (two.beta[i], two.tc[i]) = slice.smooth.luma(qp, strengths[i], self.depth[0]);
            }
        }
        if !two.nothing() {
            let (top, small) = (self.top[0], self.depth[0] <= 10);
            let mut cut = self.cut(0, (x4 * 4, y4 * 4), upright);
            if small {
                cut.smooth(upright, |v| luma(v, &two, top));
            } else {
                cut.smooth(upright, |v| {
                    let mut wide = v.map(|line| line.get().map(i32::from));
                    let changed = luma_deep(&mut wide, &two, top);
                    *v = wide.map(|line| I16x8::of(line.map(|v| v as i16)));
                    changed
                });
            }
        }
        // Chroma only where a block is made from its own picture, and at every eighth sample.
        if self.planes == 1 || !strengths.contains(&2) {
            return;
        }
        let halved = self.halved;
        let place = if upright { x4 >> halved[0] } else { y4 >> halved[1] };
        if place & 1 != 0 {
            return;
        }
        for c in 1..3 {
            let tc = slice.smooth.chroma(qp, c - 1, self.depth[1]);
            if tc == 0 {
                continue;
            }
            let tcs = strengths.map(|strength| if strength == 2 { tc } else { 0 });
            let at = (x4 * 4 >> halved[0], y4 * 4 >> halved[1]);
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
            for (v, line) in turned(v).into_iter().zip(self.own[first..].chunks_mut(stride)) {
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
/// 8.7.2.5.7). Says whether anything changed. (Every place is worked out whether it is smoothed or
/// not.)
#[inline(always)]
fn luma(v: &mut [I16x8; 8], two: &Two, top: i32) -> bool {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = *v;
    let all = I16x8::all;
    // How much each place bends, on either side, how far it is from flat, and the step between.
    let bend = |a: I16x8, b: I16x8, c: I16x8| a.sub(b).add(c.sub(b)).abs();
    let bends = [bend(p2, p1, p0), bend(q2, q1, q0)].map(I16x8::get);
    let flat = p3.sub(p0).abs().add(q0.sub(q3).abs()).get();
    let step = p0.sub(q0).abs().get();
    // By stretch: how far a sample may be moved the weak way, and the strong one, and those beyond
    // the first on either side.
    let (mut weak, mut strong, mut sides) = ([0; 2], [0; 2], [[0; 2]; 2]);
    for s in 0..2 {
        let (a, b) = (s * 4, s * 4 + 3);
        let (beta, tc) = (two.beta[s] as i16, two.tc[s] as i16);
        let bend = [bends[0][a] + bends[0][b], bends[1][a] + bends[1][b]];
        if bend[0] + bend[1] >= beta {
            continue;
        }
        let is_flat = |i: usize| {
            (2 * (bends[0][i] + bends[1][i]) < beta >> 2)
                & (flat[i] < beta >> 3)
                & (step[i] < (5 * tc + 1) >> 1)
        };
        if is_flat(a) & is_flat(b) {
            strong[s] = 2 * tc;
        } else {
            weak[s] = tc;
            for side in 0..2 {
                if bend[side] < (beta + (beta >> 1)) >> 3 {
                    sides[side][s] = tc >> 1;
                }
            }
        }
    }
    let (nothing, top) = (all(0), all(top as i16));
    // A number for each stretch, for all of its places.
    let both = |of: [i16; 2]| all(of[0]).mix_low_4(all(of[1]));
    if weak != [0; 2] {
        let tc = both(weak);
        let by = q0.sub(p0).mul(all(9)).sub(q1.sub(p1).mul(all(3)));
        let by = by.add(all(8)).down::<4>();
        let on = by.abs().less(tc.mul(all(10)));
        let by = by.within(tc.neg(), tc).and(on);
        let next = |far: I16x8, near: I16x8, it: I16x8, by: I16x8, side: [i16; 2]| {
            let most = both(side).and(on);
            let mean = far.add(near).add(all(1)).down::<1>();
            let by = mean.sub(it).add(by).down::<1>().within(most.neg(), most);
            it.add(by).within(nothing, top)
        };
        v[2] = next(p2, p0, p1, by, sides[0]);
        v[3] = p0.add(by).within(nothing, top);
        v[4] = q0.sub(by).within(nothing, top);
        v[5] = next(q2, q0, q1, by.neg(), sides[1]);
    } else if strong == [0; 2] {
        return false;
    }
    if strong != [0; 2] {
        let tc = both(strong);
        let on = nothing.less(tc);
        let near = |new: I16x8, old: I16x8| new.within(old.sub(tc), old.add(tc));
        let middle = p0.add(q0);
        let (p, q) = (middle.add(p1), middle.add(q1));
        let twice = |v: I16x8| v.add(v);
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
            *v = on.choose(near(made, old), *v);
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
fn luma_deep(v: &mut [[i32; 8]; 8], two: &Two, top: i32) -> bool {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = *v;
    // How much each place bends, on either side.
    let bend = |a: &[i32; 8], b: &[i32; 8], c: &[i32; 8], i: usize| {
        i32::from((a[i] - 2 * b[i] + c[i]).abs())
    };
    let step = |a: &[i32; 8], b: &[i32; 8], i: usize| i32::from((a[i] - b[i]).abs());
    // By place: how far it may be moved at all, by the weak way and by the strong one, and
    // the samples beyond the first on either side.
    let mut weak = [0i32; 8];
    let mut strong = [0i32; 8];
    let mut sides = [[0i32; 8]; 2];
    for s in 0..2 {
        let (a, b) = (s * 4, s * 4 + 3);
        let (beta, tc) = (two.beta[s], two.tc[s]);
        let [pa, pb] = [a, b].map(|i| bend(&p2, &p1, &p0, i));
        let [qa, qb] = [a, b].map(|i| bend(&q2, &q1, &q0, i));
        if pa + pb + qa + qb >= beta {
            continue;
        }
        let flat = |i: usize, bend: i32| {
            2 * bend < beta >> 2
                && step(&p3, &p0, i) + step(&q0, &q3, i) < beta >> 3
                && step(&p0, &q0, i) < (5 * tc + 1) >> 1
        };
        if flat(a, pa + qa) && flat(b, pb + qb) {
            strong[a..=b].fill(2 * tc as i32);
        } else {
            weak[a..=b].fill(tc as i32);
            for (side, bend) in [pa + pb, qa + qb].into_iter().enumerate() {
                if bend < (beta + (beta >> 1)) >> 3 {
                    sides[side][a..=b].fill(tc as i32 >> 1);
                }
            }
        }
    }
    let top = top as i32;
    if weak != [0; 8] {
        for i in 0..8 {
            let (p2, p1, p0) = (p2[i], p1[i], p0[i]);
            let (q0, q1, q2) = (q0[i], q1[i], q2[i]);
            let tc = weak[i];
            let by = (9 * (q0 - p0) - 3 * (q1 - p1) + 8) >> 4;
            let on = by.abs() < tc * 10;
            let by = if on { by.max(-tc).min(tc) } else { 0 };
            let one = if on { sides[0][i] } else { 0 };
            let other = if on { sides[1][i] } else { 0 };
            let p = ((((p2 + p0 + 1) >> 1) - p1 + by) >> 1).max(-one).min(one);
            let q = ((((q2 + q0 + 1) >> 1) - q1 - by) >> 1).max(-other).min(other);
            v[2][i] = (p1 + p).max(0).min(top);
            v[3][i] = (p0 + by).max(0).min(top);
            v[4][i] = (q0 - by).max(0).min(top);
            v[5][i] = (q1 + q).max(0).min(top);
        }
    } else if strong == [0; 8] {
        return false;
    }
    if strong != [0; 8] {
        let old = *v;
        for i in 0..8 {
            let (p3, p2, p1, p0) = (p3[i], p2[i], p1[i], p0[i]);
            let (q0, q1, q2, q3) = (q0[i], q1[i], q2[i], q3[i]);
            let tc = strong[i];
            let near = |new: i32, old: i32| new.max(old - tc).min(old + tc);
            let keep = |line: usize, new: i32| if tc == 0 { old[line][i] } else { new };
            let sum = p1 + p0 + q0 + q1;
            v[1][i] = keep(1, near((2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3, p2));
            v[2][i] = keep(2, near((p2 + p1 + p0 + q0 + 2) >> 2, p1));
            v[3][i] = keep(3, near((p2 + sum + p1 + p0 + q0 + 4) >> 3, p0));
            v[4][i] = keep(4, near((q2 + sum + p0 + q0 + q1 + 4) >> 3, q0));
            v[5][i] = keep(5, near((p0 + q0 + q1 + q2 + 2) >> 2, q1));
            v[6][i] = keep(6, near((p0 + q0 + q1 + 3 * q2 + 2 * q3 + 4) >> 3, q2));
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
