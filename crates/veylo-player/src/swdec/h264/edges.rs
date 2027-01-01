//! The filter that smooths the edges of blocks (8.7), a row of macroblocks at a time.

use super::super::kit::widest;
use super::super::rows::{Rows, RowsMut};
use super::filter::{chroma, luma, Filter, Samples};
use super::frame::{field_of, Band, Motion, Size};
use super::picture::{Maker, Mb};
use super::slice::chroma_qp;
use super::tables::{ALPHA, BETA, TC0};
use crate::bitstream::h264::{Pps, SliceHeader};
use crate::bitstream::h264_dpb::Part;

/// What edges are smoothed with where the quantisers of their two sides are so much in the mean (8.7.2.2), as
/// samples of 8 bits have it.
#[derive(Clone, Copy, Debug)]
struct Step {
    /// By how much the samples at an edge of the picture differ at least; 0 where none is smoothed.
    alpha: u8,
    /// The same for those beside them from these.
    beta: u8,
    /// How far a sample may be moved, by the strength of the edge; -1 for not at all.
    limits: [i8; 8],
}
/// So much is added to a quantiser, of which none is less than that below nothing.
const DEEPEST: i32 = 36;

/// How a slice wants its edges.
#[derive(Clone, Copy, Debug)]
pub(super) struct Smooth {
    /// Not at all.
    off: bool,
    /// But not towards other slices.
    inside: bool,
    /// By the mean of two quantisers.
    steps: [Step; 128],
    /// The quantisers of both planes of chroma, by that of luma.
    chroma: [[u8; 2]; 128],
    /// Those are the same.
    alike: bool,
}
impl Smooth {
    pub fn new(header: &SliceHeader, pps: &Pps) -> Self {
        // (A stream that is right has no others; a damaged one may have any.)
        let alpha = header.slice_alpha_c0_offset_div2.clamp(-6, 6) * 2;
        let beta = header.slice_beta_offset_div2.clamp(-6, 6) * 2;
        let step = |i: usize| {
            let index = |offset: i32| (i as i32 - DEEPEST + offset).clamp(0, 51) as usize;
            let [one, two, three] = TC0[index(alpha)].map(|limit| limit as i8);
            let (alpha, beta) = (ALPHA[index(alpha)], BETA[index(beta)]);
            Step {
                alpha: if beta == 0 { 0 } else { alpha },
                beta,
                limits: [-1, one, two, three, 0, 0, 0, 0],
            }
        };
        let chroma = |i: usize| {
            let qp = (i as i32 - DEEPEST).min(51);
            chroma_qp(pps, qp, DEEPEST).map(|qp| (qp + DEEPEST) as u8)
        };
        Self {
            off: header.disable_deblocking_filter_idc == 1,
            inside: header.disable_deblocking_filter_idc == 2,
            steps: std::array::from_fn(step),
            chroma: std::array::from_fn(chroma),
            alike: pps.chroma_qp_index_offset == pps.second_chroma_qp_index_offset,
        }
    }
    /// What the edges between two macroblocks, or inside one, are smoothed with in a plane.
    #[inline(always)]
    fn step(&self, c: usize, qps: [i8; 2]) -> &Step {
        let [p, q] = qps.map(|qp| {
            let qp = (i32::from(qp) + DEEPEST) as usize & 127;
            match c {
                0 => qp,
                _ => usize::from(self.chroma[qp][(c - 1) & 1]),
            }
        });
        &self.steps[((p + q + 1) >> 1) & 127]
    }
    /// Whether the edge between a macroblock of this slice and another one is smoothed.
    fn reaches(&self, own: &Mb, other: &Mb) -> bool {
        !self.inside || own.slice == other.slice
    }
}

/// How strongly the four parts of an edge are smoothed, a byte for each, the first one lowest: 0 not at all, 4 the
/// most.
type Strength = u32;
/// The same in all four.
const EACH: u32 = 0x0101_0101;

