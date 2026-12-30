//! The filter that smooths the edges of blocks (8.7), a row of macroblocks at a time.

use super::super::bands::Sample;
use super::frame::{field_of, Band, Motion, Size};
use super::picture::{Maker, Mb};
use super::slice::chroma_qp;
use super::tables::{ALPHA, BETA, TC0};
use crate::bitstream::h264::{Pps, SliceHeader};
use crate::bitstream::h264_dpb::Part;

/// How a slice wants its edges.
#[derive(Clone, Copy, Debug)]
pub(super) struct Smooth {
    /// Not at all.
    off: bool,
    /// But not towards other slices.
    inside: bool,
    alpha: i32,
    beta: i32,
    /// What the quantisers of chroma come from.
    chroma: [[i8; 88]; 2],
}
impl Smooth {
    pub fn new(header: &SliceHeader, pps: &Pps) -> Self {
        let mut chroma = [[0; 88]; 2];
        for qp in -36..52 {
            let both = chroma_qp(pps, qp, 36);
            for c in 0..2 {
                chroma[c][(qp + 36) as usize] = both[c] as i8;
            }
        }
        Self {
            off: header.disable_deblocking_filter_idc == 1,
            inside: header.disable_deblocking_filter_idc == 2,
            // (A stream that is right has no others; a damaged one may have any.)
            alpha: header.slice_alpha_c0_offset_div2.clamp(-6, 6) * 2,
            beta: header.slice_beta_offset_div2.clamp(-6, 6) * 2,
            chroma,
        }
    }
    fn qp(&self, c: usize, qp: i8) -> i32 {
        match c {
            0 => i32::from(qp),
            _ => i32::from(self.chroma[c - 1][(i32::from(qp) + 36) as usize]),
        }
    }
    /// Whether the edge between a macroblock of this slice and another one is smoothed.
    fn reaches(&self, own: &Mb, other: &Mb) -> bool {
        !self.inside || own.slice == other.slice
    }
}

/// How strongly the four parts of an edge are smoothed: 0 not at all, 4 the most.
type Strength = [u8; 4];

/// A macroblock on one side of an edge.
#[derive(Clone, Copy)]
struct Side<'a> {
    mb: &'a Mb,
    motion: &'a Motion,
}
impl<'a> Side<'a> {
    fn and(self, q: Self, intra: u8, far: i32) -> Between<'a> {
        let moves = match self.mb.field == q.mb.field {
            true => Moves::Apart(far),
            false => Moves::Otherwise,
        };
        Between {
            p: self,
            q,
            intra,
            moves,
        }
    }
}
/// Two sides, and what counts between them (8.7.2.1).
#[derive(Clone, Copy)]
struct Between<'a> {
    p: Side<'a>,
    q: Side<'a>,
    /// The strength where either is an intra macroblock.
    intra: u8,
    moves: Moves,
}
/// Whether an edge shows because its sides move otherwise.
#[derive(Clone, Copy)]
enum Moves {
    /// They are of one piece.
    AsOne,
    /// By so much up or down (lines of a field are twice as far apart), or from another picture.
    Apart(i32),
    /// One is of a field and the other is not: that always shows.
    Otherwise,
}
impl Between<'_> {
    /// `blocks`: which ones lie on both sides of each part of the edge.
    #[inline(always)]
    fn strength(&self, blocks: impl Fn(usize) -> (usize, usize)) -> Strength {
        let (p, q) = (self.p, self.q);
        if p.mb.hard || q.mb.hard {
            return [self.intra; 4];
        }
        std::array::from_fn(|i| {
            let (of_p, of_q) = blocks(i);
            if (p.mb.filled >> of_p | q.mb.filled >> of_q) & 1 == 1 {
                2
            } else {
                u8::from(match self.moves {
                    Moves::AsOne => false,
                    Moves::Apart(most) => apart((p.motion, of_p), (q.motion, of_q), most),
                    Moves::Otherwise => true,
                })
            }
        })
    }
}

