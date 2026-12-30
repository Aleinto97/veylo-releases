//! A picture under way: its coding tree blocks row by row, each row made whole, then smoothed, and
//! handed over but for its lowest lines, which the row below still changes.
//!
//! Where a picture is divided into tiles, those side by side take turns, a row of each at a time: so
//! the lines still come from the top down.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use veylo_base::log;

use super::super::bands::{Band, Frame, Sample, Shape, Shelf};
use super::contexts::{fresh, Contexts, CONTEXTS};
use super::edges::Edges;
use super::edges::Smooth;
use super::inter::{Made, Weight, Work};
use super::motion::{Lists, Moves, Notes};
use super::offsets::Offsets;
use super::transform::{Block, Wide};
use super::tree::Unit;
use crate::bitstream::cabac::Cabac;
use crate::bitstream::hevc::{Pps, ScalingList, SliceSegmentHeader, SliceType, Sps};

/// The bits make no sense: the slice is damaged.
#[derive(Debug)]
pub(super) struct Damaged;
pub(super) type Done<T = ()> = Result<T, Damaged>;

/// What samples are kept in, and what they are reckoned with.
pub(super) trait Kind: Send + Sync + 'static {
    type S: Sample;
    type T: Wide;
}
/// 8 bits.
pub(super) struct Eight;
impl Kind for Eight {
    type S = u8;
    type T = i16;
}
/// Up to 12.
pub(super) struct Deep;
impl Kind for Deep {
    type S = u16;
    type T = i16;
}
/// Up to 16, or with more precision than the others.
pub(super) struct Deepest;
impl Kind for Deepest {
    type S = u16;
    type T = i32;
}

/// The bits of a sample, of luma and of chroma.
pub(super) fn depth_of(sps: &Sps) -> [u32; 2] {
    [
        8 + sps.bit_depth_luma_minus8,
        8 + sps.bit_depth_chroma_minus8,
    ]
}
/// How a picture of a sequence is kept.
pub(super) fn shape_of(sps: &Sps) -> Shape {
    let format = sps.chroma_array_type();
    Shape {
        wide: sps.pic_width_in_luma_samples as usize,
        high: sps.pic_height_in_luma_samples as usize,
        planes: if format == 0 { 1 } else { 3 },
        halved: match format {
            1 => [1, 1],
            2 => [1, 0],
            _ => [0, 0],
        },
        band: sps.ctb_log2_size_y().min(5),
        room: 0,
    }
}

/// The coding tree blocks in the order they are coded, and their tiles.
pub(super) struct Layout {
    pub columns: usize,
    pub rows: usize,
    /// Raster address of each block in coding order, and the way back.
    pub raster: Vec<u32>,
    pub order: Vec<u32>,
    /// By raster address.
    pub tile: Vec<u16>,
    /// Where the tiles begin, across and down, and where the last ones end.
    pub across: Vec<usize>,
    pub down: Vec<usize>,
}
impl Layout {
    pub fn new(sps: &Sps, pps: &Pps) -> Option<Self> {
        let columns = sps.pic_width_in_ctbs_y() as usize;
        let rows = sps.pic_height_in_ctbs_y() as usize;
        let bounds = |sizes: &[u32], whole: usize| {
            let mut at = vec![0usize];
            for s in sizes {
                at.push(at[at.len() - 1] + *s as usize + 1);
            }
            (at[at.len() - 1] == whole).then_some(at)
        };
        let (across, down) = if pps.tiles_enabled_flag {
            (
                bounds(&pps.column_width_minus1, columns)?,
                bounds(&pps.row_height_minus1, rows)?,
            )
        } else {
            (vec![0, columns], vec![0, rows])
        };
        let mut raster = Vec::with_capacity(columns * rows);
        let (mut order, mut tile) = (vec![0; columns * rows], vec![0; columns * rows]);
        let mut number = 0;
        for y in down.windows(2) {
            for x in across.windows(2) {
                for cy in y[0]..y[1] {
                    for cx in x[0]..x[1] {
                        let rs = cy * columns + cx;
                        order[rs] = raster.len() as u32;
                        tile[rs] = number;
                        raster.push(rs as u32);
                    }
                }
                number += 1;
            }
        }
        Some(Self {
            columns,
            rows,
            raster,
            order,
            tile,
            across,
            down,
        })
    }
}