/// The blocks of a macroblock along an edge: a row of them, the edge being one between lines (`ACROSS`), or a
/// column.
#[inline(always)]
fn block<const ACROSS: bool>(which: usize, part: usize) -> usize {
    if ACROSS {
        which * 4 + part
    } else {
        part * 4 + which
    }
}
/// The bits of those blocks, each in a byte.
#[inline(always)]
fn bits<const ACROSS: bool>(blocks: u16, which: usize) -> u32 {
    if ACROSS {
        let row = u32::from(blocks) >> (which * 4) & 15;
        (row | row << 7 | row << 14 | row << 21) & EACH
    } else {
        let column = u32::from(blocks) >> which & 0x1111;
        let column = (column | column << 8) & 0x0011_0011;
        (column | column << 4) & EACH
    }
}

/// A macroblock on one side of an edge.
#[derive(Clone, Copy)]
struct Side<'a> {
    mb: &'a Mb,
    motion: &'a Motion,
}
impl Side<'_> {
    /// How strongly the edge towards `q` is smoothed, which lies between the last row (or column) of blocks of this
    /// one and the first of the other (8.7.2.1). `intra`: where either is an intra macroblock; `far`: so far apart up
    /// or down their motion shows (lines of a field are twice as far apart as those of a frame).
    #[inline(always)]
    fn towards<const ACROSS: bool>(self, q: Self, intra: u32, far: i16) -> Strength {
        let p = self;
        if p.mb.hard || q.mb.hard {
            return intra * EACH;
        }
        let filled = bits::<ACROSS>(p.mb.filled, 3) | bits::<ACROSS>(q.mb.filled, 0);
        let moves = match p.mb.field == q.mb.field {
            true => parts_apart::<ACROSS>((p, 3), (q, 0), far),
            // One is of a field and the other is not: that always shows.
            false => EACH,
        };
        (filled * 2) | (moves & !filled)
    }
    /// The same for the edge before row (or column) `of` inside this one.
    #[inline(always)]
    fn inside<const ACROSS: bool>(self, of: usize, far: i16) -> Strength {
        let mb = self.mb;
        if mb.hard {
            return 3 * EACH;
        }
        let both = mb.filled | mb.filled >> if ACROSS { 4 } else { 1 };
        let filled = bits::<ACROSS>(both, of - 1);
        // (Quarters that move as one have no edges of motion inside.)
        let moves = match mb.one || of % 2 == 1 && !mb.small {
            true => 0,
            false => parts_apart::<ACROSS>((self, of - 1), (self, of), far),
        };
        (filled * 2) | (moves & !filled)
    }
    /// The same between a pair of macroblocks of fields and one of others: `blocks` says which ones lie on both
    /// sides of each part.
    fn towards_other(
        self,
        q: Self,
        intra: u32,
        blocks: impl Fn(usize) -> (usize, usize),
    ) -> Strength {
        let p = self;
        if p.mb.hard || q.mb.hard {
            return intra * EACH;
        }
        (0..4).fold(0, |all, part| {
            let (of_p, of_q) = blocks(part);
            let filled = (p.mb.filled >> of_p | q.mb.filled >> of_q) & 1;
            all | (1 + u32::from(filled)) << (8 * part)
        })
    }
}
/// A 1 for each part of an edge, between a row (or column) of blocks of one macroblock and one of another, whose
/// two sides move otherwise.
#[inline(always)]
fn parts_apart<const ACROSS: bool>(p: (Side, usize), q: (Side, usize), far: i16) -> u32 {
    let ((p, of_p), (q, of_q)) = (p, q);
    let apart = |part: usize| {
        let (of_p, of_q) = (block::<ACROSS>(of_p, part), block::<ACROSS>(of_q, part));
        u32::from(apart((p.motion, of_p), (q.motion, of_q), far))
    };
    if p.mb.one && q.mb.one {
        apart(0) * EACH
    } else if p.mb.small || q.mb.small {
        apart(0) | apart(1) << 8 | apart(2) << 16 | apart(3) << 24
    } else {
        (apart(0) * 0x0101) | (apart(2) * 0x0101_0000)
    }
}