/// Whether two blocks move so differently that their edge shows.
fn apart(p: (&Motion, usize), q: (&Motion, usize), most: i32) -> bool {
    let of = |(m, block): (&Motion, usize)| {
        let at = block / 8 * 2 + block % 4 / 2;
        (
            [m.pictures[0][at], m.pictures[1][at]],
            [m.far[0][block], m.far[1][block]],
        )
    };
    let ((ps, pf), (qs, qf)) = (of(p), of(q));
    if ps == qs && pf == qf {
        return false;
    }
    let far = |a: [i16; 2], b: [i16; 2]| {
        let by = |i: usize| (i32::from(a[i]) - i32::from(b[i])).abs();
        (by(0) >= 4) | (by(1) >= most)
    };
    let straight = ps == qs && !far(pf[0], qf[0]) && !far(pf[1], qf[1]);
    let crossed = ps[0] == qs[1] && ps[1] == qs[0] && !far(pf[0], qf[1]) && !far(pf[1], qf[0]);
    !straight && !crossed
}

impl<S: Sample> Maker<'_, S> {
    /// The row at hand, or the two of pairs, whose motion has gone to the picture, and the lowest lines of the one
    /// above.
    pub(super) fn smooth_rows(&mut self) {
        // (Films have chroma of half the size, or none: known beforehand, that is quicker.)
        match (self.pairs, self.size.halved == [1, 1]) {
            (false, true) => self.smooth_row::<true>(),
            (false, false) => self.smooth_row::<false>(),
            (true, true) => self.smooth_pairs::<true>(),
            (true, false) => self.smooth_pairs::<false>(),
        }
    }
    fn smooth_row<const HALF: bool>(&mut self) {
        let columns = self.size.columns;
        let field = field_of(self.part);
        let motion = self.frame.motion(field, self.row);
        let above = (self.row > 0).then(|| self.frame.motion(field, self.row - 1));
        let first = self.row * columns;
        let (mbs, slices) = (&self.mbs, &self.slices);
        // Between lines of a field an edge shows less, and a step from one to the next more.
        let (most, far) = match self.part {
            Part::Whole => (4, 4),
            _ => (3, 2),
        };
        let mut bands = Bands::<S, HALF> {
            band: &mut self.band,
            above: self.above.as_mut(),
            stride: [0, 1, 2].map(|c| self.size.stride(c)),
            size: self.size,
            unit: 1,
            depth: self.depth,
            top: self.top,
        };
        let lines = Lines { first: 0, apart: 1 };
        for x in 0..columns {
            let q = Side {
                mb: &mbs[first + x],
                motion: &motion[x],
            };
            let Some(how) = of_slice(slices, q.mb) else {
                continue;
            };
            // Upright edges first, then those between lines; of each the macroblock's own, where it
            // has a neighbour, and those of its transform inside.
            for across in [false, true] {
                let step = if across { 4 } else { 1 };
                let along = 5 - step;
                let (there, back, moves) = if across {
                    (self.row > 0, columns, above.map(|row| &row[x]))
                } else {
                    (x > 0, 1, x.checked_sub(1).map(|x| &motion[x]))
                };
                let other = there.then(|| &mbs[first + x - back]);
                let other = other.filter(|other| how.reaches(q.mb, other));
                if let (Some(mb), Some(motion)) = (other, moves) {
                    let between = Side { mb, motion }.and(q, if across { most } else { 4 }, far);
                    let strength = between.strength(|i| (3 * step + i * along, i * along));
                    bands.edges(x, 0, across, &strength, how, (mb.qp, q.mb.qp), lines);
                }
                bands.inside(x, q, across, how, far, lines);
            }
        }
    }

    /// The same for two rows of pairs. The upper macroblock of a pair comes before the lower one.
    fn smooth_pairs<const HALF: bool>(&mut self) {
        let columns = self.size.columns;
        let motion = [0, 1].map(|i| self.frame.motion(0, self.row + i));
        let above = (self.row > 0).then(|| [2, 1].map(|i| self.frame.motion(0, self.row - i)));
        let first = self.row * columns;
        let (mbs, slices) = (&self.mbs, &self.slices);
        let mut bands = Bands::<S, HALF> {
            band: &mut self.band,
            above: self.above.as_mut(),
            stride: [0, 1, 2].map(|c| self.size.stride(c)),
            size: self.size,
            unit: 2,
            depth: self.depth,
            top: self.top,
        };
        for (x, lower) in (0..columns).flat_map(|x| [(x, 0), (x, 1)]) {
            let q = Side {
                mb: &mbs[first + lower * columns + x],
                motion: &motion[lower][x],
            };
            let Some(how) = of_slice(slices, q.mb) else {
                continue;
            };
            let field = q.mb.field;
            let (lines, far) = if field {
                (
                    Lines {
                        first: lower,
                        apart: 2,
                    },
                    2,
                )
            } else {
                (
                    Lines {
                        first: lower * 16,
                        apart: 1,
                    },
                    4,
                )
            };
            if x > 0 {
                let pair = [0, 1].map(|i| Side {
                    mb: &mbs[first + i * columns + x - 1],
                    motion: &motion[i][x - 1],
                });
                let reached = how.reaches(q.mb, pair[0].mb);
                if reached && pair[0].mb.field == field {
                    let p = pair[lower];
                    let strength = p.and(q, 4, far).strength(|i| (i * 4 + 3, i * 4));
                    bands.edges(x, 0, false, &strength, how, (p.mb.qp, q.mb.qp), lines);
                } else if reached {
                    // Every other line of a half lies beside the upper field, and the others beside
                    // the lower one; the first lines of a field beside the upper half.
                    for (i, p) in pair.into_iter().enumerate() {
                        let strength = p.and(q, 4, far).strength(|part| {
                            if field {
                                (part * 4 + 3, (2 * i + part / 2) * 4)
                            } else {
                                ((2 * lower + part / 2) * 4 + 3, part * 4)
                            }
                        });
                        let (half, line) = if field { (i, lower) } else { (lower, i) };
                        bands.half_edges(x, (half, line), &strength, how, (p.mb.qp, q.mb.qp));
                    }
                }
            }
            bands.inside(x, q, false, how, far, lines);

            let below = |i: usize| (12 + i, i);
            if lower == 1 && !field {
                let p = Side {
                    mb: &mbs[first + x],
                    motion: &motion[0][x],
                };
                let strength = p.and(q, 4, far).strength(below);
                bands.edges(x, 0, true, &strength, how, (p.mb.qp, q.mb.qp), lines);
            } else if let Some(above) = above {
                let pair = [0, 1].map(|i| Side {
                    mb: &mbs[first + x - (2 - i) * columns],
                    motion: &above[i][x],
                });
                let reached = how.reaches(q.mb, pair[0].mb);
                if reached && pair[0].mb.field && !field {
                    // The edge is smoothed for each field above it.
                    for (first, p) in pair.into_iter().enumerate() {
                        let strength = p.and(q, 3, far).strength(below);
                        let lines = Lines { first, apart: 2 };
                        bands.edges(x, 0, true, &strength, how, (p.mb.qp, q.mb.qp), lines);
                    }
                } else if reached {
                    let p = pair[if pair[0].mb.field { lower } else { 1 }];
                    let strength = p.and(q, if field { 3 } else { 4 }, far).strength(below);
                    bands.edges(x, 0, true, &strength, how, (p.mb.qp, q.mb.qp), lines);
                }
            }
            bands.inside(x, q, true, how, far, lines);
        }
    }
}
/// How the slice of a macroblock wants its edges, if it wants them smoothed.
fn of_slice<'a>(slices: &'a [Smooth], mb: &Mb) -> Option<&'a Smooth> {
    let slice = mb.slice.checked_sub(1)?;
    slices.get(usize::from(slice)).filter(|how| !how.off)
}

