//! What a picture says: its blocks and their coefficients, all of it before anything is made, for the
//! next picture's odds depend on every symbol of this one (sections 6.4, 6.5 and 9.3).

use super::boolean::Bools;
use super::odds::*;
use super::scan::*;
use super::tables::*;
use crate::bitstream::vp9::Vp9FrameHeader;

/// How far a block is moved, in eighths of a sample: down, and across.
pub(super) type Far = [i16; 2];

/// What is known of a block of 8 x 8, for those after it and for the next picture.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Moved {
    pub far: [Far; 2],
    /// From which of the three pictures: 1 to 3; 0 for none.
    pub refs: [u8; 2],
    pub mode: u8,
    pub tx: u8,
    pub filter: u8,
    /// It has no coefficients.
    pub skip: bool,
    /// Its quarters are blocks of their own.
    pub small: bool,
}

/// The modes of a block that is taken from other pictures: as the nearest neighbour, as the next one,
/// standing still or anew. Below them are those of one made from its own picture.
pub(super) const NEAREST: u8 = 10;
pub(super) const NEAR: u8 = 11;
pub(super) const STILL: u8 = 12;
pub(super) const ANEW: u8 = 13;
/// Blocks smaller than 8 x 8 have a lower number.
pub(super) const EIGHT: u8 = 3;

/// A block, as it is to be made.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Block {
    /// Its place in blocks of 8 x 8.
    pub row: u16,
    pub column: u16,
    pub size: u8,
    /// The size of its transforms, of luma and of chroma.
    pub tx: [u8; 2],
    /// It has no coefficients at all.
    pub empty: bool,
    /// How strongly its edges are smoothed.
    pub level: u8,
    /// Which filter makes samples between others.
    pub filter: u8,
    pub refs: [u8; 2],
    /// Of its quarters, and of chroma.
    pub modes: [u8; 4],
    pub chroma_mode: u8,
    /// Of its quarters, from either picture.
    pub far: [[Far; 2]; 4],
}

/// The blocks of a tile in one row of blocks of 64 x 64.
#[derive(Clone, Debug, Default)]
pub(super) struct Part {
    /// The first column of the tile.
    pub first: usize,
    pub blocks: Vec<Block>,
    /// For each transform of those that are not empty and lie in the picture: how many of its
    /// coefficients are not zero, and of what kind it is, in the upper two bits.
    pub counts: Vec<u16>,
    pub coefficients: Coefficients,
    /// All of it could be read.
    pub whole: bool,
}
impl Part {
    /// (What it has room for stays.)
    fn clear(&mut self) {
        self.blocks.clear();
        self.counts.clear();
        self.coefficients.many = 0;
        self.whole = false;
    }
}
/// Coefficients that are not zero: the place of each in the lower ten bits, and the value.
#[derive(Clone, Debug, Default)]
pub(super) struct Coefficients {
    /// With room for more: what lies beyond the last one is nobody's.
    all: Vec<u32>,
    many: usize,
}
impl Coefficients {
    pub fn get(&self) -> &[u32] {
        &self.all[..self.many]
    }
    /// Room for the largest transform.
    #[inline(always)]
    fn room(&mut self) -> &mut [u32; 1024] {
        if self.all.len() < self.many + 1024 {
            self.all.resize((self.many + 1024).next_power_of_two(), 0);
        }
        self.all[self.many..].first_chunk_mut().expect("as many")
    }
}

/// What is known of the blocks above, by column of the picture.
#[derive(Default)]
pub(super) struct Above {
    /// By blocks of 8 x 8.
    parts: Vec<u8>,
    predicted: Vec<u8>,
    /// The modes of the lower two quarters (of a picture made of itself alone), and the motion of the
    /// left one of them (of a small block).
    modes: Vec<[u8; 2]>,
    pub far: Vec<[Far; 2]>,
    /// By blocks of 4 x 4 of each plane.
    filled: [Vec<u8>; 3],
}
/// And to the left, in the row at hand.
#[derive(Clone, Default)]
pub(super) struct Left {
    parts: [u8; 8],
    predicted: [u8; 8],
    /// The modes of the right two quarters, and the motion of the upper one of them.
    modes: [[u8; 2]; 8],
    pub far: [[Far; 2]; 8],
    filled: [[u8; 16]; 3],
}

