//! What a picture says: its blocks and their coefficients, all of it before anything is made, for the
//! next picture's odds depend on every symbol of this one (sections 6.4, 6.5 and 9.3).

use std::ops::{Deref, Range};
use std::sync::Arc;

use super::super::boolean::Bools;
use super::super::threads::Turn;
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
    pub blocks: Vec<Block>,
    pub coefficients: Coefficients,
    /// All of it could be read.
    pub whole: bool,
}
impl Part {
    /// (What it has room for stays.)
    fn clear(&mut self) {
        self.blocks.clear();
        self.coefficients.many = 0;
        self.whole = false;
    }
}
/// What the transforms have that lie in the picture and are not of an empty block, one after the
/// other: a word that tells of it ([`Residue`]), 0 where there is nothing, and its coefficients that are
/// not zero, each with its place in the lower ten bits.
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
    /// Room for the largest transform, and the word before it.
    #[inline(always)]
    fn room(&mut self) -> &mut [u32; 1025] {
        if self.all.len() < self.many + 1025 {
            self.all.resize((self.many + 1025).next_power_of_two(), 0);
        }
        self.all[self.many..].first_chunk_mut().expect("as many")
    }
}
/// The coefficients of a transform that has any.
#[derive(Clone, Copy)]
pub(super) struct Residue<'a> {
    pub list: &'a [u32],
    /// Whether its columns (1) and its rows (2) are of the sine transform.
    pub kind: u8,
    /// How far they reach ([`Place::reach`]).
    pub reach: u8,
}
impl<'a> Residue<'a> {
    /// The word before them, which is not zero, for there is at least one.
    #[inline(always)]
    fn word(many: usize, kind: u8, reach: u8) -> u32 {
        many as u32 | u32::from(kind) << 12 | u32::from(reach) << 16
    }
    /// Those of the next transform of a row, if it has any.
    #[inline(always)]
    pub fn next(rest: &mut &'a [u32]) -> Option<Self> {
        let word = *rest.split_off_first()?;
        if word == 0 {
            return None;
        }
        Some(Self {
            list: rest.split_off(..word as usize & 0xfff)?,
            kind: (word >> 12) as u8 & 3,
            reach: (word >> 16) as u8,
        })
    }
}

/// What is known of the blocks above, by column of the tile.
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

/// How the blocks of a picture moved, by columns of tiles: from which column of the picture on, how many
/// there are, and the blocks of 8 x 8 row by row.
#[derive(Default)]
pub(super) struct Moves {
    tiles: Vec<(usize, usize, Vec<Moved>)>,
    /// In which of them each eighth column lies.
    of: Vec<u8>,
}
impl Moves {
    #[inline(always)]
    pub fn at(&self, row: usize, column: usize) -> Option<&Moved> {
        let (first, wide, moves) = self.tiles.get(usize::from(*self.of.get(column / 8)?))?;
        moves.get(row * wide + column - first)
    }
}

/// What stays from one picture to the next.
#[derive(Default)]
pub(super) struct Reader {
    /// Odds that were kept for later pictures.
    kept: [Odds; 4],
    /// How the blocks of the last picture moved, and that one's size.
    last: Arc<Moves>,
    last_size: [u32; 2],
    last_shown: bool,
    last_was_key: bool,
    /// Which segment each block of 8 x 8 is of.
    segments: Arc<Vec<u8>>,
    /// Room for motions that nobody needs any more.
    room: Vec<Vec<Moved>>,
}

/// What all tiles of a picture go by.
pub(super) struct Rules {
    pub header: Vp9FrameHeader,
    pub odds: Odds,
    likely: Box<[[[Likely; 2]; 2]; 4]>,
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
    /// The last picture's motions, if they count.
    pub earlier: Option<Arc<Moves>>,
    segments: Arc<Vec<u8>>,
    data: Arc<Vec<u8>>,
    /// The bytes of each tile, row by row, as far as they are there.
    tiles: Vec<Range<usize>>,
}