/// Whether two blocks move so differently that their edge shows.
fn apart(p: (&Motion, usize), q: (&Motion, usize), most: i16) -> bool {
    let of = |(motion, block): (&Motion, usize)| {
        let block = block & 15;
        let at = block / 8 * 2 + block % 4 / 2;
        let list = |list: usize| (motion.pictures[list][at], motion.far[list][block]);
        (list(0), list(1))
    };
    let far = |a: [i16; 2], b: [i16; 2]| {
        let by = |i: usize, most: i16| {
            let by = a[i].wrapping_sub(b[i]).wrapping_add(most - 1);
            by as u16 > 2 * (most - 1) as u16
        };
        by(0, 4) | by(1, most)
    };
    let ((p0, p1), (q0, q1)) = (of(p), of(q));
    // (Most are alike to the last bit.)
    if p0 == q0 && p1 == q1 {
        return false;
    }
    let straight = p0.0 == q0.0 && p1.0 == q1.0;
    if straight && !(far(p0.1, q0.1) | far(p1.1, q1.1)) {
        return false;
    }
    let crossed = p0.0 == q1.0 && p1.0 == q0.0;
    !crossed || far(p0.1, q1.1) | far(p1.1, q0.1)
}

/// Where a macroblock lies in the band at hand.
#[derive(Clone, Copy)]
struct Place {
    /// Its first sample of luma, and of either plane of chroma.
    at: [usize; 2],
    /// How far apart its lines are.
    apart: usize,
    /// The lines above its first one are those of the band above.
    first: bool,
}
/// An edge of a macroblock.
#[derive(Clone, Copy)]
struct Edge<'a> {
    place: Place,
    /// How many blocks of luma the edge is from its first one.
    from: usize,
    strength: Strength,
    how: &'a Smooth,
    /// The quantisers of the macroblocks on its two sides.
    qps: [i8; 2],
}