/// What stays from one picture to the next.
#[derive(Default)]
pub(super) struct Reader {
    /// Odds that were kept for later pictures.
    kept: [Odds; 4],
    /// How the blocks of the last picture moved, and that one's size.
    last: Vec<Moved>,
    last_size: [u32; 2],
    last_shown: bool,
    last_was_key: bool,
    /// Which segment each block of 8 x 8 is of.
    segments: Vec<u8>,
    above: Above,
    moves: Vec<Moved>,
    new_segments: Vec<u8>,
}

/// One picture being read.
pub(super) struct Reading<'a> {
    pub header: &'a Vp9FrameHeader,
    pub odds: Odds,
    likely: Box<[[[Likely; 2]; 2]; 4]>,
    pub counts: Counts,
    tx_mode: u8,
    /// The filter for samples between others (4: each block says its own).
    pub filter: u8,
    pub both: Both,
    /// With two pictures one of them is always this one, and the other one of these.
    pub fixed: u8,
    pub other: [u8; 2],
    pub rows: usize,
    pub columns: usize,
    halved: [usize; 2],
    /// Quantisers of each segment: of luma and of chroma, the first coefficient's and the others'.
    quantisers: [[[u32; 2]; 2]; 8],
    levels: [[[u8; 2]; 4]; 8],
    depth: u32,
    lossless: bool,
    intra: bool,
    /// The last picture's motion counts.
    pub earlier: bool,
    pub above: &'a mut Above,
    pub moves: &'a mut [Moved],
    pub last: &'a [Moved],
    segments: &'a [u8],
    new_segments: &'a mut [u8],
    energy: Box<[u8; 1024]>,
}
/// A tile being read.
pub(super) struct Tile<'a> {
    pub bools: Bools<'a>,
    pub left: Left,
    /// Its columns.
    pub first: usize,
    pub end: usize,
}
/// Nothing sensible.
pub(super) struct Damaged;
pub(super) type Done<T = ()> = Result<T, Damaged>;