/// All columns of a picture. (Each by itself: they go from thread to thread, and are large.)
#[allow(clippy::vec_box)]
pub(super) type Columns = Vec<Box<Column>>;
/// The tiles below each other in some columns of a picture: they have nothing to do with those beside
/// them, and so they can be read at the same time.
#[derive(Default)]
pub(super) struct Column {
    number: usize,
    /// Its columns of blocks of 8 x 8.
    pub first: usize,
    end: usize,
    above: Above,
    moves: Vec<Moved>,
    segments: Vec<u8>,
    counts: Counts,
    energy: Energy,
    /// Its rows of blocks of 64 x 64.
    pub parts: Vec<Part>,
    whole: bool,
}
/// How large the coefficients of a transform were, by their places.
struct Energy(Box<[u8; 1024]>);
impl Default for Energy {
    fn default() -> Self {
        Self(Box::new([0; 1024]))
    }
}

/// Some columns being read.
pub(super) struct Reading<'a> {
    pub rules: &'a Rules,
    pub first: usize,
    pub end: usize,
    pub above: &'a mut Above,
    pub moves: &'a mut [Moved],
    segments_now: &'a mut [u8],
    pub counts: &'a mut Counts,
    energy: &'a mut [u8; 1024],
}
impl Deref for Reading<'_> {
    type Target = Rules;
    fn deref(&self) -> &Rules {
        self.rules
    }
}
/// A tile being read.
pub(super) struct Tile<'a> {
    pub bools: Bools<'a>,
    pub left: Left,
}
/// Nothing sensible.
pub(super) struct Damaged;
pub(super) type Done<T = ()> = Result<T, Damaged>;