/// Which lines of the band at hand a macroblock has: the first one of luma, and how far apart they
/// are.
#[derive(Clone, Copy)]
struct Lines {
    first: usize,
    apart: usize,
}
/// The band at hand and the one above it. `HALF`: chroma has half the samples to a line, and half the lines.
struct Bands<'a, S, const HALF: bool> {
    band: &'a mut Band<S>,
    above: Option<&'a mut Band<S>>,
    stride: [usize; 3],
    size: Size,
    /// Rows of macroblocks to a band.
    unit: usize,
    depth: [u32; 2],
    top: [i32; 2],
}
impl<S: Sample, const HALF: bool> Bands<'_, S, HALF> {
    /// Samples to a line of a macroblock in plane `c`, and its lines.
    #[inline(always)]
    fn side(&self, c: usize) -> [usize; 2] {
        match (HALF, c) {
            (_, 0) => [16; 2],
            (true, _) => [8; 2],
            _ => self.size.side(c),
        }
    }
    /// The edges of its transform inside a macroblock.
    fn inside(&mut self, x: usize, q: Side, across: bool, how: &Smooth, far: i32, lines: Lines) {
        let whole = q.mb.one && !q.mb.hard;
        if whole && q.mb.filled == 0 {
            return;
        }
        let step = if across { 4 } else { 1 };
        let along = 5 - step;
        let between = Between {
            p: q,
            q,
            intra: 3,
            moves: if whole {
                Moves::AsOne
            } else {
                Moves::Apart(far)
            },
        };
        for edge in 1..4 {
            // (Chroma that has as many lines as luma, and half the samples to a line, has edges of its own
            // where one transform goes on in luma.)
            let own = !HALF && across && self.size.halved == [1, 0];
            if q.mb.eight && edge % 2 == 1 && !own {
                continue;
            }
            let strength = between.strength(|i| {
                let block = edge * step + i * along;
                (block - step, block)
            });
            let first = usize::from(q.mb.eight && edge % 2 == 1);
            let qp = (q.mb.qp, q.mb.qp);
            self.edges_from(first, x, edge, across, &strength, how, qp, lines);
        }
    }

    /// An edge of luma, `edge` blocks from the macroblock's first one, and those of chroma that lie
    /// there; `across`: between lines.
    #[allow(clippy::too_many_arguments)]
    fn edges(
        &mut self,
        x: usize,
        edge: usize,
        across: bool,
        strength: &Strength,
        how: &Smooth,
        qp: (i8, i8),
        lines: Lines,
    ) {
        self.edges_from(0, x, edge, across, strength, how, qp, lines);
    }
    /// The same from plane `first` on.
    #[allow(clippy::too_many_arguments)]
    fn edges_from(
        &mut self,
        first: usize,
        x: usize,
        edge: usize,
        across: bool,
        strength: &Strength,
        how: &Smooth,
        qp: (i8, i8),
        lines: Lines,
    ) {
        // (An odd one of luma is within a block of chroma of half the size.)
        let planes = if HALF && edge % 2 == 1 {
            1
        } else {
            self.size.planes
        };
        for c in first..planes {
            let [wide, high] = self.side(c);
            // How far the edge is from the first one of the macroblock.
            let from = edge * 4 * if across { high } else { wide } / 16;
            if !HALF && from % 4 > 0 {
                break;
            }
            let Some(filter) = self.filter(c, strength, how, qp) else {
                continue;
            };
            let stride = self.stride[c];
            // (Lines of a field lie as close in chroma as in luma.)
            let first = match lines.apart {
                1 => lines.first * high / 16,
                _ => lines.first,
            };
            let (line, sample) = if across {
                (first + from * lines.apart, x * wide)
            } else {
                (first, x * wide + from)
            };
            // Lines above the first one of the band are the last ones of the one above.
            let over = across && line < lines.apart;
            let cut = Cut {
                stride: stride * lines.apart,
                at: (self.unit + line) * stride + sample,
                over: over.then_some((self.unit + high * self.unit + line) * stride + sample),
            };
            let own = &mut self.band.planes[c];
            let above = match &mut self.above {
                Some(above) => &mut above.planes[c][..],
                None => &mut [],
            };
            // 16 bits do for the sums of samples of up to 12.
            match (wide, filter.top <= 4095, across) {
                (16, true, true) => cut.lines::<S, i16, 16, 8>(own, above, 3, |v| luma(v, &filter)),
                (16, true, false) => {
                    cut.columns::<S, i16, 16, 8, 128, false>(own, |v| luma(v, &filter))
                }
                (16, false, true) => {
                    cut.lines::<S, i32, 16, 8>(own, above, 3, |v| luma_deep(v, &filter));
                }
                (16, false, false) => {
                    cut.columns::<S, i32, 16, 8, 128, false>(own, |v| luma_deep(v, &filter));
                }
                (_, true, true) => cut.lines::<S, i16, 8, 4>(own, above, 1, |v| chroma(v, &filter)),
                (_, true, false) if !HALF && high == 16 => {
                    cut.columns::<S, i16, 16, 4, 64, false>(own, |v| twice(v, &filter, chroma));
                }
                (_, true, false) => {
                    cut.columns::<S, i16, 8, 4, 32, false>(own, |v| chroma(v, &filter));
                }
                (_, false, true) => {
                    cut.lines::<S, i32, 8, 4>(own, above, 1, |v| chroma_deep(v, &filter));
                }
                (_, false, false) if !HALF && high == 16 => {
                    cut.columns::<S, i32, 16, 4, 64, false>(own, |v| {
                        twice(v, &filter, chroma_deep)
                    });
                }
                (_, false, false) => {
                    cut.columns::<S, i32, 8, 4, 32, false>(own, |v| chroma_deep(v, &filter));
                }
            }
        }
    }

    /// The left edge of a macroblock beside a pair of the other kind, for the lines that lie beside
    /// one macroblock of that: every other line of a half of the band, from the first or the second.
    fn half_edges(
        &mut self,
        x: usize,
        (half, line): (usize, usize),
        strength: &Strength,
        how: &Smooth,
        qp: (i8, i8),
    ) {
        for c in 0..self.size.planes {
            let Some(filter) = self.filter(c, strength, how, qp) else {
                continue;
            };
            let ([wide, high], stride) = (self.side(c), self.stride[c]);
            let cut = Cut {
                stride: 2 * stride,
                at: (self.unit + half * high + line) * stride + x * wide,
                over: None,
            };
            let own = &mut self.band.planes[c];
            match (wide, filter.top <= 4095) {
                (16, true) => cut.columns::<S, i16, 16, 8, 128, true>(own, |v| luma(v, &filter)),
                (16, false) => {
                    cut.columns::<S, i32, 16, 8, 128, true>(own, |v| luma_deep(v, &filter))
                }
                (_, true) if !HALF && high == 16 => {
                    cut.columns::<S, i16, 16, 4, 64, true>(own, |v| twice(v, &filter, chroma));
                }
                (_, false) if !HALF && high == 16 => {
                    cut.columns::<S, i32, 16, 4, 64, true>(own, |v| twice(v, &filter, chroma_deep));
                }
                (_, true) => cut.columns::<S, i16, 8, 4, 32, true>(own, |v| chroma(v, &filter)),
                (_, false) => {
                    cut.columns::<S, i32, 8, 4, 32, true>(own, |v| chroma_deep(v, &filter));
                }
            }
        }
    }

    /// What an edge of a plane is smoothed with (8.7.2.2), if at all. (Made where it is used: some
    /// processors wait when what was written piece by piece is moved at once.)
    #[inline(always)]
    fn filter(&self, c: usize, strength: &Strength, how: &Smooth, qp: (i8, i8)) -> Option<Filter> {
        if *strength == [0; 4] {
            return None;
        }
        let deeper = self.depth[usize::from(c > 0)] - 8;
        let average = (how.qp(c, qp.0) + how.qp(c, qp.1) + 1) >> 1;
        let index = |offset: i32| (average + offset).clamp(0, 51) as usize;
        let (a, b) = (index(how.alpha), index(how.beta));
        let (alpha, beta) = (i32::from(ALPHA[a]) << deeper, i32::from(BETA[b]) << deeper);
        (alpha > 0 && beta > 0).then(|| Filter {
            strong: strength[0] == 4,
            limits: strength.map(|s| match s {
                0 => -1,
                4 => 0,
                s => i32::from(TC0[a][usize::from(s) - 1]) << deeper,
            }),
            alpha,
            beta,
            top: self.top[usize::from(c > 0)],
        })
    }
}
struct Filter {
    strong: bool,
    /// How far a sample may be moved, by the parts of the edge; -1 for not at all.
    limits: [i32; 4],
    alpha: i32,
    beta: i32,
    /// The largest sample.
    top: i32,
}