impl Reader {
    /// Reads a picture whose header is known: `parts` are its rows of blocks of 64 x 64, one after the
    /// other, each with its tiles. `false` if it breaks off somewhere.
    pub fn read(&mut self, header: &Vp9FrameHeader, data: &[u8], parts: &mut Vec<Part>) -> bool {
        let size = [header.width, header.height];
        let [columns, rows] = size.map(|v| v.div_ceil(8) as usize);
        let side_by_side = 1 << header.tile_cols_log2;
        parts.iter_mut().for_each(Part::clear);
        parts.resize_with(rows.div_ceil(8) * side_by_side, Part::default);
        for (i, part) in parts.iter_mut().enumerate() {
            part.first = tile_at(i % side_by_side, columns, header.tile_cols_log2);
        }
        let intra = header.is_intra();
        let grown = self.last_size != size;
        if intra || header.error_resilient_mode {
            // (Nothing from before counts: see `setup_past_independence`.)
            let all = header.is_keyframe()
                || header.error_resilient_mode
                || header.reset_frame_context == 3;
            for (i, kept) in self.kept.iter_mut().enumerate() {
                let one = header.reset_frame_context == 2
                    && i == usize::from(header.coded_frame_context_idx);
                if all || one {
                    *kept = Odds::default();
                }
            }
            self.segments.clear();
        }
        if grown {
            self.segments.clear();
        }
        self.segments.resize(rows * columns, 0);
        self.new_segments.clear();
        self.new_segments.resize(rows * columns, 0);
        std::mem::swap(&mut self.moves, &mut self.last);
        self.moves.clear();
        self.moves.resize(rows * columns, Moved::default());
        let earlier = !grown && self.last_shown && !header.error_resilient_mode && !intra;
        let after_key = self.last_was_key;
        (self.last_size, self.last_shown) = (size, header.show_frame);
        self.last_was_key = header.is_keyframe();

        let start = header.uncompressed_header_size;
        let split = start + usize::from(header.header_size_in_bytes);
        let (Some(first), Some(tiles)) = (data.get(start..split), data.get(split..)) else {
            return false;
        };
        let index = usize::from(header.frame_context_idx);
        let mut odds = self.kept[index].clone();
        let Some(mut bools) = Bools::new(first) else {
            return false;
        };
        let (tx_mode, both) = odds.read(&mut bools, header);
        if bools.overrun() {
            return false;
        }
        self.above.clear(columns);
        let bias = header.ref_frame_sign_bias;
        let (fixed, other) = if bias[0] == bias[1] {
            (3, [1, 2])
        } else if bias[0] == bias[2] {
            (2, [1, 3])
        } else {
            (1, [2, 3])
        };
        let mut it = Reading {
            header,
            likely: odds.likely(),
            odds,
            counts: Counts::default(),
            tx_mode,
            filter: header.interpolation_filter.libvpx_value() as u8,
            both,
            fixed,
            other,
            rows,
            columns,
            halved: [
                usize::from(header.color.subsampling_x),
                usize::from(header.color.subsampling_y),
            ],
            quantisers: std::array::from_fn(|segment| {
                let (dc, ac, chroma_dc, chroma_ac) = header.segment_dequant(segment);
                [[dc, ac], [chroma_dc, chroma_ac]].map(|two| two.map(|v| v as u32))
            }),
            levels: std::array::from_fn(|segment| header.segment_filter_levels(segment)),
            depth: u32::from(header.color.bit_depth),
            lossless: header.lossless(),
            intra,
            earlier,
            above: &mut self.above,
            moves: &mut self.moves,
            last: &self.last,
            segments: &self.segments,
            new_segments: &mut self.new_segments,
            energy: Box::new([0; 1024]),
        };
        if !it.tiles(tiles, parts) {
            return false;
        }
        let Reading {
            mut odds, counts, ..
        } = it;
        if !header.error_resilient_mode && !header.frame_parallel_decoding_mode {
            let before = &self.kept[index];
            odds.learn_coefficients(before, &counts, after_key && !intra);
            if !intra {
                odds.learn(before, &counts, header, tx_mode);
            }
        }
        if header.refresh_frame_context {
            self.kept[index] = odds;
        }
        if header.segmentation.enabled && header.segmentation.update_map {
            std::mem::swap(&mut self.segments, &mut self.new_segments);
        }
        true
    }
}
impl Above {
    fn clear(&mut self, columns: usize) {
        // (Blocks may reach beyond the picture.)
        let wide = columns.next_multiple_of(8) + 8;
        for line in [&mut self.parts, &mut self.predicted] {
            line.clear();
            line.resize(wide, 0);
        }
        self.modes.clear();
        self.modes.resize(wide, [0; 2]);
        self.far.clear();
        self.far.resize(wide, [[0; 2]; 2]);
        for line in &mut self.filled {
            line.clear();
            line.resize(2 * wide, 0);
        }
    }
}

/// Where a tile begins, of so many, in blocks of 8 x 8.
fn tile_at(tile: usize, blocks: usize, log2: u8) -> usize {
    let large = blocks.div_ceil(8);
    (((tile * large) >> log2) << 3).min(blocks)
}

impl<'a> Reading<'a> {
    fn tiles(&mut self, mut data: &[u8], parts: &mut [Part]) -> bool {
        let (across, down) = (self.header.tile_cols_log2, self.header.tile_rows_log2);
        let (across_all, all) = (1usize << across, 1usize << (across + down));
        for i in 0..all {
            let long = if i + 1 == all {
                data.len()
            } else {
                let Some((long, rest)) = data.split_first_chunk::<4>() else {
                    return false;
                };
                data = rest;
                u32::from_be_bytes(*long) as usize
            };
            let Some((own, rest)) = data.split_at_checked(long) else {
                return false;
            };
            data = rest;
            let (column, row) = (i % across_all, i >> across);
            let Some(bools) = Bools::new(own) else {
                return false;
            };
            let mut tile = Tile {
                bools,
                left: Left::default(),
                first: tile_at(column, self.columns, across),
                end: tile_at(column + 1, self.columns, across),
            };
            let rows = [row, row + 1].map(|row| tile_at(row, self.rows, down));
            for row in (rows[0]..rows[1]).step_by(8) {
                let part = &mut parts[row / 8 * across_all + column];
                if self.row(&mut tile, row, part).is_err() {
                    return false;
                }
                part.whole = true;
            }
        }
        true
    }
    fn row(&mut self, tile: &mut Tile, row: usize, part: &mut Part) -> Done {
        tile.left = Left::default();
        for column in (tile.first..tile.end).step_by(8) {
            self.divided(tile, part, (row, column), 12)?;
            if tile.bools.overrun() {
                return Err(Damaged);
            }
        }
        Ok(())
    }