/// What the coefficients are weighed with, by size, whether of an inter block, and colour, in raster
/// order.
pub(super) struct Factors {
    of4: [[[u8; 16]; 3]; 2],
    of8: [[[u8; 64]; 3]; 2],
    of16: Box<[[[u8; 256]; 3]; 2]>,
    of32: Box<[[[u8; 1024]; 3]; 2]>,
}
impl Factors {
    pub fn new(lists: &ScalingList) -> Self {
        let mut f = Self {
            of4: [[[0; 16]; 3]; 2],
            of8: [[[0; 64]; 3]; 2],
            of16: Box::new([[[0; 256]; 3]; 2]),
            of32: Box::new([[[0; 1024]; 3]; 2]),
        };
        let grown = |list: &[u8; 64], dc: u8, out: &mut [u8], n: usize| {
            let ratio = n / 8;
            for (y, row) in out.chunks_exact_mut(n).enumerate() {
                for (x, v) in row.iter_mut().enumerate() {
                    *v = list[y / ratio * 8 + x / ratio];
                }
            }
            out[0] = dc;
        };
        for (inter, c) in [0, 1].into_iter().flat_map(|i| [0, 1, 2].map(|c| (i, c))) {
            let list = inter * 3 + c;
            f.of4[inter][c].copy_from_slice(&lists.lists[0][list][..16]);
            f.of8[inter][c] = lists.lists[1][list];
            grown(
                &lists.lists[2][list],
                lists.dc[0][list],
                &mut f.of16[inter][c],
                16,
            );
            grown(
                &lists.lists[3][list],
                lists.dc[1][list],
                &mut f.of32[inter][c],
                32,
            );
        }
        f
    }
    pub fn of(&self, inter: bool, c: usize, log2: u32) -> &[u8] {
        let inter = usize::from(inter);
        match log2 {
            2 => &self.of4[inter][c],
            3 => &self.of8[inter][c],
            4 => &self.of16[inter][c],
            _ => &self.of32[inter][c],
        }
    }
}

/// How a slice weighs what it takes from other pictures.
pub(super) struct Weights {
    /// In parts of so many powers of two, for luma and for chroma.
    pub shift: [u32; 2],
    /// By list, by entry, and by plane.
    pub of: [Vec<[Weight; 3]>; 2],
}
impl Weights {
    pub fn new(header: &SliceSegmentHeader, sps: &Sps) -> Option<Self> {
        let table = header.pred_weight_table.as_ref()?;
        let shift = [
            table.luma_log2_weight_denom,
            table.chroma_log2_weight_denom().clamp(0, 7) as u32,
        ];
        let up = match sps.high_precision_offsets_enabled_flag {
            true => [0; 2],
            false => depth_of(sps).map(|depth| depth - 8),
        };
        let of = [0, 1].map(|list| {
            let entries = table.luma_offset[list].len();
            let each = (0..entries).map(|i| {
                let chroma = |c: usize| Weight {
                    by: (1 << shift[1]) + i32::from(table.delta_chroma_weight[list][i][c]),
                    offset: i32::from(table.chroma_offset[list][i][c]) << up[1],
                };
                [
                    Weight {
                        by: (1 << shift[0]) + i32::from(table.delta_luma_weight[list][i]),
                        offset: i32::from(table.luma_offset[list][i]) << up[0],
                    },
                    chroma(0),
                    chroma(1),
                ]
            });
            each.collect()
        });
        Some(Self { shift, of })
    }
}

