//! The coding tree of an I slice (7.3.8): what the bits say, block by block, and the samples made of
//! it at once. A block is made from its neighbours before any filter, so without the filters the
//! picture is still exact but for the smoothing of its block edges.

use super::contexts::*;
use super::tables::{chroma_qp, sub_blocks, LEVEL_SCALE, SCAN4};
use super::transform::{inverse_dct, inverse_dst, Block};
use crate::bitstream::cabac::Cabac;
use crate::bitstream::hevc::{Pps, ScalingList, SliceSegmentHeader, Sps};

/// The bits make no sense: the slice is damaged.
#[derive(Debug)]
pub(super) struct Damaged;
type Done<T = ()> = Result<T, Damaged>;

/// The coding tree blocks in the order they are coded, and their tiles.
pub(super) struct Layout {
    pub columns: usize,
    /// Raster address of each block in coding order, and the way back.
    raster: Vec<u32>,
    order: Vec<u32>,
    /// By raster address.
    tile: Vec<u16>,
    /// The first column of the tile a column is in.
    tile_start: Vec<u32>,
}
impl Layout {
    pub fn new(sps: &Sps, pps: &Pps) -> Option<Self> {
        let ctb = sps.log2_min_luma_coding_block_size_minus3
            + 3
            + sps.log2_diff_max_min_luma_coding_block_size;
        let count = |v: u32| (v as usize).div_ceil(1 << ctb);
        let columns = count(sps.pic_width_in_luma_samples);
        let rows = count(sps.pic_height_in_luma_samples);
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
        let mut lay = Self {
            columns,
            raster: Vec::with_capacity(columns * rows),
            order: vec![0; columns * rows],
            tile: vec![0; columns * rows],
            tile_start: vec![0; columns],
        };
        let mut tile = 0;
        for y in down.windows(2) {
            for x in across.windows(2) {
                for cy in y[0]..y[1] {
                    for cx in x[0]..x[1] {
                        let rs = cy * columns + cx;
                        lay.order[rs] = lay.raster.len() as u32;
                        lay.tile[rs] = tile;
                        lay.tile_start[cx] = x[0] as u32;
                        lay.raster.push(rs as u32);
                    }
                }
                tile += 1;
            }
        }
        Some(lay)
    }
    pub fn blocks(&self) -> usize {
        self.raster.len()
    }
}