    /// A block of 64 x 64, or a quarter of the next larger one, which may be divided.
    fn divided(
        &mut self,
        tile: &mut Tile,
        part: &mut Part,
        (row, column): (usize, usize),
        size: u8,
    ) -> Done {
        if row >= self.rows || column >= self.columns {
            return Ok(());
        }
        let wide = usize::from(WIDE[usize::from(size)]);
        let half = wide / 2;
        let (rows, columns) = (row + half < self.rows, column + half < self.columns);
        // Whether the blocks above and to the left are narrower than this one.
        let log2 = wide.trailing_zeros() as usize;
        let bit = 8 >> log2;
        let above = self.above.parts[column..column + wide]
            .iter()
            .any(|v| v & bit != 0);
        let left = tile.left.parts[row & 7..][..wide]
            .iter()
            .any(|v| v & bit != 0);
        let ctx = log2 * 4 + 2 * usize::from(left) + usize::from(above);
        let odds = match self.intra {
            true => &KEY_PARTITION[ctx],
            false => &self.odds.partition[ctx],
        };
        let how = match (rows, columns) {
            (true, true) => symbol(&mut tile.bools, &PARTITIONS, odds),
            (false, true) => 1 + 2 * usize::from(tile.bools.read(odds[1])),
            (true, false) => 2 + usize::from(tile.bools.read(odds[2])),
            (false, false) => 3,
        };
        self.counts.partition[ctx][how] += 1;
        let parts = PARTS[how][usize::from(size)];
        if parts > 12
            || parts >= EIGHT && CHROMA[usize::from(parts)][self.halved[0]][self.halved[1]] > 12
        {
            return Err(Damaged);
        }
        if parts < EIGHT || how == 0 {
            self.block(tile, part, (row, column), parts)?;
        } else {
            match how {
                1 => {
                    self.block(tile, part, (row, column), parts)?;
                    if rows {
                        self.block(tile, part, (row + half, column), parts)?;
                    }
                }
                2 => {
                    self.block(tile, part, (row, column), parts)?;
                    if columns {
                        self.block(tile, part, (row, column + half), parts)?;
                    }
                }
                _ => {
                    for (down, across) in [(0, 0), (0, half), (half, 0), (half, half)] {
                        self.divided(tile, part, (row + down, column + across), parts)?;
                    }
                    return Ok(());
                }
            }
        }
        // (How many blocks of 4 x 4 the parts are wide and high, as a mask.)
        let narrow = |four: usize| 15u8 >> four.trailing_zeros();
        let (across, down) = fours(parts);
        fill(&mut self.above.parts[column..], wide, narrow(across));
        fill(&mut tile.left.parts[row & 7..], wide, narrow(down));
        Ok(())
    }