/// A slice: what its segments share.
pub(super) struct Slice<K: Kind> {
    pub header: SliceSegmentHeader,
    pub lists: Lists<K>,
    pub weights: Option<Weights>,
    /// Nothing it is made from is shown after it.
    pub nothing_later: bool,
    /// The quantiser it begins with.
    pub qp: i32,
    first: Contexts,
    pub smooth: Smooth,
}
impl<K: Kind> Slice<K> {
    pub fn new(
        header: SliceSegmentHeader,
        lists: Lists<K>,
        order: i32,
        sps: &Sps,
        pps: &Pps,
    ) -> Self {
        let qp = 26 + pps.init_qp_minus26 + header.slice_qp_delta.clamp(-128, 128);
        let kind = match (header.slice_type, header.cabac_init_flag) {
            (SliceType::I, _) => 0,
            (SliceType::P, false) | (SliceType::B, true) => 1,
            _ => 2,
        };
        Self {
            weights: Weights::new(&header, sps),
            nothing_later: lists.iter().flatten().all(|r| r.order <= order),
            qp,
            first: fresh(kind, qp),
            smooth: Smooth::new(&header, pps, sps),
            header,
            lists,
        }
    }
}

/// A segment of a slice, and its bytes without those that keep start codes out of them.
pub(super) struct Segment {
    /// Which slice it belongs to.
    pub slice: usize,
    /// Its first coding tree block, in coding order.
    pub first: usize,
    pub dependent: bool,
    pub data: Vec<u8>,
    /// Where its parts begin in `data`: the first one, and what the header tells of the others.
    pub parts: Vec<usize>,
}

/// All of a picture that is known before it is made.
pub(super) struct Plan<K: Kind> {
    pub sps: Arc<Sps>,
    pub pps: Arc<Pps>,
    pub layout: Arc<Layout>,
    pub factors: Option<Arc<Factors>>,
    pub slices: Vec<Slice<K>>,
    /// In coding order.
    pub segments: Vec<Segment>,
    /// When it is shown, against the others.
    pub order: i32,
    /// The edges of its blocks are smoothed as the stream wants it.
    pub smooth: bool,
    /// What stands in for a part nobody can read.
    pub spare: Option<Arc<Frame<K::S, Notes>>>,
}

/// A stretch of a segment in one tile.
struct Stretch {
    segment: usize,
    first: usize,
    /// Which byte of the segment it begins with.
    byte: usize,
    /// It is where the segment begins.
    opens: bool,
}

/// Who reads the bits of a tile, from one row to the next.
pub(super) struct Reader<'a> {
    pub cabac: Cabac<'a>,
    pub ctx: Contexts,
    /// How large the last coefficients were, by kind of block (persistent_rice_adaptation).
    pub rice: [u8; 4],
    /// The contexts as they were after the second block of the row above (wavefronts).
    row: Option<(Contexts, [u8; 4])>,
    pub slice: usize,
    /// The quantiser of the last block.
    pub last_qp: i32,
    /// What chroma's quantisers are moved by, for each plane.
    pub chroma_offsets: [i32; 2],
    /// There is more to read.
    reading: bool,
    stretches: std::vec::IntoIter<Stretch>,
    next: Option<Stretch>,
}
impl Default for Reader<'_> {
    fn default() -> Self {
        Self {
            cabac: Cabac::new(&[], 0),
            ctx: [0; CONTEXTS],
            rice: [0; 4],
            row: None,
            slice: 0,
            last_qp: 0,
            chroma_offsets: [0; 2],
            reading: false,
            stretches: Vec::new().into_iter(),
            next: None,
        }
    }
}

/// What is known of a coding tree block.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Ctb {
    /// Its slice, from 1 on; 0 while it is not made.
    pub slice: u16,
    pub offsets: [Offsets; 3],
    /// Some of its samples are to stay as they are.
    pub plain: bool,
}