impl Reader {
    /// Reads a picture whose header is known into `columns`, one for each column of tiles. `false` if
    /// it breaks off somewhere. Those who wait for their `turn` help.
    pub fn read(
        &mut self,
        header: &Vp9FrameHeader,
        data: &Arc<Vec<u8>>,
        columns: &mut Columns,
        turn: &Turn<Box<Self>>,
    ) -> bool {
        let size = [header.width, header.height];
        let [wide, high] = size.map(|v| v.div_ceil(8) as usize);
        columns.resize_with(1 << header.tile_cols_log2, Box::default);
        for (i, column) in columns.iter_mut().enumerate() {
            let [first, end] = [i, i + 1].map(|i| tile_at(i, wide, header.tile_cols_log2));
            let moves = self.room.pop().unwrap_or_default();
            column.begin(i, first..end, high, moves);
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
        }
        if intra || header.error_resilient_mode || grown {
            self.segments = Arc::new(vec![0; high * wide]);
        }
        let earlier = !grown && self.last_shown && !header.error_resilient_mode && !intra;
        let after_key = self.last_was_key;
        (self.last_size, self.last_shown) = (size, header.show_frame);
        self.last_was_key = header.is_keyframe();
        let index = usize::from(header.frame_context_idx);
        let earlier = earlier.then(|| Arc::clone(&self.last));
        let segments = Arc::clone(&self.segments);
        let Some(rules) = Rules::new(header, data, self.kept[index].clone(), earlier, segments)
        else {
            return false;
        };
        let rules = Arc::new(rules);
        // (A short one is read before anybody else has come.)
        let read = {
            let rules = Arc::clone(&rules);
            move |column: &mut Box<Column>| column.read(&rules)
        };
        if data.len() < 2_000 {
            columns.iter_mut().for_each(read);
        } else {
            let all = columns.len();
            *columns = turn.together(std::mem::take(columns), read);
            if columns.len() < all {
                // (One went down with whoever read it.)
                return false;
            }
        }

        // What the next picture goes by.
        let mut moves = Moves::default();
        for (i, column) in columns.iter_mut().enumerate() {
            let wide = column.end - column.first;
            moves.of.resize(column.end.div_ceil(8), i as u8);
            let own = std::mem::take(&mut column.moves);
            moves.tiles.push((column.first, wide, own));
        }
        let whole = columns.iter().all(|column| column.whole);
        let (tx_mode, mut odds) = (rules.tx_mode, rules.odds.clone());
        drop(rules);
        if let Ok(old) = Arc::try_unwrap(std::mem::replace(&mut self.last, Arc::new(moves))) {
            let old = old.tiles.into_iter().map(|(_, _, moves)| moves);
            self.room.extend(old);
            self.room.truncate(64);
        }
        if !whole {
            return false;
        }
        if !header.error_resilient_mode && !header.frame_parallel_decoding_mode {
            let before = &self.kept[index];
            let (first, others) = columns.split_at_mut(1);
            let counts = &mut first[0].counts;
            others.iter().for_each(|other| counts.add(&other.counts));
            odds.learn_coefficients(before, counts, after_key && !intra);
            if !intra {
                odds.learn(before, counts, header, tx_mode);
            }
        }
        if header.refresh_frame_context {
            self.kept[index] = odds;
        }
        if header.segmentation.enabled && header.segmentation.update_map {
            let mut segments = Vec::with_capacity(high * wide);
            for row in 0..high {
                for column in columns.iter() {
                    let wide = column.end - column.first;
                    segments.extend(&column.segments[row * wide..][..wide]);
                }
            }
            self.segments = Arc::new(segments);
        }
        true
    }
}
impl Rules {
    fn new(
        header: &Vp9FrameHeader,
        data: &Arc<Vec<u8>>,
        mut odds: Odds,
        earlier: Option<Arc<Moves>>,
        segments: Arc<Vec<u8>>,
    ) -> Option<Self> {
        let start = header.uncompressed_header_size;
        let split = start + usize::from(header.header_size_in_bytes);
        let mut bools = Bools::new(data.get(start..split)?)?;
        let (tx_mode, both) = odds.read(&mut bools, header);
        if bools.overrun() {
            return None;
        }
        // Each tile is preceded by its length, but for the last one.
        let all = 1usize << (header.tile_cols_log2 + header.tile_rows_log2);
        let mut tiles = Vec::with_capacity(all);
        let mut at = split;
        for i in 0..all {
            let mut long = data.len() - at;
            if i + 1 < all {
                let Some(bytes) = data[at..].first_chunk() else {
                    break;
                };
                (at, long) = (at + 4, u32::from_be_bytes(*bytes) as usize);
            }
            if long > data.len() - at {
                break;
            }
            tiles.push(at..at + long);
            at += long;
        }
        let bias = header.ref_frame_sign_bias;
        let (fixed, other) = if bias[0] == bias[1] {
            (3, [1, 2])
        } else if bias[0] == bias[2] {
            (2, [1, 3])
        } else {
            (1, [2, 3])
        };
        Some(Self {
            header: header.clone(),
            likely: odds.likely(),
            odds,
            tx_mode,
            filter: header.interpolation_filter.libvpx_value() as u8,
            both,
            fixed,
            other,
            rows: header.height.div_ceil(8) as usize,
            columns: header.width.div_ceil(8) as usize,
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
            intra: header.is_intra(),
            earlier,
            segments,
            data: Arc::clone(data),
            tiles,
        })
    }
}
impl Column {
    /// Makes ready for some columns of a picture with so many rows. (What there is room for stays; and
    /// what lies there from another picture is not asked for before it is written.)
    fn begin(&mut self, number: usize, columns: Range<usize>, rows: usize, moves: Vec<Moved>) {
        let wide = columns.len();
        self.number = number;
        (self.first, self.end) = (columns.start, columns.end);
        self.above.clear(wide);
        self.moves = moves;
        self.moves.resize(rows * wide, Moved::default());
        self.segments.clear();
        self.segments.resize(rows * wide, 0);
        self.counts.clear();
        self.parts.iter_mut().for_each(Part::clear);
        self.parts.resize_with(rows.div_ceil(8), Part::default);
        self.whole = false;
    }
    fn read(&mut self, rules: &Rules) {
        let mut reading = Reading {
            rules,
            first: self.first,
            end: self.end,
            above: &mut self.above,
            moves: &mut self.moves,
            segments_now: &mut self.segments,
            counts: &mut self.counts,
            energy: &mut self.energy.0,
        };
        self.whole = reading.tiles(self.number, &mut self.parts).is_ok();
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

impl Reading<'_> {
    /// The tiles below each other in column `number` of them.
    fn tiles(&mut self, number: usize, parts: &mut [Part]) -> Done {
        let (across, down) = (self.header.tile_cols_log2, self.header.tile_rows_log2);
        for tile in 0..1usize << down {
            let bytes = self.rules.tiles.get((tile << across) + number);
            let bytes = bytes.and_then(|bytes| self.rules.data.get(bytes.clone()));
            let mut tile_now = Tile {
                bools: bytes.and_then(Bools::new).ok_or(Damaged)?,
                left: Left::default(),
            };
            let rows = [tile, tile + 1].map(|tile| tile_at(tile, self.rows, down));
            for row in (rows[0]..rows[1]).step_by(8) {
                let part = parts.get_mut(row / 8).ok_or(Damaged)?;
                self.row(&mut tile_now, row, part)?;
                part.whole = true;
            }
        }
        Ok(())
    }
    fn row(&mut self, tile: &mut Tile, row: usize, part: &mut Part) -> Done {
        tile.left = Left::default();
        for column in (self.first..self.end).step_by(8) {
            self.divided(tile, part, (row, column), 12)?;
            if tile.bools.overrun() {
                return Err(Damaged);
            }
        }
        Ok(())
    }
    /// The place of a block of 8 x 8 among those of the tile.
    #[inline(always)]
    pub fn at(&self, row: usize, column: usize) -> usize {
        row * (self.end - self.first) + column - self.first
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
        let x = column - self.first;
        // (The first one tells it: either all of them are, or none.)
        let above = self.above.parts[x] & bit != 0;
        let left = tile.left.parts[row & 7] & bit != 0;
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
        fill(&mut self.above.parts[x..], wide, narrow(across));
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
        let there = [row > 0, column > self.first];
        // (Of those that lie in the picture.)
        let (inside, below) = (wide.min(self.columns - column), high.min(self.rows - row));
        let (at, x) = (self.at(row, column), column - self.first);
        let long = self.end - self.first;
        let (up, beside) = (
            there[0].then(|| self.moves[at - long]),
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
        let features = &self.rules.header.segmentation;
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
            let before = part.coefficients.many;
            let some = self.coefficients(tile, part, &b, inter, self.quantisers[segment]);
            // (What came to nothing is as if it had been said, but for the smallest blocks.)
            if inter && size >= EIGHT && !some {
                skip = true;
                part.coefficients.many = before;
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
        for line in self.moves[at..].chunks_mut(long).take(below) {
            if inside == wide {
                fill(line, wide, moved);
            } else {
                line[..inside].fill(moved);
            }
        }
        if self.intra {
            self.above.modes[x..x + wide].fill([b.modes[2], b.modes[3]]);
            tile.left.modes[line..line + high].fill([b.modes[1], b.modes[3]]);
        } else if size < EIGHT {
            self.above.far[x] = b.far[2];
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
        let segmentation = &self.rules.header.segmentation;
        if !segmentation.enabled {
            return 0;
        }
        let segment = if self.intra {
            match segmentation.update_map {
                true => symbol(&mut tile.bools, &SEGMENTS, &segmentation.tree_probs),
                false => 0,
            }
        } else {
            let lines = self.segments[row * self.columns + column..].chunks(self.columns);
            let lines = lines.take(below).map(|line| &line[..inside]);
            let before = usize::from(lines.flatten().copied().min().unwrap_or(0));
            let mut as_before = !segmentation.update_map;
            if segmentation.update_map && segmentation.temporal_update {
                let (line, x) = (row & 7, column - self.first);
                let ctx = self.above.predicted[x] + tile.left.predicted[line];
                as_before = tile.bools.read(segmentation.pred_probs[usize::from(ctx)]);
                self.above.predicted[x..x + wide].fill(u8::from(as_before));
                tile.left.predicted[line..line + high].fill(u8::from(as_before));
            }
            match as_before {
                true => before,
                false => symbol(&mut tile.bools, &SEGMENTS, &segmentation.tree_probs),
            }
        };
        let (at, long) = (self.at(row, column), self.end - self.first);
        for line in self.segments_now[at..].chunks_mut(long).take(below) {
            line[..inside].fill(segment as u8);
        }
        segment
    }

    /// The modes of a block made from its own picture (6.4.6, 6.4.15).
    fn modes(&mut self, tile: &mut Tile, b: &mut Block, there: [bool; 2]) {
        let (line, column) = (usize::from(b.row) & 7, usize::from(b.column) - self.first);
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
        let column = column - self.first;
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
        let rules = self.rules;
        let of = usize::from(b.size.max(EIGHT));
        let (row, column) = (usize::from(b.row), usize::from(b.column));
        let (tx, chroma) = (SIDE.ilog2() as usize, usize::from(c > 0));
        let [half_x, half_y] = if c == 0 { [0; 2] } else { self.halved };
        // In blocks of 4 x 4 of the plane: where it begins, how large it is, and where the picture
        // ends.
        let (x4, y4) = (
            (2 * (column - self.first)) >> half_x,
            (2 * (row & 7)) >> half_y,
        );
        let (wide, high) = (
            (2 * usize::from(WIDE[of])) >> half_x,
            (2 * usize::from(HIGH[of])) >> half_y,
        );
        let end_x = ((2 * (self.columns - column)) >> half_x).min(wide);
        let end_y = (((2 * self.rows) >> half_y) - ((2 * row) >> half_y)).min(high);
        let above = &mut self.above.filled[c][x4..x4 + wide];
        let left = &mut tile.left.filled[c][y4..y4 + high];
        let tokens = Tokens {
            odds: &rules.likely[tx][chroma][usize::from(inter)],
            quantiser,
            depth: rules.depth,
            most: (1 << (rules.depth + 7)) - 1,
            half: tx == 3,
        };
        let counts = &mut self.counts.coefficients[tx][chroma][usize::from(inter)];
        // The transform goes by how a block is made from the picture itself.
        let one = match (c, tx) {
            _ if inter || rules.lossless => Some(0),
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
                let [word, out @ ..] = part.coefficients.room();
                let mut many = 0;
                *word = 0;
                if more {
                    // (Both ways or neither: the usual order.)
                    let order = &orders[usize::from(kind) % 3 % orders.len()];
                    let reach;
                    (many, reach) =
                        tokens.read(&mut tile.bools, order, ctx, counts, self.energy, out);
                    *word = Residue::word(many, kind, reach);
                }
                part.coefficients.many += 1 + many;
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
    /// The largest one there may be.
    most: u32,
    /// Those of the largest transforms are divided by two.
    half: bool,
}
impl Tokens<'_> {
    /// Writes those that are not zero to `out`, and says how many they are and how far they reach.
    /// (That there is anything is known already.)
    #[inline(never)]
    fn read<const N: usize>(
        &self,
        bools: &mut Bools,
        places: &[Place; N],
        ctx: usize,
        counts: &mut Seen,
        energy: &mut [u8; 1024],
        out: &mut [u32; 1024],
    ) -> (usize, u8) {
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
                    (value, strong) = (3 + b.bit(odds[2]) as u32, 3);
                } else {
                    (value, strong) = (2, 2);
                }
                energy[at] = strong;
            }
            let mut value = value.wrapping_mul(quantiser);
            if self.half {
                value >>= 1;
            }
            if large {
                value = value.min(self.most);
            }
            let minus = (b.bit(128) as u32).wrapping_neg();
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
        (many, places[(c - 1) & (N - 1)].reach)
    }
    /// One larger than four, and how much that says of those beside it.
    #[inline(never)]
    fn larger<'b>(&self, mut b: Bools<'b>, odds: &[u8; 8]) -> (Bools<'b>, u32, u8) {
        let rest = |b: &mut Bools, odds: &[u8]| {
            odds.iter().fold(0, |v, odds| v << 1 | b.bit(*odds) as u32)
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