    fn block(
        &mut self,
        tile: &mut Tile,
        part: &mut Part,
        (row, column): (usize, usize),
        size: u8,
    ) -> Done {
        let of = usize::from(size);
        let (wide, high) = (usize::from(WIDE[of]), usize::from(HIGH[of]));
        let there = [row > 0, column > tile.first];
        // (Of those that lie in the picture.)
        let (inside, below) = (wide.min(self.columns - column), high.min(self.rows - row));
        let at = row * self.columns + column;
        let (up, beside) = (
            there[0].then(|| self.moves[at - self.columns]),
            there[1].then(|| self.moves[at - 1]),
        );
        let mut b = Block {
            row: row as u16,
            column: column as u16,
            size,
            filter: 3,
            ..Block::default()
        };
        let line = row & 7;

        let segment = self.segment(tile, (row, column), (wide, high), (inside, below));
        let features = &self.header.segmentation;
        let feature = |which: usize| {
            (features.enabled && features.feature_enabled[segment][which])
                .then(|| features.feature_data[segment][which])
        };
        let (fixed_ref, always_skip) = (feature(2), feature(3).is_some());
        let mut skip = always_skip;
        if !skip {
            let of = |beside: &Option<Moved>| usize::from(beside.is_some_and(|b| b.skip));
            let ctx = of(&up) + of(&beside);
            skip = tile.bools.read(self.odds.skip[ctx]);
            self.counts.skip[ctx][usize::from(skip)] += 1;
        }
        let mut inter = false;
        if !self.intra {
            inter = match fixed_ref {
                Some(picture) => picture != 0,
                None => {
                    let still = |m: &Moved| m.refs[0] == 0;
                    let ctx = match (&up, &beside) {
                        (Some(a), Some(l)) if still(a) && still(l) => 3,
                        (Some(a), Some(l)) => usize::from(still(a) || still(l)),
                        (Some(one), None) | (None, Some(one)) => 2 * usize::from(still(one)),
                        (None, None) => 0,
                    };
                    let inter = tile.bools.read(self.odds.inter[ctx]);
                    self.counts.inter[ctx][usize::from(inter)] += 1;
                    inter
                }
            };
        }
        // Transforms may be smaller than the block.
        let most = MOST_TX[of];
        let mut tx = most.min(self.tx_mode.min(3));
        if (!skip || !inter) && self.tx_mode == 4 && size >= EIGHT {
            let of = |beside: Moved| if beside.skip { most } else { beside.tx };
            let (above, left) = match (up, beside) {
                (Some(a), Some(l)) => (of(a), of(l)),
                (Some(one), None) | (None, Some(one)) => (of(one), of(one)),
                (None, None) => (most, most),
            };
            let ctx = usize::from(above + left > most);
            let odds = &self.odds.tx[usize::from(most) - 1][ctx];
            tx = match most {
                1 => symbol(&mut tile.bools, &TX_1, &[odds[0]]),
                2 => symbol(&mut tile.bools, &TX_2, &[odds[0], odds[1]]),
                _ => symbol(&mut tile.bools, &TX_3, odds),
            } as u8;
            self.counts.tx[usize::from(most) - 1][ctx][usize::from(tx)] += 1;
        }
        if inter {
            self.taken(tile, &mut b, (up, beside), fixed_ref, always_skip)?;
        } else {
            self.modes(tile, &mut b, there);
        }

        let chroma = CHROMA[of.max(usize::from(EIGHT))][self.halved[0]][self.halved[1]];
        if chroma > 12 {
            return Err(Damaged);
        }
        let chroma_tx = if size < EIGHT {
            0
        } else {
            tx.min(MOST_TX[usize::from(chroma)])
        };
        b.tx = [tx, chroma_tx];
        if skip {
            self.nothing(tile, (row, column), (wide, high));
        } else {
            let before = part.counts.len();
            let some = self.coefficients(tile, part, &b, inter, self.quantisers[segment]);
            // (What came to nothing is as if it had been said, but for the smallest blocks.)
            if inter && size >= EIGHT && !some {
                skip = true;
                part.counts.truncate(before);
            }
        }
        let kind = usize::from(b.modes[3] >= NEAREST && b.modes[3] != STILL);
        b.level = self.levels[segment][usize::from(b.refs[0])][kind];

        let moved = Moved {
            far: b.far[3],
            refs: b.refs,
            mode: b.modes[3],
            tx,
            filter: b.filter,
            skip,
            small: size < EIGHT,
        };
        for line in self.moves[at..].chunks_mut(self.columns).take(below) {
            if inside == wide {
                fill(line, wide, moved);
            } else {
                line[..inside].fill(moved);
            }
        }
        if self.intra {
            self.above.modes[column..column + wide].fill([b.modes[2], b.modes[3]]);
            tile.left.modes[line..line + high].fill([b.modes[1], b.modes[3]]);
        } else if size < EIGHT {
            self.above.far[column] = b.far[2];
            tile.left.far[line] = b.far[1];
        }
        b.empty = skip;
        part.blocks.push(b);
        Ok(())
    }