impl<S: Samples> Maker<'_, S> {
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
        let motion = &self.frame.motion(field, self.row)[..columns];
        let above = (self.row > 0).then(|| &self.frame.motion(field, self.row - 1)[..columns]);
        let (over, own) = self.mbs.split_at(self.row * columns);
        let (over, own) = (&over[over.len().saturating_sub(columns)..], &own[..columns]);
        let slices = &self.slices;
        // Between lines of a field an edge shows less, and a step from one to the next more.
        let (most, far) = match self.part {
            Part::Whole => (4, 4),
            _ => (3, 2),
        };
        let mut bands = Bands::<S, HALF>::new(
            &mut self.band,
            self.above.as_mut(),
            self.size,
            1,
            self.depth,
        );
        let (first, [wide, _]) = (bands.place(0, 0, 1), bands.side(1));
        for x in 0..columns {
            let (mb, motion_of) = (&own[x], &motion[x]);
            let Some(how) = of_slice(slices, mb) else {
                continue;
            };
            let q = Side {
                mb,
                motion: motion_of,
            };
            let place = Place {
                at: [first.at[0] + x * 16, first.at[1] + x * wide],
                ..first
            };
            // Upright edges first, then those between lines; of each the macroblock's own, where it
            // has a neighbour, and those of its transform inside.
            if let Some(left) = x.checked_sub(1) {
                let p = Side {
                    mb: &own[left],
                    motion: &motion[left],
                };
                if how.reaches(mb, p.mb) {
                    let strength = p.towards::<false>(q, 4, far);
                    let qps = [p.mb.qp, mb.qp];
                    bands.edge::<false>(&Edge {
                        place,
                        from: 0,
                        strength,
                        how,
                        qps,
                    });
                }
            }
            bands.inside::<false>(q, how, far, place);
            if let Some(above) = above {
                let p = Side {
                    mb: &over[x],
                    motion: &above[x],
                };
                if how.reaches(mb, p.mb) {
                    let strength = p.towards::<true>(q, most, far);
                    let qps = [p.mb.qp, mb.qp];
                    bands.edge::<true>(&Edge {
                        place,
                        from: 0,
                        strength,
                        how,
                        qps,
                    });
                }
            }
            bands.inside::<true>(q, how, far, place);
        }
    }

    /// The same for two rows of pairs. The upper macroblock of a pair comes before the lower one.
    fn smooth_pairs<const HALF: bool>(&mut self) {
        let columns = self.size.columns;
        let motion = [0, 1].map(|i| self.frame.motion(0, self.row + i));
        let above = (self.row > 0).then(|| [2, 1].map(|i| self.frame.motion(0, self.row - i)));
        let first = self.row * columns;
        let (mbs, slices) = (&self.mbs, &self.slices);
        let mut bands = Bands::<S, HALF>::new(
            &mut self.band,
            self.above.as_mut(),
            self.size,
            2,
            self.depth,
        );
        for (x, lower) in (0..columns).flat_map(|x| [(x, 0), (x, 1)]) {
            let q = Side {
                mb: &mbs[first + lower * columns + x],
                motion: &motion[lower][x],
            };
            let Some(how) = of_slice(slices, q.mb) else {
                continue;
            };
            let field = q.mb.field;
            let (place, far) = match field {
                true => (bands.place(x, lower, 2), 2),
                false => (bands.place(x, lower * 16, 1), 4),
            };
            let edge = |p: Side, strength: Strength, place: Place| Edge {
                place,
                from: 0,
                strength,
                how,
                qps: [p.mb.qp, q.mb.qp],
            };
            if x > 0 {
                let pair = [0, 1].map(|i| Side {
                    mb: &mbs[first + i * columns + x - 1],
                    motion: &motion[i][x - 1],
                });
                let reached = how.reaches(q.mb, pair[0].mb);
                if reached && pair[0].mb.field == field {
                    let p = pair[lower];
                    let strength = p.towards::<false>(q, 4, far);
                    bands.edge::<false>(&edge(p, strength, place));
                } else if reached {
                    // Every other line of a half lies beside the upper field, and the others beside
                    // the lower one; the first lines of a field beside the upper half.
                    for (i, p) in pair.into_iter().enumerate() {
                        let strength = p.towards_other(q, 4, |part| {
                            if field {
                                (part * 4 + 3, (2 * i + part / 2) * 4)
                            } else {
                                ((2 * lower + part / 2) * 4 + 3, part * 4)
                            }
                        });
                        let (half, line) = if field { (i, lower) } else { (lower, i) };
                        bands.half_edges(x, (half, line), &edge(p, strength, place));
                    }
                }
            }
            bands.inside::<false>(q, how, far, place);

            if lower == 1 && !field {
                let p = Side {
                    mb: &mbs[first + x],
                    motion: &motion[0][x],
                };
                let strength = p.towards::<true>(q, 4, far);
                bands.edge::<true>(&edge(p, strength, place));
            } else if let Some(above) = above {
                let pair = [0, 1].map(|i| Side {
                    mb: &mbs[first + x - (2 - i) * columns],
                    motion: &above[i][x],
                });
                let reached = how.reaches(q.mb, pair[0].mb);
                if reached && pair[0].mb.field && !field {
                    // The edge is smoothed for each field above it.
                    for (first, p) in pair.into_iter().enumerate() {
                        let strength = p.towards::<true>(q, 3, far);
                        let place = bands.place(x, first, 2);
                        bands.edge::<true>(&edge(p, strength, place));
                    }
                } else if reached {
                    let p = pair[if pair[0].mb.field { lower } else { 1 }];
                    let strength = p.towards::<true>(q, if field { 3 } else { 4 }, far);
                    bands.edge::<true>(&edge(p, strength, place));
                }
            }
            bands.inside::<true>(q, how, far, place);
        }
    }
}
/// How the slice of a macroblock wants its edges, if it wants them smoothed.
fn of_slice<'a>(slices: &'a [Smooth], mb: &Mb) -> Option<&'a Smooth> {
    let slice = mb.slice.checked_sub(1)?;
    slices.get(usize::from(slice)).filter(|how| !how.off)
}