/// Fills a block of `wide` x `high` places of a plane, whose lines lie `stride` apart: `plane` begins
/// with its first one.
#[inline(always)]
pub(super) fn fill<T: Copy>(plane: &mut [T], stride: usize, (wide, high): (usize, usize), v: T) {
    /// With a width known beforehand a line is one or two instructions.
    #[inline(always)]
    fn lines<T: Copy, const W: usize>(plane: &mut [T], stride: usize, high: usize, v: T) {
        for line in plane.chunks_mut(stride).take(high) {
            if let Some(line) = line.first_chunk_mut::<W>() {
                *line = [v; W];
            }
        }
    }
    match wide {
        1 => lines::<T, 1>(plane, stride, high, v),
        2 => lines::<T, 2>(plane, stride, high, v),
        4 => lines::<T, 4>(plane, stride, high, v),
        8 => lines::<T, 8>(plane, stride, high, v),
        16 => lines::<T, 16>(plane, stride, high, v),
        _ => {
            for line in plane.chunks_mut(stride).take(high) {
                line[..wide].fill(v);
            }
        }
    }
}

/// What of the neighbours of a coding tree block may be looked at: those of its slice and tile.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Near {
    pub left: bool,
    pub up: bool,
    pub corner: bool,
    pub right: bool,
}

/// What one thread needs for a picture, kept for the next one.
pub(super) struct Own<K: Kind> {
    /// The row at hand and the one above it, each with one line more at the top: the lowest one of
    /// the row above, from before anything smoothed it, as the prediction inside the picture wants it.
    pub now: Band<K::S>,
    pub before: Band<K::S>,
    /// Those lowest lines, for the row to come.
    below: Band<K::S>,
    pub moves: Moves,
    /// What the filter asks about the blocks of 4 x 4 of the row, after those of the lowest line
    /// above ([`super::tree::mark`]).
    pub marks: Vec<u8>,
    /// Where the filter has something to do.
    pub edges: Edges,
    /// The modes of their prediction.
    pub modes: Vec<u8>,
    /// The blocks of 8 x 8 of the row, after those of the lowest line above.
    pub units: Vec<Unit>,
    pub ctbs: Vec<Ctb>,
    /// Which blocks of 8 x 8 of the picture are to stay as they are, if any may.
    pub plain: Vec<bool>,
    pub coefficients: Box<Block<K::T>>,
    /// What luma adds, for the chroma that is likened to it.
    pub luma: Box<Block<K::T>>,
    pub made: Box<[Made<K::T>; 2]>,
    pub work: Box<Work<K::S, K::T>>,
}
impl<K: Kind> Default for Own<K> {
    fn default() -> Self {
        let zero = K::T::default();
        Self {
            now: Default::default(),
            before: Default::default(),
            below: Default::default(),
            moves: Moves::default(),
            marks: Vec::new(),
            edges: Edges::default(),
            modes: Vec::new(),
            units: Vec::new(),
            ctbs: Vec::new(),
            plain: Vec::new(),
            coefficients: Box::new([zero; 1024]),
            luma: Box::new([zero; 1024]),
            made: Box::new([[[zero; 64]; 64]; 2]),
            work: Box::default(),
        }
    }
}

pub(super) struct Maker<'a, K: Kind> {
    pub frame: &'a Frame<K::S, Notes>,
    pub plan: &'a Plan<K>,
    pub sps: &'a Sps,
    pub pps: &'a Pps,
    pub layout: &'a Layout,
    pub own: &'a mut Own<K>,
    shelf: &'a Shelf<K::S>,
    stop: &'a AtomicBool,
    pub depth: [u32; 2],
    /// The largest sample, of luma and of chroma.
    pub top: [i32; 2],
    pub planes: usize,
    pub halved: [u32; 2],
    /// The sides of a coding tree block and of the smallest coding block, as powers of two.
    pub ctb: u32,
    pub min_cb: u32,
    /// Of the picture, in coding tree blocks, and of its luma.
    pub columns: usize,
    pub rows: usize,
    pub wide: i32,
    pub high: i32,
    /// Blocks to a row, of 4 x 4, 8 x 8 and 16 x 16.
    pub w4: usize,
    pub w8: usize,
    pub w16: usize,
    /// Samples to a line of the row at hand, of each plane.
    pub stride: [usize; 3],
    pub order: i32,
    /// None of its blocks is taken from another picture.
    pub all_still: bool,
    /// There are edges of slices or tiles across which no filter reaches.
    pub divided: bool,
    /// What only professional cameras' profiles have is switched on.
    pub more: bool,

    pub reader: Reader<'a>,
    /// The row at hand, and the block in it: its first sample, and who stands around it.
    pub row: usize,
    pub x0: i32,
    pub y0: i32,
    pub at: usize,
    pub near: Near,
    /// Its edges to the left and above are smoothed.
    pub edges: [bool; 2],
    pub cu: super::tree::Cu,
    pub group: super::tree::Group,

    /// What is handed over: lines of luma that are done, and the band they are in.
    done: usize,
    band: Option<Band<K::S>>,
    /// Some block was not to be read.
    borrowed: bool,
}