    /// Which segment a block is of (6.4.7, 6.4.12).
    fn segment(
        &mut self,
        tile: &mut Tile,
        (row, column): (usize, usize),
        (wide, high): (usize, usize),
        (inside, below): (usize, usize),
    ) -> usize {
        let segmentation = &self.header.segmentation;
        if !segmentation.enabled {
            return 0;
        }
        let at = row * self.columns + column;
        let segment = if self.intra {
            match segmentation.update_map {
                true => symbol(&mut tile.bools, &SEGMENTS, &segmentation.tree_probs),
                false => 0,
            }
        } else {
            let lines = (0..below).map(|y| &self.segments[at + y * self.columns..][..inside]);
            let before = usize::from(lines.flatten().copied().min().unwrap_or(0));
            let mut as_before = !segmentation.update_map;
            if segmentation.update_map && segmentation.temporal_update {
                let line = row & 7;
                let ctx = self.above.predicted[column] + tile.left.predicted[line];
                as_before = tile.bools.read(segmentation.pred_probs[usize::from(ctx)]);
                self.above.predicted[column..column + wide].fill(u8::from(as_before));
                tile.left.predicted[line..line + high].fill(u8::from(as_before));
            }
            match as_before {
                true => before,
                false => symbol(&mut tile.bools, &SEGMENTS, &segmentation.tree_probs),
            }
        };
        for y in 0..below {
            self.new_segments[at + y * self.columns..][..inside].fill(segment as u8);
        }
        segment
    }

    /// The modes of a block made from its own picture (6.4.6, 6.4.15).
    fn modes(&mut self, tile: &mut Tile, b: &mut Block, there: [bool; 2]) {
        let (line, column) = (usize::from(b.row) & 7, usize::from(b.column));
        let (across, down) = fours(b.size);
        // (Of a larger block all quarters are alike.)
        let (across, down) = (across.min(2), down.min(2));
        for y in (0..2).step_by(down) {
            for x in (0..2).step_by(across) {
                let mode = if self.intra {
                    let above = match (y, there[0]) {
                        (1, _) => b.modes[x],
                        (_, true) => self.above.modes[column][x],
                        _ => 0,
                    };
                    let left = match (x, there[1]) {
                        (1, _) => b.modes[2 * y],
                        (_, true) => tile.left.modes[line][y],
                        _ => 0,
                    };
                    let odds = &KEY_MODE[usize::from(above)][usize::from(left)];
                    symbol(&mut tile.bools, &MODES, odds)
                } else {
                    let ctx = if b.size < EIGHT {
                        0
                    } else {
                        usize::from(GROUP[usize::from(b.size)])
                    };
                    let mode = symbol(&mut tile.bools, &MODES, &self.odds.mode[ctx]);
                    self.counts.mode[ctx][mode] += 1;
                    mode
                };
                for i in 0..down {
                    b.modes[2 * (y + i) + x..][..across].fill(mode as u8);
                }
            }
        }
        let mode = usize::from(b.modes[3]);
        let odds = match self.intra {
            true => &KEY_CHROMA_MODE[mode],
            false => &self.odds.chroma_mode[mode],
        };
        let chroma = symbol(&mut tile.bools, &MODES, odds);
        self.counts.chroma_mode[mode][chroma] += 1;
        b.chroma_mode = chroma as u8;
    }

    // -- coefficients ---------------------------------------------------------------------------