/// The band at hand and the one above it. `HALF`: chroma has half the samples to a line, and half the lines.
struct Bands<'a, S, const HALF: bool> {
    own: [&'a mut [S]; 3],
    above: Option<[&'a mut [S]; 3]>,
    stride: [usize; 3],
    size: Size,
    /// Rows of macroblocks to a band.
    unit: usize,
    depth: [u32; 2],
}
impl<'a, S: Samples, const HALF: bool> Bands<'a, S, HALF> {
    fn new(
        band: &'a mut Band<S>,
        above: Option<&'a mut Band<S>>,
        size: Size,
        unit: usize,
        depth: [u32; 2],
    ) -> Self {
        let planes = |band: &'a mut Band<S>| band.planes.each_mut().map(|plane| &mut plane[..]);
        Self {
            own: planes(band),
            above: above.map(planes),
            stride: [0, 1, 2].map(|c| size.stride(c)),
            size,
            unit,
            depth,
        }
    }
    /// Samples to a line of a macroblock in plane `c`, and its lines.
    #[inline(always)]
    fn side(&self, c: usize) -> [usize; 2] {
        match (HALF, c) {
            (_, 0) => [16; 2],
            (true, _) => [8; 2],
            _ => self.size.side(c),
        }
    }
    /// Chroma is made like luma.
    #[inline(always)]
    fn full(&self) -> bool {
        !HALF && self.size.full()
    }

    /// The edges of its transform inside a macroblock.
    #[inline(always)]
    fn inside<const ACROSS: bool>(&mut self, q: Side, how: &Smooth, far: i16, place: Place) {
        let (mb, still) = (q.mb, q.mb.one && q.mb.filled == 0);
        if still && !mb.hard {
            return;
        }
        // (Chroma that has as many lines as luma, and half the samples to a line, has edges of its own
        // where one transform goes on in luma.)
        let own = !HALF && ACROSS && self.size.halved == [1, 0];
        for from in 1..4 {
            let within = mb.eight && from % 2 == 1;
            if within && !own {
                continue;
            }
            let strength = q.inside::<ACROSS>(from, far);
            if strength == 0 {
                continue;
            }
            let edge = Edge {
                place,
                from,
                strength,
                how,
                qps: [mb.qp; 2],
            };
            if !within {
                self.luma::<ACROSS>(&edge);
            }
            self.chroma::<ACROSS>(&edge);
        }
    }
    /// An edge of all planes.
    #[inline(always)]
    fn edge<const ACROSS: bool>(&mut self, edge: &Edge) {
        if edge.strength != 0 {
            self.luma::<ACROSS>(edge);
            self.chroma::<ACROSS>(edge);
        }
    }

    /// An edge of luma, and of chroma that is made like it.
    #[inline(never)]
    fn luma<const ACROSS: bool>(&mut self, edge: &Edge) {
        widest(
            #[inline(always)]
            || self.luma_made::<ACROSS>(edge),
        );
    }
    #[inline(always)]
    fn luma_made<const ACROSS: bool>(&mut self, edge: &Edge) {
        for c in 0..if self.full() { self.size.planes } else { 1 } {
            let Some(filter) = self.filter(c, edge) else {
                continue;
            };
            let cut = self.cut::<ACROSS>(c, edge, edge.from * 4);
            if ACROSS {
                let above = self.above.as_mut().map(|above| &mut *above[c]);
                cut.luma_lines(self.own[c], above, &filter);
            } else {
                cut.luma_columns(self.own[c], &filter);
            }
        }
    }
    /// Those of chroma that lie where one of luma does, of both planes at once.
    #[inline(always)]
    fn chroma<const ACROSS: bool>(&mut self, edge: &Edge) {
        // (An odd edge of luma is within a block of chroma of half the size.)
        if self.size.planes == 1 || HALF && edge.from % 2 == 1 || self.full() {
            return;
        }
        self.chroma_of::<ACROSS>(edge);
    }
    #[inline(never)]
    fn chroma_of<const ACROSS: bool>(&mut self, edge: &Edge) {
        widest(
            #[inline(always)]
            || self.chroma_made::<ACROSS>(edge),
        );
    }
    #[inline(always)]
    fn chroma_made<const ACROSS: bool>(&mut self, edge: &Edge) {
        let [wide, high] = self.side(1);
        // How far the edge is from the first one of the macroblock.
        let from = edge.from * 4 * if ACROSS { high } else { wide } / 16;
        if !HALF && from % 4 > 0 {
            return;
        }
        let Some(filters) = self.filters(edge) else {
            return;
        };
        let cut = self.cut::<ACROSS>(1, edge, from);
        let [_, u, v] = &mut self.own;
        if ACROSS {
            let above = self.above.as_mut().map(|[_, u, v]| [&mut **u, &mut **v]);
            cut.chroma_lines([u, v], above, &filters);
        } else if HALF || high == 8 {
            cut.chroma_columns::<S, false>([u, v], &filters);
        } else {
            cut.chroma_columns_twice::<S, false>([u, v], &filters);
        }
    }

    /// The left edge of a macroblock beside a pair of the other kind, for the lines that lie beside
    /// one macroblock of that: every other line of a half of the band, from the first or the second.
    fn half_edges(&mut self, x: usize, (half, line): (usize, usize), edge: &Edge) {
        let cut = |c: usize| {
            let ([wide, high], stride) = (self.side(c), self.stride[c]);
            Cut {
                stride: 2 * stride,
                at: (self.unit + half * high + line) * stride + x * wide,
                over: None,
            }
        };
        let (cuts, [_, high]) = ([0, 1, 2].map(cut), self.side(1));
        let (planes, full) = (self.size.planes, self.full());
        for c in 0..if full { planes } else { 1 } {
            if let Some(filter) = self.filter(c, edge) {
                cuts[c].half_luma_columns(self.own[c], &filter);
            }
        }
        if full || planes == 1 {
            return;
        }
        let Some(filters) = self.filters(edge) else {
            return;
        };
        let [_, u, v] = &mut self.own;
        if HALF || high == 8 {
            cuts[1].chroma_columns::<S, true>([u, v], &filters);
        } else {
            cuts[1].chroma_columns_twice::<S, true>([u, v], &filters);
        }
    }

    /// Where the macroblock at column `x` lies whose first line of luma is `line` of the band, and whose lines are so
    /// far apart.
    #[inline(always)]
    fn place(&self, x: usize, line: usize, apart: usize) -> Place {
        let [wide, high] = self.side(1);
        // (Lines of a field lie as close in chroma as in luma.)
        let of_chroma = match apart {
            1 => line * high / 16,
            _ => line,
        };
        Place {
            at: [
                (self.unit + line) * self.stride[0] + x * 16,
                (self.unit + of_chroma) * self.stride[1] + x * wide,
            ],
            apart,
            first: line < apart,
        }
    }
    /// Where an edge lies in plane `c` that is `from` samples from the first ones of its macroblock.
    #[inline(always)]
    fn cut<const ACROSS: bool>(&self, c: usize, edge: &Edge, from: usize) -> Cut {
        let ([_, high], stride) = (self.side(c), self.stride[c]);
        let place = edge.place;
        let apart = stride * place.apart;
        let at = place.at[usize::from(c > 0)] + if ACROSS { from * apart } else { from };
        let over = ACROSS && from == 0 && place.first;
        Cut {
            stride: apart,
            at,
            over: over.then_some(at + high * self.unit * stride),
        }
    }

    /// What an edge of a plane is smoothed with, if at all.
    #[inline(always)]
    fn filter(&self, c: usize, edge: &Edge) -> Option<Filter> {
        let step = edge.how.step(c, edge.qps);
        let [a, b, c_, d] = edge.strength.to_le_bytes();
        let limit = |strength: u8| step.limits[usize::from(strength & 7)];
        (step.alpha > 0).then(|| Filter {
            strong: a == 4,
            limits: [limit(a), limit(b), limit(c_), limit(d)],
            alpha: step.alpha,
            beta: step.beta,
            depth: self.depth[usize::from(c > 0)],
        })
    }
    /// The same of both planes of chroma, if of either.
    #[inline(always)]
    fn filters(&self, edge: &Edge) -> Option<[Filter; 2]> {
        let off = Filter {
            strong: edge.strength & 255 == 4,
            limits: [-1; 4],
            alpha: 1,
            beta: 1,
            depth: self.depth[1],
        };
        let one = self.filter(1, edge);
        if edge.how.alike {
            return one.map(|filter| [filter; 2]);
        }
        match (one, self.filter(2, edge)) {
            (None, None) => None,
            (u, v) => Some([u.unwrap_or(off), v.unwrap_or(off)]),
        }
    }
}

/// Where an edge lies in a plane of its band.
#[derive(Clone, Copy)]
struct Cut {
    /// From one line to the next.
    stride: usize,
    /// Its first sample on the side of the macroblock.
    at: usize,
    /// Where that would be in the band above, if the other side is there.
    over: Option<usize>,
}
impl Cut {
    /// Smooths an edge between lines, 16 places long.
    #[inline(always)]
    fn luma_lines<S: Samples>(&self, own: &mut [S], above: Option<&mut [S]>, filter: &Filter) {
        let Self { stride, at, over } = *self;
        // The lines before the edge, four of them, and those behind it.
        let four = |lines: &[S]| -> [S::Row; 4] {
            let lines = Rows::<S, 16>::new(lines, stride, 4).some().expect("four");
            let [a, b, c, d]: [&[S; 16]; 4] = lines;
            [S::row(a), S::row(b), S::row(c), S::row(d)]
        };
        // (Where they lie is chosen first, and only then are they fetched.)
        let [a, b, c, d] = four(match (&above, over) {
            (Some(above), Some(over)) => &above[over - 4 * stride..],
            _ => &own[at - 4 * stride..],
        });
        let [e, f, g, h] = four(&own[at..]);
        let Some([b, c, d, e, f, g]) = luma::<S>(&[a, b, c, d, e, f, g, h], filter) else {
            return;
        };
        let three = |lines: &mut [S], rows: [S::Row; 3]| {
            let lines = RowsMut::<S, 16>::new(lines, stride, 3);
            for (line, row) in lines.zip(rows) {
                *line = S::out(row);
            }
        };
        let before = match (above, over) {
            (Some(above), Some(over)) => &mut above[over - 3 * stride..],
            _ => &mut own[at - 3 * stride..],
        };
        three(before, [b, c, d]);
        three(&mut own[at..], [e, f, g]);
    }
    /// The same for an upright one.
    #[inline(always)]
    fn luma_columns<S: Samples>(&self, own: &mut [S], filter: &Filter) {
        let lines = Rows::<S, 8>::new(&own[self.at - 4..], self.stride, 16);
        let lines: [&[S; 8]; 16] = { lines }.some().expect("sixteen");
        let columns = S::columns(lines.map(|line| *line));
        let Some([b, c, d, e, f, g]) = luma::<S>(&columns, filter) else {
            return;
        };
        if filter.strong {
            let rows = S::rows([columns[0], b, c, d, e, f, g, columns[7]]);
            RowsMut::<S, 8>::new(&mut own[self.at - 4..], self.stride, 16).put(&rows);
        } else {
            // (Of the others only two on either side change.)
            let rows = S::few_rows([c, d, e, f]);
            RowsMut::<S, 4>::new(&mut own[self.at - 2..], self.stride, 16).put(&rows);
        }
    }
    /// One that is half as many lines long, each of which stands for two.
    fn half_luma_columns<S: Samples>(&self, own: &mut [S], filter: &Filter) {
        // (Each of the four parts of the edge is four places long.)
        let place = |line: usize| line / 2 * 4 + line % 2;
        let mut rows = [[S::default(); 8]; 16];
        let lines = Rows::<S, 8>::new(&own[self.at - 4..], self.stride, 8);
        for (y, line) in lines.enumerate() {
            rows[place(y)] = *line;
        }
        let columns = S::columns(rows);
        let Some([b, c, d, e, f, g]) = luma::<S>(&columns, filter) else {
            return;
        };
        let rows = S::rows([columns[0], b, c, d, e, f, g, columns[7]]);
        let lines = RowsMut::<S, 8>::new(&mut own[self.at - 4..], self.stride, 8);
        for (y, line) in lines.enumerate() {
            *line = rows[place(y)];
        }
    }
    /// An edge between lines of both planes of chroma, 8 places long.
    #[inline(always)]
    fn chroma_lines<S: Samples>(
        &self,
        own: [&mut [S]; 2],
        above: Option<[&mut [S]; 2]>,
        filters: &[Filter; 2],
    ) {
        let Self { stride, at, over } = *self;
        let two = |[u, v]: [&[S]; 2], at: usize| -> [S::Row; 2] {
            let of = |plane: &'_ [S]| -> [[S; 8]; 2] {
                let lines = Rows::<S, 8>::new(&plane[at..], stride, 2).some();
                lines.expect("two").map(|line| *line)
            };
            let ([a, b], [c, d]) = (of(u), of(v));
            [S::halves([&a, &c]), S::halves([&b, &d])]
        };
        let (before, from): ([&[S]; 2], usize) = match (&above, over) {
            (Some([u, v]), Some(over)) => ([u, v], over),
            _ => ([own[0], own[1]], at),
        };
        let [p1, p0] = two(before, from - 2 * stride);
        let [q0, q1] = two([own[0], own[1]], at);
        let Some([p0, q0]) = chroma::<S>(&[p1, p0, q0, q1], filters) else {
            return;
        };
        let put = |[u, v]: [&mut [S]; 2], at: usize, row: S::Row| {
            let row = S::out(row);
            for (plane, half) in [u, v].into_iter().zip(row.as_chunks::<8>().0) {
                *plane[at..].first_chunk_mut().expect("a line") = *half;
            }
        };
        let [u, v] = own;
        match (above, over) {
            (Some(above), Some(over)) => put(above, over - stride, p0),
            _ => put([&mut *u, &mut *v], at - stride, p0),
        }
        put([u, v], at, q0);
    }
    /// An upright one, 8 lines long. `HALF`: half as many, each of which stands for two.
    #[inline(always)]
    fn chroma_columns<S: Samples, const HALF: bool>(
        &self,
        [u, v]: [&mut [S]; 2],
        filters: &[Filter; 2],
    ) {
        // (Each of the four parts of the edge has two places in either plane.)
        let lines = if HALF { 4 } else { 8 };
        let of = |plane: &'_ [S]| -> [[S; 4]; 8] {
            let mut lines = Rows::<S, 4>::new(&plane[self.at - 2..], self.stride, lines);
            if HALF {
                let four: [&[S; 4]; 4] = lines.some().expect("four");
                std::array::from_fn(|y| *four[y / 2])
            } else {
                let eight: [&[S; 4]; 8] = lines.some().expect("eight");
                eight.map(|line| *line)
            }
        };
        let (one, two) = (of(u), of(v));
        let rows = std::array::from_fn(|y| if y < 8 { one[y] } else { two[y - 8] });
        let Some([p0, q0]) = chroma::<S>(&S::few_columns(rows), filters) else {
            return;
        };
        let rows = S::pairs(p0, q0);
        for (plane, rows) in [u, v].into_iter().zip(rows.as_chunks::<8>().0) {
            let out = RowsMut::<S, 2>::new(&mut plane[self.at - 1..], self.stride, lines);
            match HALF {
                true => out.put(&[rows[0], rows[2], rows[4], rows[6]]),
                false => out.put(rows),
            }
        }
    }
    /// The same where chroma has as many lines as luma: 16, one half after the other. (Two of the four parts of
    /// the edge, each twice as long.)
    fn chroma_columns_twice<S: Samples, const HALF: bool>(
        &self,
        [u, v]: [&mut [S]; 2],
        filters: &[Filter; 2],
    ) {
        for half in 0..2 {
            let cut = Self {
                at: self.at + half * self.stride * if HALF { 4 } else { 8 },
                ..*self
            };
            let filters = filters.map(|filter| {
                let [a, b] = [0, 1].map(|i| filter.limits[half * 2 + i]);
                Filter {
                    limits: [a, a, b, b],
                    ..filter
                }
            });
            cut.chroma_columns::<S, HALF>([&mut *u, &mut *v], &filters);
        }
    }
}