/// Where an edge lies in a plane of its band.
struct Cut {
    /// From one line to the next.
    stride: usize,
    /// Its first sample on the side of the macroblock.
    at: usize,
    /// Where that would be in the band above, if the other side is there.
    over: Option<usize>,
}
/// A number the filter reckons with.
trait Number: Copy + Default {
    fn from_sample<S: Sample>(v: S) -> Self;
    fn sample<S: Sample>(self) -> S;
}
impl Number for i16 {
    #[inline(always)]
    fn from_sample<S: Sample>(v: S) -> Self {
        v.get() as Self
    }
    #[inline(always)]
    fn sample<S: Sample>(self) -> S {
        S::of(i32::from(self))
    }
}
impl Number for i32 {
    #[inline(always)]
    fn from_sample<S: Sample>(v: S) -> Self {
        v.get()
    }
    #[inline(always)]
    fn sample<S: Sample>(self) -> S {
        S::of(self)
    }
}
impl Cut {
    /// Smooths an edge between lines, `N` places long; `L` lines are looked at and `changed` ones on
    /// both sides written back.
    #[inline(always)]
    fn lines<S: Sample, V: Number, const N: usize, const L: usize>(
        &self,
        own: &mut [S],
        above: &mut [S],
        changed: usize,
        smooth: impl Fn(&mut [[V; N]; L]),
    ) {
        let mut v = [[V::default(); N]; L];
        let half = L / 2;
        for (i, v) in v.iter_mut().enumerate() {
            let line: Option<&[S; N]> = match (i.checked_sub(half), self.over) {
                (Some(i), _) => own[self.at + i * self.stride..].first_chunk(),
                (None, Some(over)) => above
                    .get(over - (half - i) * self.stride..)
                    .and_then(|line| line.first_chunk()),
                (None, None) => own[self.at - (half - i) * self.stride..].first_chunk(),
            };
            let Some(line) = line else {
                return;
            };
            *v = line.map(V::from_sample);
        }
        smooth(&mut v);
        for i in 0..changed {
            let write = |to: &mut [S], v: &[V; N]| {
                if let Some(to) = to.first_chunk_mut::<N>() {
                    *to = v.map(V::sample);
                }
            };
            write(&mut own[self.at + i * self.stride..], &v[half + i]);
            let back = (i + 1) * self.stride;
            let to = match self.over {
                Some(over) => &mut above[over - back..],
                None => &mut own[self.at - back..],
            };
            write(to, &v[half - 1 - i]);
        }
    }
    /// The same for an upright one; `ALL`: `N` times `L`. `HALF`: half as many lines long, each of
    /// which stands for two.
    #[inline(always)]
    fn columns<
        S: Sample,
        V: Number,
        const N: usize,
        const L: usize,
        const ALL: usize,
        const HALF: bool,
    >(
        &self,
        own: &mut [S],
        smooth: impl Fn(&mut [[V; N]; L]),
    ) {
        let own = &mut own[self.at - L / 2..];
        // (Each of the four parts of the edge is so many places long.)
        let part = N / 4;
        let place = |line: usize| {
            if HALF {
                line / (part / 2) * part + line % (part / 2)
            } else {
                line
            }
        };
        let lines = if HALF { N / 2 } else { N };
        let mut all = [S::default(); ALL];
        for (y, line) in own.chunks(self.stride).take(lines).enumerate() {
            if let Some(line) = line.first_chunk::<L>() {
                all.as_chunks_mut::<L>().0[place(y)] = *line;
            }
        }
        // Rows become columns when the halves are mixed as often as `N` can be halved, and columns
        // rows again when as often as `L` can.
        for _ in 0..N.ilog2() {
            all = mixed(&all);
        }
        let mut v = [[V::default(); N]; L];
        for (v, all) in v.as_flattened_mut().iter_mut().zip(&all) {
            *v = V::from_sample(*all);
        }
        smooth(&mut v);
        for (all, v) in all.iter_mut().zip(v.as_flattened()) {
            *all = v.sample();
        }
        for _ in 0..L.ilog2() {
            all = mixed(&all);
        }
        for (y, line) in own.chunks_mut(self.stride).take(lines).enumerate() {
            if let Some(line) = line.first_chunk_mut::<L>() {
                *line = all.as_chunks::<L>().0[place(y)];
            }
        }
    }
}