    /// A block without any.
    fn nothing(
        &mut self,
        tile: &mut Tile,
        (row, column): (usize, usize),
        (wide, high): (usize, usize),
    ) {
        for c in 0..3 {
            let [x, y] = if c == 0 { [0; 2] } else { self.halved };
            fill(
                &mut self.above.filled[c][(2 * column) >> x..],
                (2 * wide) >> x,
                0,
            );
            fill(
                &mut tile.left.filled[c][(2 * (row & 7)) >> y..],
                (2 * high) >> y,
                0,
            );
        }
    }
    /// Reads those of a block; says whether there are any.
    fn coefficients(
        &mut self,
        tile: &mut Tile,
        part: &mut Part,
        b: &Block,
        inter: bool,
        quantisers: [[u32; 2]; 2],
    ) -> bool {
        let mut some = false;
        for c in 0..3 {
            let chroma = usize::from(c > 0);
            let by = quantisers[chroma];
            some |= match b.tx[chroma] {
                0 => self.plane::<16, 1>(tile, part, b, c, inter, by, &PLACES_4),
                1 => self.plane::<64, 2>(tile, part, b, c, inter, by, &PLACES_8),
                2 => self.plane::<256, 4>(tile, part, b, c, inter, by, &PLACES_16),
                _ => self.plane::<1024, 8>(tile, part, b, c, inter, by, &PLACES_32),
            };
        }
        some
    }
    /// Those of a plane, in transforms of `N` places, `SIDE` times 4 a side.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn plane<const N: usize, const SIDE: usize>(
        &mut self,
        tile: &mut Tile,
        part: &mut Part,
        b: &Block,
        c: usize,
        inter: bool,
        quantiser: [u32; 2],
        orders: &[[Place; N]],
    ) -> bool {
        let of = usize::from(b.size.max(EIGHT));
        let (row, column) = (usize::from(b.row), usize::from(b.column));
        let (tx, chroma) = (SIDE.ilog2() as usize, usize::from(c > 0));
        let [half_x, half_y] = if c == 0 { [0; 2] } else { self.halved };
        // In blocks of 4 x 4 of the plane: where it begins, how large it is, and where the picture
        // ends.
        let (x4, y4) = ((2 * column) >> half_x, (2 * (row & 7)) >> half_y);
        let (wide, high) = (
            (2 * usize::from(WIDE[of])) >> half_x,
            (2 * usize::from(HIGH[of])) >> half_y,
        );
        let end_x = (((2 * self.columns) >> half_x) - x4).min(wide);
        let end_y = (((2 * self.rows) >> half_y) - ((2 * row) >> half_y)).min(high);
        let above = &mut self.above.filled[c][x4..x4 + wide];
        let left = &mut tile.left.filled[c][y4..y4 + high];
        let tokens = Tokens {
            odds: &self.likely[tx][chroma][usize::from(inter)],
            quantiser,
            depth: self.depth,
            half: tx == 3,
        };
        let counts = &mut self.counts.coefficients[tx][chroma][usize::from(inter)];
        // The transform goes by how a block is made from the picture itself.
        let one = match (c, tx) {
            _ if inter || self.lossless => Some(0),
            (0, 0) if b.size < EIGHT => None,
            (0, 0..=2) => Some(KIND[usize::from(b.modes[3])]),
            _ => Some(0),
        };
        let mut some = false;
        for (y, left) in (0..end_y).step_by(SIDE).zip(left.as_chunks_mut::<SIDE>().0) {
            for (x, above) in (0..end_x)
                .step_by(SIDE)
                .zip(above.as_chunks_mut::<SIDE>().0)
            {
                // (What lies beyond the picture is as its last ones, or nothing.)
                let ctx = usize::from(*above != [0; SIDE]) + usize::from(*left != [0; SIDE]);
                let kind = one.unwrap_or_else(|| KIND[usize::from(b.modes[(2 * y + x) & 3])]);
                let more = tile.bools.read(tokens.odds[ctx][0]);
                counts[ctx][4 + usize::from(more)] += 1;
                let mut many = 0;
                if more {
                    // (Both ways or neither: the usual order.)
                    let order = &orders[usize::from(kind) % 3 % orders.len()];
                    let out = part.coefficients.room();
                    many = tokens.read(&mut tile.bools, order, ctx, counts, &mut self.energy, out);
                    part.coefficients.many += many;
                }
                part.counts.push(many as u16 | u16::from(kind) << 14);
                some |= more;
                *above = [u8::from(more); SIDE];
                *left = [u8::from(more); SIDE];
            }
        }
        // Beyond the picture there are none.
        if end_x < wide {
            above[end_x..].fill(0);
        }
        if end_y < high {
            left[end_y..].fill(0);
        }
        some
    }
}

/// Fills so many places, 16 at most and a power of two. (With a number known beforehand that is an
/// instruction or two.)
#[inline(always)]
fn fill<T: Copy>(line: &mut [T], many: usize, v: T) {
    #[inline(always)]
    fn with<T: Copy, const N: usize>(line: &mut [T], v: T) {
        *line.first_chunk_mut::<N>().expect("as many") = [v; N];
    }
    match many {
        1 => with::<T, 1>(line, v),
        2 => with::<T, 2>(line, v),
        4 => with::<T, 4>(line, v),
        8 => with::<T, 8>(line, v),
        _ => with::<T, 16>(line, v),
    }
}

/// Blocks of 4 x 4 in a block of each size, across and down.
pub(super) fn fours(size: u8) -> (usize, usize) {
    const SMALL: [(usize, usize); 3] = [(1, 1), (1, 2), (2, 1)];
    let of = usize::from(size);
    let large = || (2 * usize::from(WIDE[of]), 2 * usize::from(HIGH[of]));
    SMALL.get(of).copied().unwrap_or_else(large)
}