/// The scaling factors of the intra blocks, by size and colour, in raster order.
pub(super) struct Factors {
    of4: [[u8; 16]; 3],
    of8: [[u8; 64]; 3],
    of16: Box<[[u8; 256]; 3]>,
    of32: Box<[u8; 1024]>,
}
impl Factors {
    pub fn new(lists: &ScalingList) -> Self {
        let mut f = Self {
            of4: [[0; 16]; 3],
            of8: [[0; 64]; 3],
            of16: Box::new([[0; 256]; 3]),
            of32: Box::new([0; 1024]),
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
        for c in 0..3 {
            f.of4[c].copy_from_slice(&lists.lists[0][c][..16]);
            f.of8[c] = lists.lists[1][c];
            grown(&lists.lists[2][c], lists.dc[0][c], &mut f.of16[c], 16);
        }
        grown(&lists.lists[3][0], lists.dc[1][0], &mut f.of32[..], 32);
        f
    }
    fn of(&self, c: usize, log2: u32) -> &[u8] {
        match log2 {
            2 => &self.of4[c],
            3 => &self.of8[c],
            4 => &self.of16[c],
            _ => &self.of32[..],
        }
    }
}

/// A picture while it is made.
pub(super) struct Picture {
    pub width: usize,
    pub height: usize,
    pub planes: [Vec<u16>; 3],
    /// Samples to a row of each plane.
    pub stride: [usize; 3],
    /// Bits to a sample: luma, chroma.
    pub depth: [u32; 2],
    /// Which slice and tile each 4 x 4 block belongs to, 0 while it is not made: a block may look
    /// at a neighbour only when both are the same.
    region: Vec<u16>,
    /// The same of the coding tree blocks, from their first bit on.
    ctb_region: Vec<u16>,
    /// The prediction mode of each 4 x 4 block.
    modes: Vec<u8>,
    /// How deep each 8 x 8 block lies in its tree, and its quantiser.
    deep: Vec<u8>,
    qp: Vec<i8>,
    w4: usize,
    w8: usize,
    pub regions: u16,
    /// Coding tree blocks made so far.
    pub made: usize,
}
impl Picture {
    pub fn new(sps: &Sps, blocks: usize) -> Self {
        let width = sps.pic_width_in_luma_samples as usize;
        let height = sps.pic_height_in_luma_samples as usize;
        let (w4, h4) = (width.div_ceil(4), height.div_ceil(4));
        let (w8, h8) = (width.div_ceil(8), height.div_ceil(8));
        let chroma = vec![0; (width / 2) * (height / 2)];
        Self {
            width,
            height,
            planes: [vec![0; width * height], chroma.clone(), chroma],
            stride: [width, width / 2, width / 2],
            depth: [
                8 + sps.bit_depth_luma_minus8,
                8 + sps.bit_depth_chroma_minus8,
            ],
            region: vec![0; w4 * h4],
            ctb_region: vec![0; blocks],
            modes: vec![1; w4 * h4],
            deep: vec![0; w8 * h8],
            qp: vec![0; w8 * h8],
            w4,
            w8,
            regions: 0,
            made: 0,
        }
    }
    fn depth_of(&self, c: usize) -> u32 {
        self.depth[usize::from(c > 0)]
    }
}

/// What one slice segment leaves for the dependent one after it.
pub(super) struct Carried {
    contexts: Contexts,
    /// Of the second block of the row above (wavefronts).
    row: Option<Contexts>,
    qp: i32,
}

#[derive(Clone, Copy, Default)]
struct Unit {
    /// Four luma predictions instead of one.
    parted: bool,
    /// Neither transformed nor quantised.
    plain: bool,
    chroma_mode: u8,
}

pub(super) struct Tree<'a> {
    pub sps: &'a Sps,
    pub pps: &'a Pps,
    pub lay: &'a Layout,
    pub factors: Option<&'a Factors>,
    pub pic: &'a mut Picture,
    header: &'a SliceSegmentHeader,
    cabac: Cabac<'a>,
    ctx: Contexts,
    row: Option<Contexts>,
    region: u16,
    slice_qp: i32,
    ctb_log2: u32,
    min_cb_log2: u32,
    group_log2: u32,
    /// The coding tree block under way, and which of its neighbours it may look at.
    cx: usize,
    cy: usize,
    left: bool,
    up: bool,
    last_qp: i32,
    predicted_qp: i32,
    delta_coded: bool,
    delta: i32,
    qp: [i32; 3],
    unit: Unit,
    coeffs: Box<Block>,
}

const CTX_4X4: [u8; 16] = [0, 1, 4, 5, 2, 3, 4, 5, 6, 6, 8, 8, 7, 7, 8, 8];
/// The significance context by the sub-blocks to the right and below, and by place (y * 4 + x).
const NEAR: [[u8; 16]; 4] = [
    [2, 1, 1, 0, 1, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0],
    [2, 2, 2, 2, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0],
    [2, 1, 0, 0, 2, 1, 0, 0, 2, 1, 0, 0, 2, 1, 0, 0],
    [2; 16],
];

