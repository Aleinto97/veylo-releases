//! The coding tree of a slice (7.3.8): what the bits say, block by block, and the samples made of it
//! at once, from neighbours no filter has touched yet.

use super::super::bands::Sample;
use super::contexts::*;
use super::inter::{From, Keep, Mix, Put, To, Weight};
use super::intra::{complete, predict, Around, Manner, There};
use super::motion::{Motion, Part};
use super::offsets::Offsets;
use super::picture::{Damaged, Done, Kind, Maker};
use super::tables::{chroma_qp, MODE_422, ORDER};
use crate::bitstream::cabac::Cabac;

/// What a block of 8 x 8 tells those after it.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Unit {
    /// How deep it lies in its tree.
    pub deep: u8,
    /// It said nothing but whose motion it has.
    pub skipped: bool,
    pub qp: i8,
    /// Its samples are to stay as they are.
    pub plain: bool,
}

/// What the filter of the edges asks about a block of 4 x 4.
pub(super) mod mark {
    /// A transform begins at its left side, or a part taken from somewhere else.
    pub const LEFT: u8 = 1;
    pub const LEFT_PART: u8 = 2;
    /// And at its top.
    pub const TOP: u8 = 4;
    pub const TOP_PART: u8 = 8;
    /// Its transform has coefficients.
    pub const FILLED: u8 = 16;
    /// It is made from its own picture.
    pub const STILL: u8 = 32;
}

/// The coding unit at hand.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Cu {
    pub x: i32,
    pub y: i32,
    pub log2: u32,
    /// Made from its own picture.
    pub still: bool,
    /// Neither transformed nor quantised.
    pub bypass: bool,
    /// In how many parts it is divided, across and down.
    pub parts: (u8, u8),
    /// The modes of chroma, of each of its parts, and whether they are luma's own.
    modes: [u8; 4],
    as_luma: [bool; 4],
    /// The quantiser, and those of the three planes with what deeper samples add.
    pub qp: i32,
    pub qps: [i32; 3],
}
/// Blocks that share a guess of the quantiser.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Group {
    predicted: i32,
    delta: i32,
    coded: bool,
    offsets_coded: bool,
}

/// How a coding unit is divided.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Whole,
    /// Two, one above the other, of which the upper has so many quarters of the height.
    Rows(i32),
    /// Two side by side.
    Columns(i32),
    Four,
}

/// Which quarters of a transform have coefficients in the two planes of chroma: in 4:2:2 each has two
/// blocks, one above the other.
type Filled = [[bool; 2]; 2];