/// How the coefficients of a transform are read.
struct Tokens<'a> {
    odds: &'a Likely,
    quantiser: [u32; 2],
    depth: u32,
    /// Those of the largest transforms are divided by two.
    half: bool,
}
impl Tokens<'_> {
    /// Writes those that are not zero to `out`, and says how many they are. (That there is anything
    /// is known already.)
    #[inline(never)]
    fn read<const N: usize>(
        &self,
        bools: &mut Bools,
        places: &[Place; N],
        ctx: usize,
        counts: &mut Seen,
        energy: &mut [u8; 1024],
        out: &mut [u32; 1024],
    ) -> usize {
        let mut b = *bools;
        let (mut c, mut many) = (0, 0);
        let mut quantiser = self.quantiser[0];
        let (mut place, mut i) = (&places[0], ctx & 63);
        'more: loop {
            while !b.read(self.odds[i][1]) {
                counts[i][0] += 1;
                energy[usize::from(place.at) & 1023] = 0;
                c += 1;
                quantiser = self.quantiser[1];
                let Some(next) = places.get(c) else {
                    break 'more;
                };
                place = next;
                i = (usize::from(place.band) | place.around(energy)) & 63;
            }
            let odds = self.odds[i][2];
            let large = b.read(odds);
            counts[i][1 + usize::from(large)] += 1;
            let at = usize::from(place.at) & 1023;
            energy[at] = 1;
            let mut value = 1;
            if large {
                let odds = &LARGER[usize::from(odds)];
                let strong;
                if b.read(odds[0]) {
                    (b, value, strong) = self.larger(b, odds);
                } else if b.read(odds[1]) {
                    (value, strong) = (3 + u32::from(b.read(odds[2])), 3);
                } else {
                    (value, strong) = (2, 2);
                }
                energy[at] = strong;
            }
            let mut value = value.wrapping_mul(quantiser);
            if self.half {
                value >>= 1;
            }
            let minus = u32::from(b.read(128)).wrapping_neg();
            out[many & 1023] = ((value ^ minus).wrapping_sub(minus)) << 10 | at as u32;
            many += 1;
            c += 1;
            quantiser = self.quantiser[1];
            let Some(next) = places.get(c) else {
                break;
            };
            place = next;
            i = (usize::from(place.band) | place.around(energy)) & 63;
            let more = b.read(self.odds[i][0]);
            counts[i][4 + usize::from(more)] += 1;
            if !more {
                break;
            }
        }
        *bools = b;
        many
    }
    /// One larger than four, and how much that says of those beside it.
    #[inline(never)]
    fn larger<'b>(&self, mut b: Bools<'b>, odds: &[u8; 8]) -> (Bools<'b>, u32, u8) {
        let rest = |b: &mut Bools, odds: &[u8]| {
            odds.iter()
                .fold(0, |v, odds| v << 1 | u32::from(b.read(*odds)))
        };
        let (value, strong) = if !b.read(odds[3]) {
            match b.read(odds[4]) {
                false => (5 + rest(&mut b, &[159]), 4),
                true => (7 + rest(&mut b, &[165, 145]), 4),
            }
        } else if !b.read(odds[5]) {
            match b.read(odds[6]) {
                false => (11 + rest(&mut b, &[173, 148, 140]), 5),
                true => (19 + rest(&mut b, &[176, 155, 140, 135]), 5),
            }
        } else if !b.read(odds[7]) {
            (35 + rest(&mut b, &[180, 157, 141, 134, 130]), 5)
        } else {
            let high = rest(&mut b, &[255; 4][..self.depth as usize - 8]);
            (67 + (high << 14) + rest(&mut b, &LONGEST), 5)
        };
        (b, value, strong)
    }
}
/// The odds of the bits of the largest coefficients.
const LONGEST: [u8; 14] = [
    254, 254, 254, 252, 249, 243, 230, 196, 177, 153, 140, 133, 130, 129,
];
impl Place {
    /// How large those beside a coefficient are.
    #[inline(always)]
    fn around(&self, energy: &[u8; 1024]) -> usize {
        let [a, b] = self
            .near
            .map(|at| usize::from(energy[usize::from(at) & 1023]));
        (1 + a + b) >> 1
    }
}