impl<'a> Tree<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        sps: &'a Sps,
        pps: &'a Pps,
        lay: &'a Layout,
        factors: Option<&'a Factors>,
        pic: &'a mut Picture,
        header: &'a SliceSegmentHeader,
    ) -> Self {
        let min_cb_log2 = sps.log2_min_luma_coding_block_size_minus3 + 3;
        let ctb_log2 = min_cb_log2 + sps.log2_diff_max_min_luma_coding_block_size;
        Self {
            sps,
            pps,
            lay,
            factors,
            pic,
            header,
            cabac: Cabac::new(&[], 0),
            ctx: [0; CONTEXTS],
            row: None,
            region: 0,
            slice_qp: 26 + pps.init_qp_minus26 + header.slice_qp_delta,
            ctb_log2,
            min_cb_log2,
            group_log2: ctb_log2 - pps.diff_cu_qp_delta_depth.min(ctb_log2 - 3),
            cx: 0,
            cy: 0,
            left: false,
            up: false,
            last_qp: 0,
            predicted_qp: 0,
            delta_coded: false,
            delta: 0,
            qp: [0; 3],
            unit: Unit::default(),
            coeffs: Box::new([0; 1024]),
        }
    }

    /// Makes the blocks of the slice segment whose data begins at `start` of `data`.
    pub fn run(&mut self, data: &'a [u8], start: usize, before: Option<Carried>) -> Done<Carried> {
        let lay = self.lay;
        let wavefront = self.pps.entropy_coding_sync_enabled_flag;
        let first = self.header.slice_segment_address as usize;
        let mut at = *lay.order.get(first).ok_or(Damaged)? as usize;
        self.cabac = Cabac::new(data, start);
        let dependent = self.header.dependent_slice_segment_flag;
        self.last_qp = self.slice_qp;
        let mut carried = None;
        if dependent {
            let before = before.ok_or(Damaged)?;
            (self.last_qp, self.row) = (before.qp, before.row);
            carried = Some(before.contexts);
        } else {
            self.pic.regions = self.pic.regions.checked_add(1).ok_or(Damaged)?;
        }
        self.region = self.pic.regions;
        let mut opening = true;
        loop {
            let rs = lay.raster[at] as usize;
            (self.cx, self.cy) = (rs % lay.columns, rs / lay.columns);
            let new_tile = at == 0 || lay.tile[rs] != lay.tile[lay.raster[at - 1] as usize];
            let new_row = wavefront && self.cx == lay.tile_start[self.cx] as usize;
            if new_tile && !(opening && !dependent) {
                self.pic.regions = self.pic.regions.checked_add(1).ok_or(Damaged)?;
                self.region = self.pic.regions;
            }
            let same = |pic: &Picture, rs: usize| pic.ctb_region[rs] == self.region;
            self.left = self.cx > 0 && same(self.pic, rs - 1);
            self.up = self.cy > 0 && same(self.pic, rs - lay.columns);
            if opening || new_tile || new_row {
                let beside = self.cy > 0
                    && self.cx + 1 < lay.columns
                    && same(self.pic, rs - lay.columns + 1);
                self.ctx = match (self.row, carried.take()) {
                    (Some(row), _) if new_row && !new_tile && beside => row,
                    (_, Some(before)) if opening && !new_tile && !new_row => before,
                    _ => fresh(self.slice_qp),
                };
                if new_tile || new_row {
                    self.last_qp = self.slice_qp;
                }
                opening = false;
            }
            self.pic.ctb_region[rs] = self.region;
            self.ctb()?;
            self.pic.made += 1;
            if self.cabac.overrun() {
                return Err(Damaged);
            }
            let end = self.cabac.terminate();
            if wavefront && self.cx == lay.tile_start[self.cx] as usize + 1 {
                self.row = Some(self.ctx);
            }
            if end {
                return Ok(Carried {
                    contexts: self.ctx,
                    row: self.row,
                    qp: self.last_qp,
                });
            }
            at += 1;
            let next = *lay.raster.get(at).ok_or(Damaged)? as usize;
            let column = next % lay.columns;
            if lay.tile[next] != lay.tile[rs]
                || wavefront && column == lay.tile_start[column] as usize
            {
                // A sub-stream ends here, and the next begins at a whole byte.
                if !self.cabac.terminate() {
                    return Err(Damaged);
                }
                self.cabac = Cabac::new(data, self.cabac.byte_pos());
            }
        }
    }

    #[inline(always)]
    fn bin(&mut self, ctx: usize) -> bool {
        self.cabac.bin(&mut self.ctx[ctx])
    }

    fn ctb(&mut self) -> Done {
        let h = self.header;
        if h.slice_sao_luma_flag || h.slice_sao_chroma_flag {
            self.skip_offsets();
        }
        let (x, y) = (self.cx << self.ctb_log2, self.cy << self.ctb_log2);
        self.quadtree(x, y, self.ctb_log2, 0)
    }

    /// The offsets of the last filter are read past: they only smooth.
    fn skip_offsets(&mut self) {
        if self.left && self.bin(SAO_MERGE) || self.up && self.bin(SAO_MERGE) {
            return;
        }
        let mut kind = 0;
        for c in 0..3 {
            let on = if c == 0 {
                self.header.slice_sao_luma_flag
            } else {
                self.header.slice_sao_chroma_flag
            };
            if !on {
                continue;
            }
            if c < 2 {
                kind = u8::from(self.bin(SAO_TYPE));
                if kind == 1 && self.cabac.bypass() {
                    kind = 2;
                }
            }
            if kind == 0 {
                continue;
            }
            let most = (1u32 << (self.pic.depth_of(c).min(10) - 5)) - 1;
            let mut given = 0;
            for _ in 0..4 {
                let mut v = 0;
                while v < most && self.cabac.bypass() {
                    v += 1;
                }
                given += u32::from(v > 0);
            }
            if kind == 1 {
                self.cabac.bypass_bits(given + 5);
            } else if c < 2 {
                self.cabac.bypass_bits(2);
            }
        }
    }

    fn quadtree(&mut self, x: usize, y: usize, log2: u32, deep: u8) -> Done {
        let size = 1usize << log2;
        let (w, h, w8) = (self.pic.width, self.pic.height, self.pic.w8);
        let inside = (1usize << self.ctb_log2) - 1;
        let split = if x + size <= w && y + size <= h && log2 > self.min_cb_log2 {
            let mut ctx = SPLIT_CU;
            if (x & inside != 0 || self.left) && self.pic.deep[(y >> 3) * w8 + (x >> 3) - 1] > deep
            {
                ctx += 1;
            }
            if (y & inside != 0 || self.up) && self.pic.deep[((y >> 3) - 1) * w8 + (x >> 3)] > deep
            {
                ctx += 1;
            }
            self.bin(ctx)
        } else {
            log2 > self.min_cb_log2
        };
        if self.pps.cu_qp_delta_enabled_flag && log2 >= self.group_log2 || deep == 0 {
            self.delta_coded = false;
            self.delta = 0;
            let at = (y >> 3) * w8 + (x >> 3);
            let near = |there: bool, at: usize| {
                if there {
                    i32::from(self.pic.qp[at])
                } else {
                    self.last_qp
                }
            };
            let a = near(x & inside != 0, at.wrapping_sub(1));
            let b = near(y & inside != 0, at.wrapping_sub(w8));
            self.predicted_qp = (a + b + 1) >> 1;
        }
        if !split {
            return self.coding_unit(x, y, log2, deep);
        }
        let half = size >> 1;
        for (dx, dy) in [(0, 0), (half, 0), (0, half), (half, half)] {
            if x + dx < w && y + dy < h {
                self.quadtree(x + dx, y + dy, log2 - 1, deep + 1)?;
            }
        }
        Ok(())
    }

    /// The quantisers of the block, from the predicted one and its delta (8.6.1).
    fn quantisers(&mut self) -> i32 {
        let more = 6 * (self.pic.depth[0] as i32 - 8);
        let y = (self.predicted_qp + self.delta + 52 + 2 * more).rem_euclid(52 + more) - more;
        self.qp[0] = y + more;
        let more = 6 * (self.pic.depth[1] as i32 - 8);
        let offsets = [
            self.pps.pps_cb_qp_offset + self.header.slice_cb_qp_offset,
            self.pps.pps_cr_qp_offset + self.header.slice_cr_qp_offset,
        ];
        for (c, offset) in offsets.into_iter().enumerate() {
            self.qp[c + 1] = chroma_qp((y + offset).clamp(-more, 57)) + more;
        }
        y
    }

    fn coding_unit(&mut self, x: usize, y: usize, log2: u32, deep: u8) -> Done {
        let size = 1usize << log2;
        let sps = self.sps;
        self.unit = Unit::default();
        self.quantisers();
        if self.pps.transquant_bypass_enabled_flag {
            self.unit.plain = self.bin(CU_TQ_BYPASS);
        }
        self.unit.parted = log2 == self.min_cb_log2 && !self.bin(PART_MODE);
        let min_tb = sps.log2_min_luma_transform_block_size_minus2 + 2;
        if self.unit.parted && log2 <= min_tb {
            return Err(Damaged);
        }
        let pcm = !self.unit.parted
            && sps.pcm_enabled_flag
            && {
                let least = sps.log2_min_pcm_luma_coding_block_size_minus3 + 3;
                let most = least + sps.log2_diff_max_min_pcm_luma_coding_block_size;
                (least..=most).contains(&log2)
            }
            && self.cabac.terminate();
        if pcm {
            self.set_modes(x, y, size, 1);
            self.raw_samples(x, y, size)?;
            self.settle(x, y, size);
        } else {
            self.read_modes(x, y, size)?;
            let deepest = sps.max_transform_hierarchy_depth_intra + u32::from(self.unit.parted);
            self.transform_tree(x, y, (x, y), log2, 0, deepest, 0, [true; 2])?;
        }
        // The delta may have come with any of its blocks.
        let qp = self.quantisers();
        let w8 = self.pic.w8;
        for r in y >> 3..(y + size) >> 3 {
            let row = r * w8 + (x >> 3)..r * w8 + ((x + size) >> 3);
            self.pic.deep[row.clone()].fill(deep);
            self.pic.qp[row].fill(qp as i8);
        }
        self.last_qp = qp;
        Ok(())
    }

    /// The block is made: its neighbours may look at it.
    fn settle(&mut self, x: usize, y: usize, size: usize) {
        let w4 = self.pic.w4;
        for r in y >> 2..(y + size) >> 2 {
            self.pic.region[r * w4 + (x >> 2)..r * w4 + ((x + size) >> 2)].fill(self.region);
        }
    }
    fn set_modes(&mut self, x: usize, y: usize, size: usize, mode: u8) {
        let w4 = self.pic.w4;
        for r in y >> 2..(y + size) >> 2 {
            self.pic.modes[r * w4 + (x >> 2)..r * w4 + ((x + size) >> 2)].fill(mode);
        }
    }

    /// Samples that stand in the stream as they are.
    fn raw_samples(&mut self, x: usize, y: usize, size: usize) -> Done {
        let data = self.cabac.data();
        let start = self.cabac.byte_pos();
        let given = [
            self.sps.pcm_sample_bit_depth_luma_minus1 + 1,
            self.sps.pcm_sample_bit_depth_chroma_minus1 + 1,
        ];
        let mut bit = start * 8;
        let mut read = |n: u32| {
            let v = (0..n as usize).try_fold(0u16, |v, i| {
                let byte = data.get((bit + i) >> 3)?;
                Some((v << 1) | u16::from(byte >> (7 - ((bit + i) & 7)) & 1))
            });
            bit += n as usize;
            v.ok_or(Damaged)
        };
        for c in 0..3 {
            let half = usize::from(c > 0);
            let (n, bits) = (size >> half, given[half]);
            let up = self.pic.depth[half].checked_sub(bits).ok_or(Damaged)?;
            let at = (y >> half) * self.pic.stride[c] + (x >> half);
            for r in 0..n {
                let row = at + r * self.pic.stride[c];
                for v in &mut self.pic.planes[c][row..row + n] {
                    *v = read(bits)? << up;
                }
            }
        }
        self.cabac = Cabac::new(data, bit.div_ceil(8));
        Ok(())
    }

    fn read_modes(&mut self, x: usize, y: usize, size: usize) -> Done {
        let (count, part) = if self.unit.parted {
            (4, size >> 1)
        } else {
            (1, size)
        };
        let inside = (1usize << self.ctb_log2) - 1;
        let mut likely = [false; 4];
        for l in &mut likely[..count] {
            *l = self.bin(PREV_INTRA_LUMA);
        }
        let mut first = 0;
        for (i, likely) in likely[..count].iter().enumerate() {
            let (x, y) = (x + (i & 1) * part, y + (i >> 1) * part);
            let at = (y >> 2) * self.pic.w4 + (x >> 2);
            let a = if x & inside != 0 || self.left {
                self.pic.modes[at - 1]
            } else {
                1
            };
            // Never from the coding tree block above.
            let b = if y & inside != 0 {
                self.pic.modes[at - self.pic.w4]
            } else {
                1
            };
            let mut three = if a == b {
                if a < 2 {
                    [0, 1, 26]
                } else {
                    [a, 2 + ((a + 29) & 31), 2 + ((a - 1) & 31)]
                }
            } else if a != 0 && b != 0 {
                [a, b, 0]
            } else if a != 1 && b != 1 {
                [a, b, 1]
            } else {
                [a, b, 26]
            };
            let mode = if *likely {
                if self.cabac.bypass() {
                    three[1 + usize::from(self.cabac.bypass())]
                } else {
                    three[0]
                }
            } else {
                three.sort_unstable();
                let mut mode = self.cabac.bypass_bits(5) as u8;
                for t in three {
                    mode += u8::from(mode >= t);
                }
                mode
            };
            if i == 0 {
                first = mode;
            }
            self.set_modes(x, y, part, mode);
        }
        self.unit.chroma_mode = if self.bin(INTRA_CHROMA) {
            let mode = [0, 26, 10, 1][self.cabac.bypass_bits(2) as usize];
            if mode == first {
                34
            } else {
                mode
            }
        } else {
            first
        };
        Ok(())
    }

    /// `base`: where the block of which this is the `part`th quarter begins. `chroma`: whether
    /// the blocks above had anything in each chroma plane.
    #[allow(clippy::too_many_arguments)]
    fn transform_tree(
        &mut self,
        x: usize,
        y: usize,
        base: (usize, usize),
        log2: u32,
        deep: u32,
        deepest: u32,
        part: usize,
        mut chroma: [bool; 2],
    ) -> Done {
        let least = self.sps.log2_min_luma_transform_block_size_minus2 + 2;
        let most = least + self.sps.log2_diff_max_min_luma_transform_block_size;
        let parted = self.unit.parted && deep == 0;
        let split = if log2 <= most && log2 > least && deep < deepest && !parted {
            self.bin(SPLIT_TRANSFORM + 5 - log2 as usize)
        } else {
            log2 > most || parted
        };
        if split && log2 <= 2 {
            return Err(Damaged);
        }
        // A 4 x 4 block has its chroma with the last of the four, as said above it.
        if log2 > 2 {
            for c in &mut chroma {
                *c = *c && self.bin(CBF_CHROMA + deep as usize);
            }
        }
        if split {
            let half = 1usize << (log2 - 1);
            for (i, (dx, dy)) in [(0, 0), (half, 0), (0, half), (half, half)]
                .into_iter()
                .enumerate()
            {
                let (x1, y1) = (x + dx, y + dy);
                self.transform_tree(x1, y1, (x, y), log2 - 1, deep + 1, deepest, i, chroma)?;
            }
            return Ok(());
        }
        let luma = self.bin(CBF_LUMA + usize::from(deep == 0));
        if (luma || chroma[0] || chroma[1])
            && self.pps.cu_qp_delta_enabled_flag
            && !self.delta_coded
        {
            self.read_delta()?;
        }
        let mode = self.pic.modes[(y >> 2) * self.pic.w4 + (x >> 2)];
        self.predict(0, x, y, log2, mode);
        if luma {
            self.residual(0, x, y, log2, mode)?;
        }
        self.settle(x, y, 1 << log2);
        let (cx, cy, log2) = match log2 {
            2 if part == 3 => (base.0 >> 1, base.1 >> 1, 2),
            2 => return Ok(()),
            _ => (x >> 1, y >> 1, log2 - 1),
        };
        let mode = self.unit.chroma_mode;
        for c in 1..3 {
            self.predict(c, cx, cy, log2, mode);
            if chroma[c - 1] {
                self.residual(c, cx, cy, log2, mode)?;
            }
        }
        Ok(())
    }

    fn read_delta(&mut self) -> Done {
        let mut v = 0i32;
        if self.bin(CU_QP_DELTA) {
            v = 1;
            while v < 5 && self.bin(CU_QP_DELTA + 1) {
                v += 1;
            }
            if v == 5 {
                let mut k = 0;
                while self.cabac.bypass() {
                    v += 1 << k;
                    k += 1;
                    if k > 7 {
                        return Err(Damaged);
                    }
                }
                v += self.cabac.bypass_bits(k) as i32;
            }
            if self.cabac.bypass() {
                v = -v;
            }
        }
        let more = 3 * (self.pic.depth[0] as i32 - 8);
        if v < -(26 + more) || v > 25 + more {
            return Err(Damaged);
        }
        self.delta_coded = true;
        self.delta = v;
        self.quantisers();
        Ok(())
    }

    #[inline]
    fn level_beyond(&mut self, rice: u32) -> Done<i32> {
        let mut prefix = 0u32;
        while self.cabac.bypass() {
            prefix += 1;
            if prefix > 19 {
                return Err(Damaged);
            }
        }
        Ok(if prefix <= 3 {
            (prefix << rice) + self.cabac.bypass_bits(rice)
        } else {
            (((1u32 << (prefix - 3)) + 2) << rice) + self.cabac.bypass_bits(prefix - 3 + rice)
        } as i32)
    }

    /// Reads the coefficients of a block (7.3.8.11) and adds what they make to the prediction.
    fn residual(&mut self, c: usize, x: usize, y: usize, log2: u32, mode: u8) -> Done {
        let n = 1usize << log2;
        let chroma = usize::from(c > 0);
        let plain = self.unit.plain;
        let most_skipped = self.pps.log2_max_transform_skip_block_size_minus2 + 2;
        let skipped = self.pps.transform_skip_enabled_flag
            && !plain
            && log2 <= most_skipped
            && self.bin(TRANSFORM_SKIP + chroma);
        // The last coefficient.
        let (offset, shift) = if c == 0 {
            (3 * (log2 - 2) + ((log2 - 1) >> 2), (log2 + 1) >> 2)
        } else {
            (15, log2 - 2)
        };
        let most = (log2 << 1) - 1;
        let prefix = |t: &mut Self, base: usize| {
            let mut v = 0u32;
            while v < most && t.bin(base + (offset + (v >> shift)) as usize) {
                v += 1;
            }
            v
        };
        let mut lx = prefix(self, LAST_X_PREFIX);
        let mut ly = prefix(self, LAST_Y_PREFIX);
        for l in [&mut lx, &mut ly] {
            if *l > 3 {
                let bits = (*l >> 1) - 1;
                *l = (1 << bits) * (2 + (*l & 1)) + self.cabac.bypass_bits(bits);
            }
        }
        let scan = if log2 == 2 || log2 == 3 && c == 0 {
            match mode {
                6..=14 => 2,
                22..=30 => 1,
                _ => 0,
            }
        } else {
            0
        };
        if scan == 2 {
            std::mem::swap(&mut lx, &mut ly);
        }
        let blocks = sub_blocks(log2, scan);
        let places = &SCAN4[scan];
        let found = |list: &[(u8, u8)], x: u32, y: u32| {
            let at = list
                .iter()
                .position(|&(a, b)| u32::from(a) == x && u32::from(b) == y);
            at.ok_or(Damaged)
        };
        let last_block = found(blocks, lx >> 2, ly >> 2)?;
        let last_place = found(places, lx & 3, ly & 3)?;

        let depth = self.pic.depth_of(c);
        let qp = self.qp[c];
        let down = depth + log2 - 5;
        let scale = i64::from(LEVEL_SCALE[(qp % 6) as usize]) << (qp / 6);
        let half = 1i64 << (down - 1);
        let factors = self
            .factors
            .filter(|_| !(skipped && n > 4))
            .map(|f| f.of(c, log2));
        // Without factors of its own (all 16) most of it fits a register of any processor.
        let short = LEVEL_SCALE[(qp % 6) as usize] << (qp / 6);
        let small = factors.is_none() && short < 1 << 17;
        let coeffs = &mut *self.coeffs;
        coeffs[..n * n].fill(0);

        // Which sub-blocks hold something, with a column and a row to spare.
        let mut coded = [0u8; 81];
        let mut greater = 1usize;
        let (mut columns, mut rows) = (0, 0);
        for i in (0..=last_block).rev() {
            let (bx, by) = (usize::from(blocks[i].0), usize::from(blocks[i].1));
            let (right, below) = (coded[by * 9 + bx + 1], coded[(by + 1) * 9 + bx]);
            let told = i < last_block && i > 0;
            if told {
                let ctx = CODED_SUB_BLOCK + chroma * 2 + usize::from(right | below);
                if !self.cabac.bin(&mut self.ctx[ctx]) {
                    continue;
                }
            }
            coded[by * 9 + bx] = 1;
            // With nothing else in a sub-block that holds something, it is its first place.
            let mut sure = told;
            let mut set = 0u32;
            let from = if i == last_block {
                set = 1 << last_place;
                last_place
            } else {
                16
            };
            let near = &NEAR[usize::from(right | below << 1)];
            let base = SIG_COEFF + chroma * 27;
            let area = if c == 0 {
                let inner = if i > 0 { 3 } else { 0 };
                inner
                    + match (log2, scan) {
                        (3, 0) => 9,
                        (3, _) => 15,
                        _ => 21,
                    }
            } else if log2 == 3 {
                9
            } else {
                12
            };
            for place in (0..from).rev() {
                if place == 0 && sure {
                    set |= 1;
                    break;
                }
                let (px, py) = places[place];
                let at = usize::from(py * 4 + px);
                let ctx = if log2 == 2 {
                    base + usize::from(CTX_4X4[at])
                } else if place == 0 && i == 0 {
                    base
                } else {
                    base + area + usize::from(near[at])
                };
                if self.cabac.bin(&mut self.ctx[ctx]) {
                    set |= 1 << place;
                    sure = false;
                }
            }
            if set == 0 {
                continue;
            }
            // The levels, from the last place to the first.
            let mut at = [0u8; 16];
            let mut level = [1i32; 16];
            let mut count = 0;
            while set != 0 {
                let place = 31 - set.leading_zeros();
                at[count] = place as u8;
                count += 1;
                set &= !(1 << place);
            }
            let group = usize::from(i > 0 && c == 0) * 2 + usize::from(greater == 0);
            greater = 1;
            let mut first_above = usize::MAX;
            let one = GT1 + chroma * 16 + group * 4;
            for (k, level) in level[..count.min(8)].iter_mut().enumerate() {
                if self.cabac.bin(&mut self.ctx[one + greater]) {
                    *level = 2;
                    greater = 0;
                    if first_above == usize::MAX {
                        first_above = k;
                    }
                } else if greater > 0 && greater < 3 {
                    greater += 1;
                }
            }
            if first_above != usize::MAX && self.cabac.bin(&mut self.ctx[GT2 + chroma * 4 + group])
            {
                level[first_above] = 3;
            }
            let hidden =
                self.pps.sign_data_hiding_enabled_flag && !plain && at[0] - at[count - 1] > 3;
            let told_signs = count - usize::from(hidden);
            let signs = self.cabac.bypass_bits(told_signs as u32) << (16 - told_signs);
            let mut rice = 0;
            let mut sum = 0;
            for k in 0..count {
                let most = match k {
                    8.. => 1,
                    _ if k == first_above => 3,
                    _ => 2,
                };
                let mut v = level[k];
                if v == most {
                    v += self.level_beyond(rice)?;
                    if v > 3 << rice {
                        rice = (rice + 1).min(4);
                    }
                }
                sum += v;
                let negative = if hidden && k == count - 1 {
                    sum & 1 == 1
                } else {
                    signs >> (15 - k) & 1 == 1
                };
                let v = if negative { -v } else { v }.clamp(-32768, 32767);
                let (px, py) = places[usize::from(at[k])];
                let place = (by * 4 + usize::from(py)) * n + bx * 4 + usize::from(px);
                self.coeffs[place] = if plain {
                    v
                } else if small && v.unsigned_abs() < 1 << 13 {
                    ((v * short + (1 << (down - 5))) >> (down - 4)).clamp(-32768, 32767)
                } else {
                    let m = factors.map_or(16, |f| i64::from(f[place]));
                    ((i64::from(v) * m * scale + half) >> down).clamp(-32768, 32767) as i32
                };
            }
            columns = columns.max(bx * 4 + 4);
            rows = rows.max(by * 4 + 4);
        }

        let coeffs = &mut *self.coeffs;
        if plain {
            // They are the residual.
        } else if skipped {
            let (up, down) = (5 + log2, 20 - depth);
            for v in &mut coeffs[..n * n] {
                *v = ((*v << up) + (1 << (down - 1))) >> down;
            }
        } else if c == 0 && n == 4 {
            inverse_dst(coeffs, depth);
        } else if last_block == 0 && last_place == 0 {
            let down = 20 - depth;
            let v = (coeffs[0] + 1) >> 1;
            coeffs[..n * n].fill((64 * v + (1 << (down - 1))) >> down);
        } else {
            inverse_dct(coeffs, log2, depth, columns, rows);
        }
        let top = (1 << depth) - 1;
        let stride = self.pic.stride[c];
        let at = y * stride + x;
        let rows = self.pic.planes[c][at..].chunks_mut(stride);
        for (row, residual) in rows.zip(coeffs[..n * n].chunks_exact(n)) {
            for (v, r) in row.iter_mut().zip(residual) {
                *v = (i32::from(*v) + r).clamp(0, top) as u16;
            }
        }
        Ok(())
    }

    /// Whether the block being made may look at the luma place (x, y).
    #[inline]
    fn seen(&self, x: usize, y: usize) -> bool {
        self.pic.region[(y >> 2) * self.pic.w4 + (x >> 2)] == self.region
    }
}

include!("intra.rs");