/// The first half and the second one mixed, one by one.
#[inline(always)]
fn mixed<S: Sample, const ALL: usize>(all: &[S; ALL]) -> [S; ALL] {
    let mut out = [S::default(); ALL];
    let (one, two) = all.split_at(ALL / 2);
    for (out, (one, two)) in out
        .as_chunks_mut::<2>()
        .0
        .iter_mut()
        .zip(one.iter().zip(two))
    {
        *out = [*one, *two];
    }
    out
}

/// An edge of chroma that has as many lines as luma: 16 places, which are smoothed eight at a time.
#[inline(always)]
fn twice<V: Number>(
    v: &mut [[V; 16]; 4],
    filter: &Filter,
    smooth: impl Fn(&mut [[V; 8]; 4], &Filter),
) {
    for half in 0..2 {
        let mut own = v.map(|line| line.as_chunks::<8>().0[half]);
        // (Two of the four parts of the edge, each twice as long.)
        let [a, b] = [0, 1].map(|i| filter.limits[half * 2 + i]);
        let filter = Filter {
            limits: [a, a, b, b],
            ..*filter
        };
        smooth(&mut own, &filter);
        for (v, own) in v.iter_mut().zip(own) {
            v.as_chunks_mut::<8>().0[half] = own;
        }
    }
}