impl<'a, K: Kind> Maker<'a, K> {
    pub fn new(
        frame: &'a Frame<K::S, Notes>,
        plan: &'a Plan<K>,
        own: &'a mut Own<K>,
        shelf: &'a Shelf<K::S>,
        stop: &'a AtomicBool,
    ) -> Self {
        let sps = &*plan.sps;
        let shape = frame.shape;
        let ctb = sps.ctb_log2_size_y();
        let (columns, rows) = (plan.layout.columns, plan.layout.rows);
        let depth = depth_of(sps);
        // (A block may be written to a little beyond its right side.)
        let stride = [0, 1, 2].map(|c| ((columns << ctb) >> shape.halved(c)[0]) + 16);
        let (w4, side) = (columns << (ctb - 2), 1usize << ctb);
        let fit = |rows: &mut Band<K::S>, lines: usize, one: usize| {
            for (c, plane) in rows.iter_mut().enumerate() {
                let lines = (lines >> shape.halved(c)[1]) + one;
                plane.resize(
                    if c < shape.planes {
                        lines * stride[c]
                    } else {
                        0
                    },
                    K::S::default(),
                );
            }
        };
        fit(&mut own.now, side, 1);
        fit(&mut own.before, side, 1);
        fit(&mut own.below, 0, 1);
        let of4 = w4 * (side / 4 + 1);
        for (room, long) in [(&mut own.marks, of4), (&mut own.modes, of4)] {
            room.clear();
            room.resize(long, 0);
        }
        own.moves.clear(of4);
        own.edges.clear(columns, ctb);
        own.units.clear();
        own.units.resize(w4 / 2 * (side / 8 + 1), Unit::default());
        own.ctbs.clear();
        own.ctbs.resize(columns * rows, Ctb::default());
        let pps = &*plan.pps;
        let some_plain = pps.transquant_bypass_enabled_flag || sps.pcm_loop_filter_disabled_flag;
        own.plain.clear();
        if some_plain {
            own.plain.resize(w4 / 2 * (rows * side / 8), false);
        }
        let still = |slice: &Slice<K>| slice.header.slice_type.is_intra();
        let slices = &plan.slices;
        let closed = |slice: &Slice<K>| !slice.header.slice_loop_filter_across_slices_enabled_flag;
        Self {
            frame,
            plan,
            sps,
            pps,
            layout: &plan.layout,
            own,
            shelf,
            stop,
            depth,
            top: depth.map(|depth| (1 << depth) - 1),
            planes: shape.planes,
            halved: shape.halved,
            ctb,
            min_cb: sps.min_cb_log2_size_y(),
            columns,
            rows,
            wide: shape.wide as i32,
            high: shape.high as i32,
            w4,
            w8: w4 / 2,
            w16: w4.div_ceil(4),
            stride,
            order: plan.order,
            all_still: slices.iter().all(still),
            divided: slices.len() > 1 && slices.iter().any(closed)
                || pps.tiles_enabled_flag && !pps.loop_filter_across_tiles_enabled_flag,
            more: sps.sps_range_extension_flag || pps.pps_range_extension_flag,
            reader: Reader::default(),
            row: 0,
            x0: 0,
            y0: 0,
            at: 0,
            near: Near::default(),
            edges: [false; 2],
            cu: Default::default(),
            group: Default::default(),
            done: 0,
            band: None,
            borrowed: false,
        }
    }
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    /// The slice at hand.
    pub fn slice(&self) -> &'a Slice<K> {
        &self.plan.slices[self.reader.slice]
    }
    /// The slice of a coding tree block, if it has one.
    pub fn slice_of(&self, ctb: usize) -> Option<&'a Slice<K>> {
        let slice = usize::from(self.own.ctbs[ctb].slice).checked_sub(1)?;
        self.plan.slices.get(slice)
    }

    /// All of a picture. Says whether every block of it could be read.
    pub fn make(mut self) -> bool {
        let layout = self.layout;
        for down in layout.down.windows(2) {
            // Those side by side take turns.
            let mut readers: Vec<Reader<'a>> = layout
                .across
                .windows(2)
                .map(|across| self.reader_of(across[0]..across[1], down[0]..down[1]))
                .collect();
            for row in down[0]..down[1] {
                if self.stopped() {
                    return false;
                }
                self.row = row;
                self.y0 = (row << self.ctb) as i32;
                for (reader, across) in readers.iter_mut().zip(layout.across.windows(2)) {
                    std::mem::swap(&mut self.reader, reader);
                    for x in across[0]..across[1] {
                        self.block(x, x == across[0], row == down[0]);
                    }
                    std::mem::swap(&mut self.reader, reader);
                }
                self.finish_row();
            }
        }
        !self.borrowed
    }

    /// Who reads a tile: which segments have a part in it, and where that begins.
    fn reader_of(&self, across: Range<usize>, down: Range<usize>) -> Reader<'a> {
        let layout = self.layout;
        let first = layout.order[down.start * self.columns + across.start] as usize;
        let last = first + across.len() * down.len();
        let mut stretches = Vec::new();
        for (i, segment) in self.plan.segments.iter().enumerate() {
            let end = match self.plan.segments.get(i + 1) {
                Some(next) => next.first,
                None => layout.raster.len(),
            };
            if segment.first >= last || end <= first {
                continue;
            }
            let opens = segment.first >= first;
            let byte = if opens {
                segment.parts.first()
            } else {
                segment.parts.get(self.parts_before(segment.first, first))
            };
            if let Some(byte) = byte {
                stretches.push(Stretch {
                    segment: i,
                    first: segment.first.max(first),
                    byte: *byte,
                    opens,
                });
            }
        }
        let mut stretches = stretches.into_iter();
        Reader {
            next: stretches.next(),
            stretches,
            ..Reader::default()
        }
    }
    /// How many parts a segment that begins at `from` has before the tile that begins at `to`: one
    /// for each tile, or for each row of one.
    fn parts_before(&self, from: usize, to: usize) -> usize {
        let layout = self.layout;
        let [first, last] =
            [from, to].map(|at| usize::from(layout.tile[layout.raster[at] as usize]));
        if !self.pps.entropy_coding_sync_enabled_flag {
            return last - first;
        }
        let side_by_side = layout.across.len() - 1;
        let down = |tile: usize| &layout.down[tile / side_by_side..];
        let rows: usize = (first..last)
            .map(|tile| down(tile)[1] - down(tile)[0])
            .sum();
        rows - (layout.raster[from] as usize / self.columns - down(first)[0])
    }

    /// One coding tree block, read or borrowed. `opens`: it is the first one of its tile in this row;
    /// `on_top`: the row is the tile's first one.
    fn block(&mut self, x: usize, opens: bool, on_top: bool) {
        self.x0 = (x << self.ctb) as i32;
        self.at = self.row * self.columns + x;
        let order = self.layout.order[self.at] as usize;
        while let Some(next) = self.reader.next.take_if(|next| next.first <= order) {
            if next.first == order {
                self.begin(&next, opens, on_top);
            }
            self.reader.next = self.reader.stretches.next();
        }
        if self.reader.reading {
            if opens && !on_top {
                self.begin_row();
            }
            self.look_around(opens);
            if self.read(opens, order).is_ok() {
                return;
            }
            log::debug!("HEVC: a slice is damaged");
            self.reader.reading = false;
        }
        self.borrow();
    }
    /// The stretch of a segment begins with the block at hand (9.3.1).
    fn begin(&mut self, stretch: &Stretch, opens: bool, on_top: bool) {
        let plan = self.plan;
        let segment = &plan.segments[stretch.segment];
        let slice = &plan.slices[segment.slice];
        let reader = &mut self.reader;
        reader.cabac = Cabac::new(&segment.data, stretch.byte);
        reader.slice = segment.slice;
        reader.reading = true;
        let new_tile = opens && on_top;
        if new_tile || !segment.dependent || !stretch.opens {
            (reader.ctx, reader.rice) = (slice.first, [0; 4]);
            reader.last_qp = slice.qp;
        }
        reader.chroma_offsets = [0; 2];
        // (What a dependent one goes on with is what the one before it left here. Where a row
        // begins, `begin_row` has the last word.)
    }
    /// A row of the tile begins: with wavefronts, as the second block of the one above it left off.
    fn begin_row(&mut self) {
        if !self.pps.entropy_coding_sync_enabled_flag {
            return;
        }
        let slice = self.slice();
        let there = self.same(self.at.wrapping_sub(self.columns).wrapping_add(1))
            && self.at % self.columns + 1 < self.columns;
        let reader = &mut self.reader;
        (reader.ctx, reader.rice) = match reader.row {
            Some(row) if there => row,
            _ => (slice.first, [0; 4]),
        };
        reader.last_qp = slice.qp;
    }
    /// Whether another block is one of the slice and of the tile at hand.
    fn same(&self, other: usize) -> bool {
        let ctbs = &self.own.ctbs;
        other < self.at
            && usize::from(ctbs[other].slice) == self.reader.slice + 1
            && self.layout.tile[other] == self.layout.tile[self.at]
    }
    fn look_around(&mut self, opens: bool) {
        let (at, columns) = (self.at, self.columns);
        let x = at % columns;
        let up = self.row > 0;
        self.near = Near {
            left: x > 0 && !opens && self.same(at - 1),
            up: up && self.same(at - columns),
            corner: up && x > 0 && self.same(at - columns - 1),
            right: up && x + 1 < columns && self.same(at - columns + 1),
        };
        let slice = self.slice();
        let across = |other: usize| {
            let tiles = self.pps.loop_filter_across_tiles_enabled_flag
                || self.layout.tile[other] == self.layout.tile[at];
            let own = usize::from(self.own.ctbs[other].slice) == self.reader.slice + 1;
            tiles && (own || slice.header.slice_loop_filter_across_slices_enabled_flag)
        };
        self.edges = [x > 0 && across(at - 1), up && across(at - columns)];
    }
    fn read(&mut self, opens: bool, order: usize) -> Done {
        self.own.ctbs[self.at].slice = self.reader.slice as u16 + 1;
        self.tree()?;
        if self.reader.cabac.overrun() {
            return Err(Damaged);
        }
        let end = self.reader.cabac.terminate();
        let layout = self.layout;
        let wavefront = self.pps.entropy_coding_sync_enabled_flag;
        let x = self.at % self.columns;
        // (The second one of the row in its tile.)
        if wavefront && !opens && (x < 2 || layout.tile[self.at - 2] != layout.tile[self.at]) {
            self.reader.row = Some((self.reader.ctx, self.reader.rice));
        }
        if end {
            self.reader.reading = false;
            return Ok(());
        }
        let next = *layout.raster.get(order + 1).ok_or(Damaged)? as usize;
        if layout.tile[next] != layout.tile[self.at] {
            // It goes on in another tile, whose reader knows where.
            self.reader.reading = false;
        } else if wavefront && next / self.columns != self.row {
            // A part ends here, and the next begins at a whole byte.
            if !self.reader.cabac.terminate() {
                return Err(Damaged);
            }
            let cabac = &self.reader.cabac;
            self.reader.cabac = Cabac::new(cabac.data(), cabac.byte_pos());
        }
        Ok(())
    }

    /// The row at hand is made: it is smoothed, and what no other row changes any more goes to the
    /// picture.
    fn finish_row(&mut self) {
        self.frame.give_note(self.row, self.note_motion());
        let side = 1usize << self.ctb;
        for c in 0..self.planes {
            let (stride, lines) = (self.stride[c], side >> self.halved_of(c)[1]);
            self.own.below[c].copy_from_slice(&self.own.now[c][lines * stride..][..stride]);
        }
        let last = self.row + 1 == self.rows;
        // The filters reach up to seven lines (the edge at the top of the row below, and beyond it
        // whoever looks at a neighbour).
        let whole = self.high as usize;
        let done = match (last, self.plan.smooth) {
            (true, _) => whole,
            (false, true) => (self.row + 1) * side - 8,
            (false, false) => (self.row + 1) * side,
        };
        if self.plan.smooth {
            self.smooth_row();
        }
        self.hand_over(done);
        let own = &mut *self.own;
        std::mem::swap(&mut own.now, &mut own.before);
        for (now, below) in own.now.iter_mut().zip(&own.below) {
            now[..below.len()].copy_from_slice(below);
        }
        // What the row below asks of this one lies in its lowest blocks.
        let (w4, h4) = (self.w4, side / 4);
        own.marks.copy_within(h4 * w4.., 0);
        own.marks[w4..].fill(0);
        own.edges.clear(self.columns, self.ctb);
        if !self.all_still {
            own.moves.next_row(h4 * w4, w4);
        }
        own.units.copy_within(h4 / 2 * self.w8.., 0);
    }
    pub fn halved_of(&self, c: usize) -> [u32; 2] {
        if c == 0 {
            [0; 2]
        } else {
            self.halved
        }
    }

    /// Writes the lines up to `to` (of luma) to the picture, through the last filter.
    fn hand_over(&mut self, to: usize) {
        let band = 1usize << self.frame.shape.band;
        while self.done < to {
            let first = self.done / band * band;
            let to = to.min(first + band);
            let mut lines = match self.band.take() {
                Some(lines) => lines,
                None => self.shelf.take(self.frame.shape),
            };
            for (c, plane) in lines.iter_mut().enumerate().take(self.planes) {
                let halved = self.halved_of(c)[1];
                let up = (1 << halved) - 1;
                let [first, from, to] = [first, self.done, to].map(|line| (line + up) >> halved);
                let wide = self.frame.shape.wide(c);
                let out = &mut plane[(from - first) * wide..(to - first) * wide];
                self.offset_lines(c, from, out);
            }
            self.done = to;
            if to == first + band || to == self.high as usize {
                self.frame.give(first / band, lines);
            } else {
                self.band = Some(lines);
            }
        }
    }

    /// A block nobody can read is what was there in another picture.
    fn borrow(&mut self) {
        self.borrowed = true;
        self.own.ctbs[self.at] = Ctb::default();
        let side = 1usize << self.ctb;
        for c in 0..self.planes {
            let halved = self.halved_of(c);
            let (x, y) = (self.x0 as usize >> halved[0], self.y0 as usize >> halved[1]);
            let shape = self.frame.shape;
            let wide = (side >> halved[0]).min(shape.wide(c) - x);
            let high = (side >> halved[1]).min(shape.high(c) - y);
            for line in 0..high {
                let out = &mut self.own.now[c][(line + 1) * self.stride[c] + x..][..wide];
                match &self.plan.spare {
                    Some(from) => out.copy_from_slice(&from.line(c, y + line)[x..][..wide]),
                    None => out.fill(K::S::of(1 << (self.depth[usize::from(c > 0)] - 1))),
                }
            }
        }
        let (x4, x8, side4) = (self.x0 as usize >> 2, self.x0 as usize >> 3, side / 4);
        for y in 0..side4 {
            let row = (y + 1) * self.w4 + x4..(y + 1) * self.w4 + x4 + side4;
            self.own.marks[row.clone()].fill(0);
            self.own.moves.cells[row].fill(0);
        }
        for y in 0..side4 / 2 {
            let row = (y + 1) * self.w8 + x8;
            self.own.units[row..row + side4 / 2].fill(Unit::default());
        }
        let column = self.at % self.columns;
        self.own.edges.clear_block(column, self.columns, self.ctb);
    }
}