impl<K: Kind> Maker<'_, K> {
    /// Whether the block at a place of luma is made already, in the slice and the tile at hand.
    /// `now`: when the block that asks comes in its coding tree block.
    #[inline(always)]
    pub fn made(&self, x: i32, y: i32, now: u8) -> bool {
        if x < 0 || x >= self.wide || y >= self.high {
            return false;
        }
        let (dx, dy, side) = (x - self.x0, y - self.y0, 1 << self.ctb);
        if dy < 0 {
            match dx {
                ..0 => self.near.corner,
                _ if dx < side => self.near.up,
                _ => self.near.right,
            }
        } else if dx < 0 {
            self.near.left && dy < side
        } else {
            dx < side && dy < side && ORDER[dy as usize >> 2 & 15][dx as usize >> 2 & 15] < now
        }
    }
    /// Where the block of 4 x 4 at a place of luma stands in what is noted of the row.
    #[inline(always)]
    pub fn at4(&self, x: i32, y: i32) -> usize {
        (((y - self.y0) >> 2) + 1) as usize * self.w4 + (x >> 2) as usize
    }
    #[inline(always)]
    fn at8(&self, x: i32, y: i32) -> usize {
        (((y - self.y0) >> 3) + 1) as usize * self.w8 + (x >> 3) as usize
    }
    #[inline(always)]
    fn bin(&mut self, ctx: usize) -> bool {
        self.reader.cabac.bin(&mut self.reader.ctx[ctx])
    }

    /// The coding tree block at hand.
    pub fn tree(&mut self) -> Done {
        let header = &self.slice().header;
        if header.slice_sao_luma_flag || header.slice_sao_chroma_flag {
            self.read_offsets();
        }
        self.quadtree(self.x0, self.y0, self.ctb, 0)
    }

    /// What the last filter does to it (7.3.8.3).
    fn read_offsets(&mut self) {
        for (there, back) in [(self.near.left, 1), (self.near.up, self.columns)] {
            if there && self.bin(SAO_MERGE) {
                self.own.ctbs[self.at].offsets = self.own.ctbs[self.at - back].offsets;
                return;
            }
        }
        let header = &self.slice().header;
        let mut all = [Offsets::default(); 3];
        for c in 0..self.planes {
            let on = if c == 0 {
                header.slice_sao_luma_flag
            } else {
                header.slice_sao_chroma_flag
            };
            if !on {
                continue;
            }
            // (The second plane of chroma goes as the first.)
            let kind = if c < 2 {
                match self.bin(SAO_TYPE) {
                    false => 0,
                    true if !self.reader.cabac.bypass() => 1,
                    true => 2,
                }
            } else {
                all[1].kind.min(2)
            };
            if kind == 0 {
                continue;
            }
            let cabac = &mut self.reader.cabac;
            let most = (1 << (self.depth[usize::from(c > 0)].min(10) - 5)) - 1;
            let mut by = [0i16; 4];
            for v in &mut by {
                while *v < most && cabac.bypass() {
                    *v += 1;
                }
            }
            let up = match c {
                0 => self.pps.log2_sao_offset_scale_luma,
                _ => self.pps.log2_sao_offset_scale_chroma,
            };
            let mut it = Offsets {
                kind,
                ..Offsets::default()
            };
            if kind == 1 {
                for v in &mut by {
                    if *v != 0 && cabac.bypass() {
                        *v = -*v;
                    }
                }
                it.band = cabac.bypass_bits(5) as u8;
            } else {
                // The first two lift what lies lower than its neighbours, the others press down.
                by = [by[0], by[1], -by[2], -by[3]];
                it.kind = match c {
                    2 => all[1].kind,
                    _ => 2 + cabac.bypass_bits(2) as u8,
                };
            }
            it.by = by.map(|v| v << up.min(8));
            all[c] = it;
        }
        self.own.ctbs[self.at].offsets = all;
    }

    fn quadtree(&mut self, x: i32, y: i32, log2: u32, deep: u8) -> Done {
        let size = 1 << log2;
        let inside = (1 << self.ctb) - 1;
        let at = self.at8(x, y);
        let split = if x + size <= self.wide && y + size <= self.high && log2 > self.min_cb {
            let deeper = |there: bool, at: usize| there && self.own.units[at].deep > deep;
            let ctx = usize::from(deeper(
                x & inside != 0 || self.near.left,
                at.wrapping_sub(1),
            )) + usize::from(deeper(y & inside != 0 || self.near.up, at - self.w8));
            self.bin(SPLIT_CU + ctx)
        } else {
            log2 > self.min_cb
        };
        let group_log2 = self.ctb - self.pps.diff_cu_qp_delta_depth.min(self.ctb - 3);
        if self.pps.cu_qp_delta_enabled_flag && log2 >= group_log2 || deep == 0 {
            let near = |there: bool, at: usize| match there {
                true => i32::from(self.own.units[at].qp),
                false => self.reader.last_qp,
            };
            let beside = near(x & inside != 0, at.wrapping_sub(1));
            let above = near(y & inside != 0, at - self.w8);
            self.group = Group {
                predicted: (beside + above + 1) >> 1,
                delta: 0,
                coded: false,
                offsets_coded: self.group.offsets_coded,
            };
        }
        if self.more && self.slice().header.cu_chroma_qp_offset_enabled_flag {
            let deepest = self.pps.diff_cu_chroma_qp_offset_depth.min(self.ctb - 3);
            if log2 >= self.ctb - deepest {
                self.group.offsets_coded = false;
            }
        }
        if !split {
            return self.coding_unit(x, y, log2, deep);
        }
        let half = size >> 1;
        for (dx, dy) in [(0, 0), (half, 0), (0, half), (half, half)] {
            if x + dx < self.wide && y + dy < self.high {
                self.quadtree(x + dx, y + dy, log2 - 1, deep + 1)?;
            }
        }
        Ok(())
    }

    /// The quantisers of the block, from the predicted one and its delta (8.6.1).
    fn quantisers(&mut self) {
        let more = self.depth.map(|depth| 6 * (depth as i32 - 8));
        let sum = self.group.predicted + self.group.delta + 52 + 2 * more[0];
        self.cu.qp = sum.rem_euclid(52 + more[0]) - more[0];
        self.cu.qps[0] = self.cu.qp + more[0];
        if self.planes == 1 {
            return;
        }
        let header = &self.slice().header;
        let offsets = [
            self.pps.pps_cb_qp_offset + header.slice_cb_qp_offset,
            self.pps.pps_cr_qp_offset + header.slice_cr_qp_offset,
        ];
        for (c, offset) in offsets.into_iter().enumerate() {
            let qp = self.cu.qp + offset + self.reader.chroma_offsets[c];
            let qp = qp.clamp(-more[1], 57);
            let qp = match self.halved {
                [1, 1] => chroma_qp(qp),
                _ => qp.min(51),
            };
            self.cu.qps[c + 1] = qp + more[1];
        }
    }

    fn coding_unit(&mut self, x: i32, y: i32, log2: u32, deep: u8) -> Done {
        let size = 1i32 << log2;
        let slice = self.slice();
        self.cu = Cu {
            x,
            y,
            log2,
            still: true,
            parts: (1, 1),
            ..Cu::default()
        };
        self.quantisers();
        if self.pps.transquant_bypass_enabled_flag {
            self.cu.bypass = self.bin(CU_BYPASS);
        }
        let mut skipped = false;
        let mut plain = self.cu.bypass;
        if !slice.header.slice_type.is_intra() {
            let inside = (1 << self.ctb) - 1;
            let at = self.at8(x, y);
            let so = |there: bool, at: usize| there && self.own.units[at].skipped;
            let ctx = usize::from(so(x & inside != 0 || self.near.left, at.wrapping_sub(1)))
                + usize::from(so(y & inside != 0 || self.near.up, at - self.w8));
            skipped = self.bin(CU_SKIP + ctx);
            self.cu.still = !skipped && self.bin(PRED_MODE);
        }
        if skipped {
            self.part(0, (x, y, size, size), true)?;
        } else if self.cu.still {
            let parted = log2 == self.min_cb && !self.bin(PART_MODE);
            let min_tb = self.sps.log2_min_luma_transform_block_size_minus2 + 2;
            if parted {
                if log2 <= min_tb {
                    return Err(Damaged);
                }
                self.cu.parts = (2, 2);
            }
            let raw = !parted && self.sps.pcm_enabled_flag && {
                let least = self.sps.log2_min_pcm_luma_coding_block_size_minus3 + 3;
                let most = least + self.sps.log2_diff_max_min_pcm_luma_coding_block_size;
                (least..=most).contains(&log2) && self.reader.cabac.terminate()
            };
            if raw {
                self.set_modes(x, y, size, 1);
                self.raw_samples(x, y, size)?;
                plain |= self.sps.pcm_loop_filter_disabled_flag;
                self.mark_transform(x, y, size, false);
            } else {
                self.read_modes(x, y, size)?;
                let deepest = self.sps.max_transform_hierarchy_depth_intra + u32::from(parted);
                let filled = [[true; 2]; 2];
                self.transform_tree((x, y), (x, y), log2, 0, deepest, 0, filled)?;
            }
        } else {
            self.moved_unit(x, y, log2)?;
        }
        if skipped {
            self.mark_transform(x, y, size, false);
        }
        // (The delta may have come with any of its blocks.)
        let qp = self.cu.qp;
        let unit = Unit {
            deep,
            skipped,
            qp: qp as i8,
            plain,
        };
        let across = (size >> 3) as usize;
        if plain {
            self.own.ctbs[self.at].plain = true;
            for y in (y..y + size).step_by(8) {
                let at = (y >> 3) as usize * self.w8 + (x >> 3) as usize;
                self.own.plain[at..at + across].fill(true);
            }
        }
        for y in (y..y + size).step_by(8) {
            let at = self.at8(x, y);
            self.own.units[at..at + across].fill(unit);
        }
        self.reader.last_qp = qp;
        Ok(())
    }

    /// One that is taken from other pictures, and what is added to it.
    fn moved_unit(&mut self, x: i32, y: i32, log2: u32) -> Done {
        let size = 1i32 << log2;
        let shape = self.read_shape(log2);
        self.cu.parts = match shape {
            Shape::Whole => (1, 1),
            Shape::Rows(_) => (1, 2),
            Shape::Columns(_) => (2, 1),
            Shape::Four => (2, 2),
        };
        let mut merged = false;
        match shape {
            Shape::Whole => merged = self.part(0, (x, y, size, size), false)?,
            Shape::Rows(quarters) => {
                let first = size * quarters / 4;
                self.part(0, (x, y, size, first), false)?;
                self.part(1, (x, y + first, size, size - first), false)?;
            }
            Shape::Columns(quarters) => {
                let first = size * quarters / 4;
                self.part(0, (x, y, first, size), false)?;
                self.part(1, (x + first, y, size - first, size), false)?;
            }
            Shape::Four => {
                let half = size / 2;
                for (i, (dx, dy)) in [(0, 0), (half, 0), (0, half), (half, half)]
                    .into_iter()
                    .enumerate()
                {
                    self.part(i, (x + dx, y + dy, half, half), false)?;
                }
            }
        }
        if merged || self.bin(ROOT_CBF) {
            let deepest = self.sps.max_transform_hierarchy_depth_inter;
            self.transform_tree((x, y), (x, y), log2, 0, deepest, 0, [[true; 2]; 2])?;
        } else {
            self.mark_transform(x, y, size, false);
        }
        Ok(())
    }
    fn read_shape(&mut self, log2: u32) -> Shape {
        if self.bin(PART_MODE) {
            return Shape::Whole;
        }
        let rows = self.bin(PART_MODE + 1);
        if log2 == self.min_cb {
            return match rows {
                true => Shape::Rows(2),
                false if log2 == 3 || self.bin(PART_MODE + 2) => Shape::Columns(2),
                false => Shape::Four,
            };
        }
        let of = if rows { Shape::Rows } else { Shape::Columns };
        if !self.sps.amp_enabled_flag || self.bin(PART_MODE + 3) {
            return of(2);
        }
        of(if self.reader.cabac.bypass() { 3 } else { 1 })
    }

    // -- parts taken from other pictures ---------------------------------------------------------

    /// Reads how a part moves and makes it. Says whether it moves as one of its neighbours.
    fn part(&mut self, number: usize, at: (i32, i32, i32, i32), skipped: bool) -> Done<bool> {
        let (x, y, wide, high) = at;
        let p = Part {
            x,
            y,
            wide,
            high,
            number,
        };
        let merged = skipped || self.bin(MERGE_FLAG);
        let motion = if merged {
            let most = 5 - self.slice().header.five_minus_max_num_merge_cand as usize;
            let mut which = 0;
            if most > 1 && self.bin(MERGE_IDX) {
                which = 1;
                while which < most - 1 && self.reader.cabac.bypass() {
                    which += 1;
                }
            }
            self.merged(&p, which)
        } else {
            self.read_motion(&p)?
        };
        let across = (wide >> 2) as usize;
        for y in (y..y + high).step_by(4) {
            let at = self.at4(x, y);
            self.own.motion[at..at + across].fill(motion);
        }
        if x != self.cu.x && x & 7 == 0 {
            for y in (y..y + high).step_by(4) {
                let at = self.at4(x, y);
                self.own.marks[at] |= mark::LEFT_PART;
            }
        }
        if y != self.cu.y && y & 7 == 0 {
            let at = self.at4(x, y);
            for m in &mut self.own.marks[at..at + across] {
                *m |= mark::TOP_PART;
            }
        }
        self.take(&p, &motion);
        Ok(merged)
    }
    fn read_motion(&mut self, p: &Part) -> Done<Motion> {
        let slice = self.slice();
        let header = &slice.header;
        let mut from = [true, false];
        if header.slice_type.is_b() {
            let deep = (self.ctb - self.cu.log2) as usize;
            if p.wide + p.high != 12 && self.bin(INTER_PRED + deep) {
                from = [true; 2];
            } else if self.bin(INTER_PRED + 4) {
                from = [false, true];
            }
        }
        let mut motion = Motion::NONE;
        for list in 0..2 {
            if !from[list] {
                continue;
            }
            let entries = slice.lists[list].len();
            let entry = self.read_entry(entries);
            let more = match list == 1 && header.mvd_l1_zero_flag && from[0] {
                true => [0; 2],
                false => self.read_difference()?,
            };
            let second = self.bin(MVP_FLAG);
            let reference = slice.lists[list].get(entry).ok_or(Damaged)?;
            let guess = self.likely(p, list, entry, second);
            motion.far[list] = [0, 1].map(|i| (i32::from(guess[i]) + more[i]) as i16);
            motion.refs[list] = entry as i8;
            motion.seats[list] = reference.seat;
        }
        Ok(motion)
    }
    fn read_entry(&mut self, entries: usize) -> usize {
        let most = entries.saturating_sub(1);
        let mut entry = 0;
        while entry < most.min(2) && self.bin(REF_IDX + entry) {
            entry += 1;
        }
        if entry == 2 {
            while entry < most && self.reader.cabac.bypass() {
                entry += 1;
            }
        }
        entry
    }
    /// How far it moves beyond the guess (7.3.8.9).
    fn read_difference(&mut self) -> Done<[i32; 2]> {
        let some = [self.bin(MVD), self.bin(MVD)];
        let more = some.map(|some| some && self.bin(MVD + 1));
        let cabac = &mut self.reader.cabac;
        let mut out = [0; 2];
        for i in 0..2 {
            if !some[i] {
                continue;
            }
            let mut v = 1;
            if more[i] {
                v = 2;
                let mut k = 1;
                while cabac.bypass() {
                    v += 1 << k;
                    k += 1;
                    if k > 16 {
                        return Err(Damaged);
                    }
                }
                v += cabac.bypass_bits(k) as i32;
            }
            out[i] = if cabac.bypass() { -v } else { v };
        }
        Ok(out)
    }

    /// Makes a part from the pictures it is taken from.
    fn take(&mut self, p: &Part, motion: &Motion) {
        let slice = self.slice();
        let entry = |list: usize| usize::try_from(motion.refs[list]).ok();
        let entries = [entry(0), entry(1)];
        for c in 0..self.planes {
            let halved = self.halved_of(c);
            let (x, y) = (p.x >> halved[0], p.y >> halved[1]);
            let (wide, high) = (p.wide as usize >> halved[0], p.high as usize >> halved[1]);
            let depth = self.depth[usize::from(c > 0)];
            let line = ((p.y - self.y0) >> halved[1]) as usize + 1;
            let stride = self.stride[c];
            let own = &mut *self.own;
            let mut to = To {
                out: &mut own.now[c][line * stride + x as usize..],
                stride,
                depth,
            };
            // Luma is taken from between quarters of a sample, chroma from between eighths.
            let parts = if c == 0 {
                [2; 2]
            } else {
                halved.map(|h| 2 + h)
            };
            let from = |list: usize| {
                let reference = &slice.lists[list][entries[list]?];
                let far = motion.far[list].map(i32::from);
                let part = |i: usize| ((far[i] & ((1 << parts[i]) - 1)) as usize) << (3 - parts[i]);
                let part = if c == 0 {
                    ((far[0] & 3) as usize, (far[1] & 3) as usize)
                } else {
                    (part(0), part(1))
                };
                Some(From {
                    frame: &*reference.frame,
                    c,
                    depth,
                    at: (x + (far[0] >> parts[0]), y + (far[1] >> parts[1])),
                    part,
                    wide,
                    high,
                })
            };
            let froms = [from(0), from(1)];
            // (Most weights change nothing.)
            let weights = slice.weights.as_ref().map(|weights| {
                let shift = weights.shift[usize::from(c > 0)];
                let of = [0, 1].map(|list| match entries[list] {
                    Some(entry) => weights.of[list][entry][c],
                    None => Weight {
                        by: 1 << shift,
                        offset: 0,
                    },
                });
                (of, shift)
            });
            let weights = weights.filter(|(of, shift)| {
                let even = Weight {
                    by: 1 << shift,
                    offset: 0,
                };
                *of != [even; 2]
            });
            let work = &mut *own.work;
            let size = (wide, high);
            match (froms, weights) {
                ([Some(one), Some(two)], None) => {
                    let [first, _] = &mut *own.made;
                    one.make(work, Keep(first));
                    two.make(work, Mix(to, first));
                }
                ([Some(one), Some(two)], Some((of, shift))) => {
                    let [first, second] = &mut *own.made;
                    one.make(work, Keep(first));
                    two.make(work, Keep(second));
                    to.mix_weighed(&own.made, size, of, shift);
                }
                ([None, None], _) => {}
                ([one, two], weights) => {
                    let list = usize::from(one.is_none());
                    let Some(from) = one.or(two) else {
                        continue;
                    };
                    match weights {
                        None if from.part == (0, 0) => from.copy(to),
                        None => from.make::<K::T>(work, Put(to)),
                        Some((of, shift)) => {
                            let [first, _] = &mut *own.made;
                            from.make(work, Keep(first));
                            to.put_weighed(first, size, of[list], shift);
                        }
                    }
                }
            }
        }
    }

    // -- blocks made from their own picture ------------------------------------------------------

    fn set_modes(&mut self, x: i32, y: i32, size: i32, mode: u8) {
        for y in (y..y + size).step_by(4) {
            let at = self.at4(x, y);
            self.own.modes[at..at + (size >> 2) as usize].fill(mode);
        }
    }
    /// The mode of a neighbour, or that of one that says nothing.
    fn mode_at(&self, there: bool, at: usize) -> u8 {
        match there && self.own.marks[at] & mark::STILL != 0 {
            true => self.own.modes[at],
            false => 1,
        }
    }
    fn read_modes(&mut self, x: i32, y: i32, size: i32) -> Done {
        let parted = self.cu.parts != (1, 1);
        let (count, part) = if parted { (4, size >> 1) } else { (1, size) };
        // (Those of the block itself are found by their marks as well.)
        for y in (y..y + size).step_by(4) {
            let at = self.at4(x, y);
            self.own.marks[at..at + (size >> 2) as usize].fill(mark::STILL);
        }
        let inside = (1 << self.ctb) - 1;
        let mut likely = [false; 4];
        for l in &mut likely[..count] {
            *l = self.bin(PREV_INTRA_LUMA);
        }
        let mut luma = [0; 4];
        for (i, likely) in likely[..count].iter().enumerate() {
            let (x, y) = (x + (i as i32 & 1) * part, y + (i as i32 >> 1) * part);
            let at = self.at4(x, y);
            let a = self.mode_at(x & inside != 0 || self.near.left, at.wrapping_sub(1));
            // (Never from the coding tree block above.)
            let b = self.mode_at(y & inside != 0, at - self.w4);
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
            let cabac = &mut self.reader.cabac;
            let mode = if *likely {
                if cabac.bypass() {
                    three[1 + usize::from(cabac.bypass())]
                } else {
                    three[0]
                }
            } else {
                three.sort_unstable();
                let mut mode = cabac.bypass_bits(5) as u8;
                for t in three {
                    mode += u8::from(mode >= t);
                }
                mode
            };
            luma[i] = mode;
            self.set_modes(x, y, part, mode);
        }
        // Where chroma is as large as luma, each part has a mode of its own.
        let own = match (self.planes, self.halved) {
            (1, _) => 0,
            (_, [0, 0]) => count,
            _ => 1,
        };
        for i in 0..own {
            let as_luma = !self.bin(INTRA_CHROMA);
            let mode = match as_luma {
                true => luma[i],
                false => {
                    let mode = [0, 26, 10, 1][self.reader.cabac.bypass_bits(2) as usize];
                    if mode == luma[i] {
                        34
                    } else {
                        mode
                    }
                }
            };
            let mode = match self.halved {
                [1, 0] => MODE_422[usize::from(mode)],
                _ => mode,
            };
            (self.cu.modes[i], self.cu.as_luma[i]) = (mode, as_luma);
        }
        if own == 1 {
            (self.cu.modes, self.cu.as_luma) = ([self.cu.modes[0]; 4], [self.cu.as_luma[0]; 4]);
        }
        Ok(())
    }

    /// Samples that stand in the stream as they are.
    fn raw_samples(&mut self, x: i32, y: i32, size: i32) -> Done {
        for y in (y..y + size).step_by(4) {
            let at = self.at4(x, y);
            self.own.marks[at..at + (size >> 2) as usize].fill(mark::STILL);
        }
        let data = self.reader.cabac.data();
        let start = self.reader.cabac.byte_pos();
        let given = [
            self.sps.pcm_sample_bit_depth_luma_minus1 + 1,
            self.sps.pcm_sample_bit_depth_chroma_minus1 + 1,
        ];
        let mut bit = start * 8;
        let mut read = |n: u32| {
            let v = (0..n as usize).try_fold(0i32, |v, i| {
                let byte = data.get((bit + i) >> 3)?;
                Some((v << 1) | i32::from(byte >> (7 - ((bit + i) & 7)) & 1))
            });
            bit += n as usize;
            v.ok_or(Damaged)
        };
        for c in 0..self.planes {
            let halved = self.halved_of(c);
            let of = usize::from(c > 0);
            let up = self.depth[of].checked_sub(given[of]).ok_or(Damaged)?;
            let (wide, high) = (size as usize >> halved[0], size as usize >> halved[1]);
            let line = ((y - self.y0) >> halved[1]) as usize + 1;
            let at = line * self.stride[c] + (x >> halved[0]) as usize;
            for line in self.own.now[c][at..].chunks_mut(self.stride[c]).take(high) {
                for v in &mut line[..wide] {
                    *v = K::S::of(read(given[of])? << up);
                }
            }
        }
        self.reader.cabac = Cabac::new(data, bit.div_ceil(8));
        Ok(())
    }

    /// Makes a block of `n` x `n` samples of a plane from those around it: its first sample, by the
    /// column of the picture and the line of the row at hand.
    fn predict(&mut self, c: usize, (x, y): (usize, usize), log2: u32, mode: u8) {
        let n = 1usize << log2;
        let halved = self.halved_of(c);
        let stride = self.stride[c];
        // The place in luma, and how much of it a sample stands for.
        let luma = |x: i32, y: i32| (x << halved[0], self.y0 + (y << halved[1]));
        let (px, py, size) = (x as i32, y as i32, n as i32);
        let (lx, ly) = luma(px, py);
        let now = ORDER[(ly - self.y0) as usize >> 2 & 15][(lx - self.x0) as usize >> 2 & 15];
        let ask = |x: i32, y: i32| {
            let (x, y) = luma(x, y);
            self.made(x, y, now)
        };
        // How many samples there are up to the edges of the picture.
        let shape = self.frame.shape;
        let first = (self.y0 >> halved[1]) as usize;
        let right = (shape.wide(c) - x).saturating_sub(n).min(n);
        let below = (shape.high(c) - first - y).saturating_sub(n).min(n);
        let mut there = There {
            below: if ask(px - 1, py + size) { below } else { 0 },
            left: if ask(px - 1, py) { n } else { 0 },
            corner: ask(px - 1, py - 1),
            up: if ask(px, py - 1) { n } else { 0 },
            right: if ask(px + size, py - 1) { right } else { 0 },
        };
        let mut r: Around<K::S> = [K::S::default(); 144];
        let plane = &self.own.now[c];
        // (There is one line more at the top.)
        let at = (y + 1) * stride + x;
        if there.up > 0 || there.right > 0 {
            let above = &plane[at - stride..][..there.up.max(n) + there.right];
            r[2 * n + 1..][..above.len()].copy_from_slice(above);
        }
        if there.corner {
            r[2 * n] = plane[at - stride - 1];
        }
        if there.left > 0 || there.below > 0 {
            let lines = plane[at - 1..].chunks(stride).take(n + there.below);
            for (v, line) in r[..2 * n].iter_mut().rev().zip(lines) {
                *v = line[0];
            }
        }
        if self.pps.constrained_intra_pred_flag && !self.all_still {
            self.only_still(&mut r, &mut there, c, (px, py), n);
        }
        let depth = self.depth[usize::from(c > 0)];
        complete(&mut r, n, there, depth);
        let manner = Manner {
            smooth: !self.sps.intra_smoothing_disabled_flag && (c == 0 || self.halved == [0; 2]),
            strong: self.sps.strong_intra_smoothing_enabled_flag && c == 0,
            lead: c == 0 && !(self.sps.implicit_rdpcm_enabled_flag && self.cu.bypass),
            depth,
        };
        // (Its average is led over to the edges in any case.)
        let manner = Manner {
            lead: manner.lead || c == 0 && mode == 1,
            ..manner
        };
        predict(&mut self.own.now[c][at..], stride, n, &mut r, mode, manner);
    }
    /// Of the samples around a block only those count that are made from their own picture: the
    /// others are filled in here, and all of them are there then, if any is.
    fn only_still(
        &self,
        r: &mut Around<K::S>,
        there: &mut There,
        c: usize,
        (x, y): (i32, i32),
        n: usize,
    ) {
        let halved = self.halved_of(c);
        let still = |x: i32, y: i32| {
            let at = self.at4(x << halved[0], self.y0 + (y << halved[1]));
            self.own.marks[at] & mark::STILL != 0
        };
        let count = 4 * n + 1;
        let mut known = [false; 129];
        for (i, known) in known[..count].iter_mut().enumerate() {
            *known = match i {
                _ if i < 2 * n => {
                    // (From the lowest one up.)
                    let down = 2 * n - 1 - i;
                    let has = if down < n {
                        down < there.left
                    } else {
                        down - n < there.below
                    };
                    has && still(x - 1, y + down as i32)
                }
                _ if i == 2 * n => there.corner && still(x - 1, y - 1),
                _ => {
                    let along = i - 2 * n - 1;
                    let has = if along < n {
                        along < there.up
                    } else {
                        along - n < there.right
                    };
                    has && still(x + along as i32, y - 1)
                }
            };
        }
        let Some(first) = known[..count].iter().position(|known| *known) else {
            *there = There::default();
            return;
        };
        let value = r[first];
        r[..first].fill(value);
        for i in first + 1..count {
            if !known[i] {
                r[i] = r[i - 1];
            }
        }
        *there = There {
            below: n,
            left: n,
            corner: true,
            up: n,
            right: n,
        };
    }

    // -- transforms ------------------------------------------------------------------------------

    /// Marks the edges of a transform of luma, for the filter.
    fn mark_transform(&mut self, x: i32, y: i32, size: i32, filled: bool) {
        let across = (size >> 2) as usize;
        if x & 7 == 0 && (x != self.x0 || self.edges[0]) {
            for y in (y..y + size).step_by(4) {
                let at = self.at4(x, y);
                self.own.marks[at] |= mark::LEFT;
            }
        }
        if y & 7 == 0 && (y != self.y0 || self.edges[1]) {
            let at = self.at4(x, y);
            for m in &mut self.own.marks[at..at + across] {
                *m |= mark::TOP;
            }
        }
        if filled {
            for y in (y..y + size).step_by(4) {
                let at = self.at4(x, y);
                for m in &mut self.own.marks[at..at + across] {
                    *m |= mark::FILLED;
                }
            }
        }
    }

    /// `base`: where the block of which this is the `part`th quarter begins. `above`: which of
    /// chroma's blocks have anything there.
    #[allow(clippy::too_many_arguments)]
    fn transform_tree(
        &mut self,
        (x, y): (i32, i32),
        base: (i32, i32),
        log2: u32,
        deep: u32,
        deepest: u32,
        part: usize,
        above: Filled,
    ) -> Done {
        let least = self.sps.log2_min_luma_transform_block_size_minus2 + 2;
        let most = least + self.sps.log2_diff_max_min_luma_transform_block_size;
        let parted = self.cu.still && self.cu.parts != (1, 1) && deep == 0;
        // One in parts is divided at once where it may not be divided any further.
        let at_once = !self.cu.still
            && self.sps.max_transform_hierarchy_depth_inter == 0
            && self.cu.parts != (1, 1)
            && deep == 0;
        let split = if log2 <= most && log2 > least && deep < deepest && !parted {
            self.bin(SPLIT_TRANSFORM + 5 - log2 as usize)
        } else {
            log2 > most || parted || at_once && log2 > least
        };
        if split && log2 <= 2 {
            return Err(Damaged);
        }
        // A block of 4 x 4 has its chroma with the last of the four, as said above it.
        let mut chroma = above;
        if self.planes > 1 && (log2 > 2 || self.halved == [0; 2]) {
            let two = self.halved == [1, 0] && (!split || log2 == 3);
            for filled in &mut chroma {
                if *filled == [false; 2] {
                    continue;
                }
                filled[0] = self.bin(CBF_CHROMA + deep as usize);
                filled[1] = two && self.bin(CBF_CHROMA + deep as usize);
            }
        } else if self.planes == 1 {
            chroma = Filled::default();
        }
        if split {
            let half = 1 << (log2 - 1);
            for (i, (dx, dy)) in [(0, 0), (half, 0), (0, half), (half, half)]
                .into_iter()
                .enumerate()
            {
                let at = (x + dx, y + dy);
                self.transform_tree(at, (x, y), log2 - 1, deep + 1, deepest, i, chroma)?;
            }
            return Ok(());
        }
        let any_chroma = chroma != Filled::default();
        let luma = if self.cu.still || deep != 0 || any_chroma {
            self.bin(CBF_LUMA + usize::from(deep == 0))
        } else {
            true
        };
        self.transform_unit((x, y), base, log2, part, luma, chroma)
    }

    fn transform_unit(
        &mut self,
        (x, y): (i32, i32),
        base: (i32, i32),
        log2: u32,
        part: usize,
        luma: bool,
        chroma: Filled,
    ) -> Done {
        let any_chroma = chroma != Filled::default();
        if luma || any_chroma {
            if self.pps.cu_qp_delta_enabled_flag && !self.group.coded {
                self.read_delta()?;
            }
            if any_chroma && !self.cu.bypass && self.more {
                self.read_chroma_offsets();
            }
        }
        self.mark_transform(x, y, 1 << log2, luma);
        let still = self.cu.still;
        let line = (y - self.y0) as usize;
        let mode = self.own.modes[self.at4(x, y)];
        if still {
            self.predict(0, (x as usize, line), log2, mode);
        }
        let alike = self.more
            && luma
            && self.pps.cross_component_prediction_enabled_flag
            && self.halved == [0; 2]
            && self.planes > 1;
        if luma {
            self.residual(0, (x as usize, line), log2, mode, alike)?;
        }
        if self.planes == 1 {
            return Ok(());
        }
        let halved = self.halved;
        let ((x, y), log2) = match (log2, halved) {
            (_, [0, 0]) => ((x, y), log2),
            (2, _) if part == 3 => (base, 2),
            (2, _) => return Ok(()),
            _ => ((x, y), log2 - 1),
        };
        // Which part of the block it is, for its mode.
        let half = 1 << (self.cu.log2 - 1);
        let of = usize::from(x - self.cu.x >= half) + 2 * usize::from(y - self.cu.y >= half);
        let of = if self.cu.parts == (2, 2) { of } else { 0 };
        let (mode, as_luma) = (self.cu.modes[of], self.cu.as_luma[of]);
        let (x, line) = (x as usize >> halved[0], (y - self.y0) as usize >> halved[1]);
        let blocks = if halved == [1, 0] { 2 } else { 1 };
        for c in 1..3 {
            let mut scale = 0;
            if alike && (!still || as_luma) {
                scale = self.read_likeness(c - 1);
            }
            for i in 0..blocks {
                let at = (x, line + (i << log2));
                if still {
                    self.predict(c, at, log2, mode);
                }
                if chroma[c - 1][i] {
                    self.residual_like(c, at, log2, mode, scale)?;
                } else if scale != 0 {
                    self.only_like(c, at, log2, scale);
                }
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
            let cabac = &mut self.reader.cabac;
            if v == 5 {
                let mut k = 0;
                while cabac.bypass() {
                    v += 1 << k;
                    k += 1;
                    if k > 7 {
                        return Err(Damaged);
                    }
                }
                v += cabac.bypass_bits(k) as i32;
            }
            if cabac.bypass() {
                v = -v;
            }
        }
        let more = 3 * (self.depth[0] as i32 - 8);
        if v < -(26 + more) || v > 25 + more {
            return Err(Damaged);
        }
        self.group.coded = true;
        self.group.delta = v;
        self.quantisers();
        Ok(())
    }
    /// What chroma's quantisers are moved by from here on (7.3.8.15).
    fn read_chroma_offsets(&mut self) {
        if !self.slice().header.cu_chroma_qp_offset_enabled_flag || self.group.offsets_coded {
            return;
        }
        self.group.offsets_coded = true;
        self.reader.chroma_offsets = [0; 2];
        if self.bin(QP_OFFSET) {
            let most = self.pps.chroma_qp_offset_list_len_minus1 as usize;
            let mut i = 0;
            while i < most && self.bin(QP_OFFSET_IDX) {
                i += 1;
            }
            let of = |list: &[i32]| list.get(i).copied().unwrap_or(0).clamp(-12, 12);
            self.reader.chroma_offsets = [
                of(&self.pps.cb_qp_offset_list),
                of(&self.pps.cr_qp_offset_list),
            ];
        }
        self.quantisers();
    }
    /// How much of what luma adds a plane of chroma adds as well, in eighths (7.3.8.12).
    fn read_likeness(&mut self, c: usize) -> i32 {
        let mut v = 0;
        while v < 4 && self.bin(RES_SCALE + 4 * c + v) {
            v += 1;
        }
        if v == 0 {
            return 0;
        }
        let scale = 1 << (v - 1);
        if self.bin(RES_SIGN + c) {
            -scale
        } else {
            scale
        }
    }
}