/// What the filter reckons with: 16 bits hold every sum of samples of up to 12.
macro_rules! filters {
    ($luma:ident, $chroma:ident, $int:ty) => {
        /// `v`: the lines from p3 to q3, 16 places of each. (Every place is worked out whether it is
        /// smoothed or not: so the processor takes many at a time.)
        #[inline(never)]
        fn $luma(v: &mut [[$int; 16]; 8], filter: &Filter) {
            let &Filter { strong, limits, .. } = filter;
            let [alpha, beta, top] = [filter.alpha, filter.beta, filter.top].map(|v| v as $int);
            let [p3, p2, p1, p0, q0, q1, q2, q3] = *v;
            let keep = |yes: bool, new: $int, old: $int| if yes { new } else { old };
            if strong {
                for i in 0..16 {
                    let (p3, p2, p1, p0) = (p3[i], p2[i], p1[i], p0[i]);
                    let (q0, q1, q2, q3) = (q0[i], q1[i], q2[i], q3[i]);
                    let near = ((p0 - q0).abs() < alpha)
                        & ((p1 - p0).abs() < beta)
                        & ((q1 - q0).abs() < beta);
                    let small = near & ((p0 - q0).abs() < (alpha >> 2) + 2);
                    let deep = small & ((p2 - p0).abs() < beta);
                    let p = keep(near, (2 * p1 + p0 + q1 + 2) >> 2, p0);
                    v[3][i] = keep(deep, (p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3, p);
                    v[2][i] = keep(deep, (p2 + p1 + p0 + q0 + 2) >> 2, p1);
                    v[1][i] = keep(deep, (2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3, p2);
                    let deep = small & ((q2 - q0).abs() < beta);
                    let q = keep(near, (2 * q1 + q0 + p1 + 2) >> 2, q0);
                    v[4][i] = keep(deep, (p1 + 2 * p0 + 2 * q0 + 2 * q1 + q2 + 4) >> 3, q);
                    v[5][i] = keep(deep, (p0 + q0 + q1 + q2 + 2) >> 2, q1);
                    v[6][i] = keep(deep, (2 * q3 + 3 * q2 + q1 + q0 + p0 + 4) >> 3, q2);
                }
                return;
            }
            let limits: [$int; 16] = std::array::from_fn(|i| limits[i / 4] as $int);
            for i in 0..16 {
                let (p2, p1, p0) = (p2[i], p1[i], p0[i]);
                let (q0, q1, q2) = (q0[i], q1[i], q2[i]);
                let limit = limits[i];
                let near = ((p0 - q0).abs() < alpha)
                    & ((p1 - p0).abs() < beta)
                    & ((q1 - q0).abs() < beta)
                    & (limit >= 0);
                let (flat_p, flat_q) = ((p2 - p0).abs() < beta, (q2 - q0).abs() < beta);
                let most = limit + <$int>::from(flat_p) + <$int>::from(flat_q);
                let by = (((q0 - p0) * 4 + p1 - q1 + 4) >> 3).max(-most).min(most);
                let by = keep(near, by, 0);
                v[3][i] = (p0 + by).max(0).min(top);
                v[4][i] = (q0 - by).max(0).min(top);
                let mean = (p0 + q0 + 1) >> 1;
                let p = ((p2 + mean - 2 * p1) >> 1).max(-limit).min(limit);
                let q = ((q2 + mean - 2 * q1) >> 1).max(-limit).min(limit);
                v[2][i] = p1 + keep(near & flat_p, p, 0);
                v[5][i] = q1 + keep(near & flat_q, q, 0);
            }
        }
        /// `v`: p1, p0, q0 and q1, 8 places of each.
        #[inline(never)]
        fn $chroma(v: &mut [[$int; 8]; 4], filter: &Filter) {
            let &Filter { strong, limits, .. } = filter;
            let [alpha, beta, top] = [filter.alpha, filter.beta, filter.top].map(|v| v as $int);
            let [p1, p0, q0, q1] = *v;
            let keep = |yes: bool, new: $int, old: $int| if yes { new } else { old };
            let limits: [$int; 8] = std::array::from_fn(|i| limits[i / 2] as $int);
            for i in 0..8 {
                let (p1, p0, q0, q1) = (p1[i], p0[i], q0[i], q1[i]);
                let near = ((p0 - q0).abs() < alpha)
                    & ((p1 - p0).abs() < beta)
                    & ((q1 - q0).abs() < beta)
                    & (limits[i] >= 0);
                let most = limits[i] + 1;
                let by = (((q0 - p0) * 4 + p1 - q1 + 4) >> 3).max(-most).min(most);
                let by = keep(near, by, 0);
                let (p, q) = ((2 * p1 + p0 + q1 + 2) >> 2, (2 * q1 + q0 + p1 + 2) >> 2);
                v[1][i] = keep(strong, keep(near, p, p0), (p0 + by).max(0).min(top));
                v[2][i] = keep(strong, keep(near, q, q0), (q0 - by).max(0).min(top));
            }
        }
    };
}
filters!(luma, chroma, i16);
filters!(luma_deep, chroma_deep, i32);
