//! What a tile says: its blocks and their coefficients, all of it before anything is made (sections
//! 5.11 and 8.3.2). Tiles have nothing to do with each other, and so they can be read at the same
//! time.

use std::ops::{Deref, Range};
use std::sync::{Arc, Mutex, PoisonError};

use super::coefficients::{Matrix, Residue, Sizes};
use super::field::Field;
use super::field::Kept;
use super::moves::*;
use super::odds::Odds;
use super::scan::Way;
use super::sizes::*;
use super::symbol::Symbols;
use super::tables::{FIRST, OTHERS};
use super::warp::{fitted, Sample, Warp};
use crate::bitstream::av1::{
    Av1FrameHeader, Av1SequenceHeader, INTERP_SWITCHABLE, RESTORE_NONE, RESTORE_SGRPROJ,
    RESTORE_WIENER, TX_MODE_SELECT,
};

/// Modes of a block made from its own picture: a mean, straight down, straight across, others along
/// some direction up to the eighth, smooth ones, and (12) one of three neighbours. And of chroma alone:
/// as luma goes.
pub(super) const MEAN: u8 = 0;
pub(super) const DOWN: u8 = 1;
pub(super) const ACROSS: u8 = 2;
pub(super) const LAST_DIRECTION: u8 = 8;
pub(super) const SMOOTH: u8 = 9;
pub(super) const AS_LUMA: u8 = 13;

/// The kinds of transforms: cosine both ways, and the one that leaves numbers as they are.
pub(super) const COSINE: u8 = 0;
pub(super) const AS_IS: u8 = 9;

/// A block, as it is to be made.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Block {
    /// Its place in blocks of 4 x 4 of luma.
    pub row: u16,
    pub column: u16,
    pub size: u8,
    /// It has no coefficients.
    pub skip: bool,
    /// It has chroma (for itself and for the smallest ones before it).
    pub chroma: bool,
    pub lossless: bool,
    /// The size of its transforms, of luma (of one from another picture the largest) and of chroma.
    pub tx: [u8; 2],
    /// From which pictures it is taken: see [`Moved::refs`].
    pub refs: [i8; 2],
    pub mode: u8,
    /// Of one made from its own picture.
    pub chroma_mode: u8,
    /// How far its directions are turned, in steps of three degrees.
    pub angle: [i8; 2],
    /// How chroma follows luma, in eighths.
    pub share: [i8; 2],
    /// Which filter makes it of its surroundings, from 1 on; 0 for none.
    pub filter: u8,
    /// How many colours its palettes have, of luma and of chroma.
    pub palette: [u8; 2],
    /// It is copied from elsewhere in its own picture.
    pub copied: bool,
    pub far: [Far; 2],
    pub motion: Motion,
    /// The filters between samples: down, and across.
    pub between: [u8; 2],
    /// How two pictures are mixed.
    pub mix: Mix,
    /// Or one with a block made from its own picture.
    pub mixed: Option<Mixed>,
    /// How strongly its edges are smoothed: upright and level ones of luma, and those of either
    /// chroma.
    pub smooth: [u8; 4],
    /// The neighbours whose motion counts for it, from this one of [`Part::others`] on: those that it
    /// overlaps, so many above it and to its left; or of the smallest ones those that share its chroma.
    pub others: u32,
    pub beside: [u8; 2],
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Motion {
    #[default]
    Simple,
    /// It overlaps those above and to the left.
    Overlapped,
    /// It turns and stretches as they say, if they say something of use.
    Warped(Option<Warp>),
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mix {
    #[default]
    Mean,
    /// By how far either picture is.
    Distance,
    /// Along a wedge, whose sides are changed.
    Wedge(u8, bool),
    /// By how much they differ; the other way round.
    Difference(bool),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mixed {
    /// A mean, straight down, straight across, or a smooth one.
    pub mode: u8,
    pub wedge: Option<u8>,
}

/// Where a tile lies, in blocks of 4 x 4 of the picture.
#[derive(Clone, Debug, Default)]
pub(super) struct Place {
    pub rows: Range<usize>,
    pub columns: Range<usize>,
}
/// The blocks of a tile in one row of superblocks.
#[derive(Default)]
pub(super) struct Part {
    /// In pieces of up to so many ([`BLOCKS`]).
    pub blocks: Vec<Vec<Block>>,
    pub others: Vec<Moved>,
    pub stream: Stream,
    /// The colours of each palette, those of luma and of both chroma planes, and for every sample
    /// which one it has.
    pub palettes: Vec<[[u16; 8]; 3]>,
    pub colors: Vec<u8>,
    /// For each block of 64 x 64, row by row: the strength of the filter against ringing, less than 0
    /// for none.
    pub ringing: Vec<i8>,
    pub units: Vec<Unit>,
    /// Down to which line of luma its blocks reach into each of the seven pictures (from place 1 on),
    /// about: in eighths of a sample, and as if they were as large as this one.
    pub reach: [i32; 8],
}
/// How many blocks there are in a piece of a row, and words of coefficients.
const BLOCKS: usize = 128;
const WORDS: usize = 4096;
/// Such rows that nobody needs at the moment, and pieces of others: they are taken as a row is read,
/// and are back as soon as it is made. (So a picture under way takes what it has to say, and not
/// everywhere as much as the fullest row there ever was.)
#[derive(Default)]
pub(super) struct Parts {
    parts: Mutex<Vec<Part>>,
    blocks: Mutex<Vec<Vec<Block>>>,
    words: Mutex<Vec<Words>>,
}
impl Parts {
    fn take(&self) -> Part {
        let mut part = taken(&self.parts).unwrap_or_default();
        part.clear();
        part
    }
    pub fn put(&self, mut part: Part) {
        fn put<T>(all: &Mutex<Vec<T>>, more: impl Iterator<Item = T>) {
            let mut all = all.lock().unwrap_or_else(PoisonError::into_inner);
            all.extend(more);
        }
        put(&self.blocks, part.blocks.drain(..));
        put(&self.words, part.stream.0.drain(..));
        put(&self.parts, std::iter::once(part));
    }
}
fn taken<T>(from: &Mutex<Vec<T>>) -> Option<T> {
    from.lock().unwrap_or_else(PoisonError::into_inner).pop()
}
impl Part {
    /// (What it has room for stays.)
    fn clear(&mut self) {
        self.blocks.clear();
        self.others.clear();
        self.stream.0.clear();
        self.palettes.clear();
        self.colors.clear();
        self.ringing.clear();
        self.units.clear();
        self.reach = [i32::MIN; 8];
    }
    /// One more block.
    #[inline(always)]
    fn add(&mut self, block: Block, spare: &Parts) {
        match self.blocks.last_mut() {
            Some(piece) if piece.len() < BLOCKS => piece.push(block),
            _ => self.blocks.push({
                let mut piece = taken(&spare.blocks).unwrap_or_else(|| Vec::with_capacity(BLOCKS));
                piece.clear();
                piece.push(block);
                piece
            }),
        }
    }
}
/// The transforms of blocks that have coefficients, one after the other: a word that tells of each
/// ([`Transform`]), and its coefficients that are not zero, each with its place in the lower ten bits.
/// In pieces, each of which ends with one of them.
#[derive(Default)]
pub(super) struct Stream(Vec<Words>);
/// (What lies beyond the last one is nobody's.)
struct Words {
    all: Box<[u32; WORDS]>,
    many: usize,
}
/// The largest transform, and the word before it.
const LARGEST: usize = 1025;
impl Stream {
    pub fn all(&self) -> Transforms<'_> {
        let mut all = Transforms {
            now: &[],
            later: self.0.iter(),
        };
        all.on();
        all
    }
    /// The piece that has room for one more.
    #[inline(always)]
    fn room(&mut self, spare: &Parts) -> &mut Words {
        if (self.0.last()).is_none_or(|piece| piece.many + LARGEST > WORDS) {
            self.more(spare);
        }
        self.0.last_mut().expect("one")
    }
    #[cold]
    fn more(&mut self, spare: &Parts) {
        let piece = taken(&spare.words).map(|piece| piece.all);
        let all = piece.unwrap_or_else(|| {
            let all = vec![0; WORDS].into_boxed_slice();
            all.try_into().expect("as many")
        });
        self.0.push(Words { all, many: 0 });
    }
}
/// What is left of them for whoever makes the blocks.
pub(super) struct Transforms<'a> {
    now: &'a [u32],
    later: std::slice::Iter<'a, Words>,
}
impl<'a> Transforms<'a> {
    /// The size of the next one.
    #[inline(always)]
    pub fn size(&self) -> Option<u8> {
        Some((self.now.first()? >> 15) as u8 & 31)
    }
    #[inline(always)]
    pub fn next(&mut self) -> Option<Transform<'a>> {
        let word = *self.now.split_off_first()?;
        let next = Transform {
            list: self.now.split_off(..word as usize & 0x7ff)?,
            tx: (word >> 15) as u8 & 31,
            kind: (word >> 11) as u8 & 15,
            last: [(word >> 20) as u8 & 31, (word >> 25) as u8 & 31],
        };
        if self.now.is_empty() {
            self.on();
        }
        Some(next)
    }
    /// The next piece.
    fn on(&mut self) {
        self.now = (self.later.next()).map_or(&[], |piece| &piece.all[..piece.many]);
    }
}
/// One of them.
#[derive(Clone, Copy, Debug)]
pub(super) struct Transform<'a> {
    pub list: &'a [u32],
    pub tx: u8,
    pub kind: u8,
    /// The last column and row that have something.
    pub last: [u8; 2],
}
/// The first so many of sixteen bytes.
const FEW: [u128; 17] = {
    let (mut all, mut i) = ([0; 17], 1);
    while i < 17 {
        all[i] = all[i - 1] << 8 | 255;
        i += 1;
    }
    all
};
impl Transform<'_> {
    fn word(tx: u8, kind: u8, many: usize, last: [u8; 2]) -> u32 {
        let [column, row] = last.map(u32::from);
        many as u32 | u32::from(kind) << 11 | u32::from(tx) << 15 | column << 20 | row << 25
    }
}

/// How a unit of a plane is restored at the end.
#[derive(Clone, Copy, Debug)]
pub(super) struct Unit {
    pub plane: u8,
    pub row: u16,
    pub column: u16,
    pub how: Restored,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Restored {
    #[default]
    Not,
    /// By a filter down and one across, three numbers of each.
    Wiener([[i8; 3]; 2]),
    /// By what is around each sample: which of the sets, and how much either filter counts.
    Guided(u8, [i8; 2]),
}

/// What is known of a block above or to the left, by blocks of 4 x 4.
#[derive(Clone, Copy, Debug, Default)]
struct Beside {
    size: u8,
    mode: u8,
    refs: [i8; 2],
    skip: bool,
    skip_mode: bool,
    /// It is taken from somewhere.
    taken: bool,
    /// Two pictures count alike in it, or are mixed by a mask.
    alike: bool,
    masked: bool,
    between: [u8; 2],
    palette: [u8; 2],
}
/// The same line by line, and what the symbols of transforms go by.
#[derive(Clone, Debug, Default)]
struct Line {
    all: Vec<Beside>,
    /// How long transforms are, in samples.
    tx: Vec<u8>,
    /// The segment was that of the picture before.
    as_before: Vec<u8>,
    /// Of each plane: how large the coefficients were, up to 63, and above that the sign of the first
    /// one.
    levels: [Vec<u8>; 3],
    /// Those of luma and of the first chroma plane.
    colors: Vec<[[u16; 8]; 2]>,
}
impl Line {
    fn clear(&mut self, long: usize) {
        // (Blocks may reach beyond the picture.)
        let long = long + 32;
        self.all.clear();
        self.all.resize(long, Beside::default());
        self.tx.clear();
        self.tx.resize(long, 64);
        self.as_before.clear();
        self.as_before.resize(long, 0);
        for levels in &mut self.levels {
            levels.clear();
            levels.resize(long, 0);
        }
        self.colors.resize(long, [[0; 8]; 2]);
    }
}
#[derive(Clone, Debug, Default)]
pub(super) struct Above {
    line: Line,
    /// Up to which row each column is made.
    made: Vec<u16>,
}

/// What all tiles of a picture go by.
pub(super) struct Rules {
    pub header: Av1FrameHeader,
    pub sequence: Arc<Av1SequenceHeader>,
    /// The picture's, in blocks of 4 x 4.
    pub rows: usize,
    pub columns: usize,
    /// Three, or one where there is no colour.
    pub planes: usize,
    pub halved: [usize; 2],
    pub depth: u32,
    pub intra: bool,
    /// Of each segment.
    lossless: [bool; 8],
    /// The segment comes before anything else, and the last one that counts.
    segment_first: bool,
    last_segment: u8,
    /// Two pictures that a block may be of without a word.
    pair: [i8; 2],
    /// Of each of the seven pictures (from place 1 on): how many pictures it lies back, that it comes
    /// before this one or after it, and that it has another size.
    pub distances: [i32; 8],
    pub before_it: [bool; 8],
    pub behind: [bool; 8],
    pub scaled: [bool; 8],
    /// How things move, by what they did in other pictures.
    pub field: Field,
    /// The segments of an earlier picture, if they count.
    pub before: Option<Arc<Vec<u8>>>,
    /// Its tiles, line by line.
    pub tiles: Vec<Place>,
}
impl Rules {
    /// `sizes`: of the seven pictures, across and down.
    pub fn new(
        header: Av1FrameHeader,
        sequence: Arc<Av1SequenceHeader>,
        sizes: [[u32; 2]; 7],
        field: Field,
        before: Option<Arc<Vec<u8>>>,
        tiles: Vec<Place>,
    ) -> Self {
        let color = &sequence.color;
        let features = &header.segmentation;
        let on = |segment: usize, feature: usize| {
            features.enabled && features.feature_enabled[segment][feature]
        };
        let used = (0..8).rev().find(|s| (0..8).any(|f| on(*s, f)));
        // (Half of all numbers away both of this and of the other come before the other one.)
        let of = |back: bool| {
            let (own, mut out) = (header.order_hint, [0; 8]);
            for (out, hint) in out.iter_mut().zip(header.order_hints).skip(1) {
                *out = if back {
                    between(&sequence, own, hint)
                } else {
                    between(&sequence, hint, own)
                };
            }
            out
        };
        let (distances, ahead) = (of(true), of(false));
        let quant = &header.quant;
        let even = [
            quant.delta_q_y_dc,
            quant.delta_q_u_dc,
            quant.delta_q_u_ac,
            quant.delta_q_v_dc,
            quant.delta_q_v_ac,
        ];
        let own = [header.frame_width, header.frame_height];
        let scale = |other: u32, own: u32| ((other << 14) + own / 2) / own.max(1);
        Self {
            rows: header.mi_rows as usize,
            columns: header.mi_cols as usize,
            planes: color.num_planes(),
            halved: [
                usize::from(color.subsampling_x),
                usize::from(color.subsampling_y),
            ],
            depth: u32::from(color.bit_depth),
            intra: header.is_intra(),
            lossless: std::array::from_fn(|segment| {
                quantiser(&header, segment, header.quant.base_q_idx) == 0 && even == [0; 5]
            }),
            segment_first: (0..8).any(|s| (5..8).any(|f| on(s, f))),
            last_segment: used.unwrap_or(0) as u8,
            pair: pair(&header, &sequence, &ahead),
            before_it: ahead.map(|ahead| ahead < 0),
            behind: ahead.map(|ahead| ahead > 0),
            scaled: std::array::from_fn(|i| {
                let of = i.checked_sub(1).map(|i| sizes[i]);
                of.is_some_and(|of| (0..2).any(|k| scale(of[k], own[k]) != 1 << 14))
            }),
            distances,
            field,
            before,
            tiles,
            header,
            sequence,
        }
    }
    /// How many blocks of 4 x 4 a superblock has a side.
    pub fn side(&self) -> usize {
        if self.sequence.use_128x128_superblock {
            32
        } else {
            16
        }
    }
    fn on(&self, segment: u8, feature: usize) -> bool {
        let segmentation = &self.header.segmentation;
        segmentation.enabled && segmentation.feature_enabled[usize::from(segment & 7)][feature]
    }
}
/// The quantiser of a segment (`get_qindex`), where that of the picture is `own`.
fn quantiser(header: &Av1FrameHeader, segment: usize, own: u8) -> u8 {
    let segmentation = &header.segmentation;
    if segmentation.enabled && segmentation.feature_enabled[segment][0] {
        return (i32::from(own) + i32::from(segmentation.feature_data[segment][0])).clamp(0, 255)
            as u8;
    }
    own
}
/// The nearest picture before this one and the nearest after it, or the two nearest before it (5.9.22):
/// the one with the lower number first. `ahead`: how far each of them lies after this one.
fn pair(header: &Av1FrameHeader, sequence: &Av1SequenceHeader, ahead: &[i32; 8]) -> [i8; 2] {
    let hints = &header.order_hints;
    // The last one in time of some, or the first one. (Of several that are as near the first counts.)
    let pick = |some: &dyn Fn(usize) -> bool, last: bool| {
        (1..8).filter(|i| some(*i)).reduce(|best, i| {
            let later = between(sequence, hints[i], hints[best]);
            if if last { later > 0 } else { later < 0 } {
                i
            } else {
                best
            }
        })
    };
    let Some(first) = pick(&|i| ahead[i] < 0, true) else {
        return [1, 1];
    };
    let earlier = |i: usize| between(sequence, hints[i], hints[first]) < 0;
    let other = pick(&|i| ahead[i] > 0, false).or_else(|| pick(&earlier, true));
    let other = other.unwrap_or(first);
    [first.min(other) as i8, first.max(other) as i8]
}

/// A tile: what is read of it, and what it takes to read it, kept from one picture to the next.
#[derive(Default)]
pub(super) struct Column {
    pub place: Place,
    above: Above,
    /// How things move in the row of superblocks at hand and in the last rows before it, row by row.
    moves: Vec<Cell>,
    /// What it leaves of them for other pictures, of each block of 8 x 8.
    pub left: Vec<Kept>,
    pub segments: Vec<u8>,
    sizes: Sizes,
    /// What the symbols went by at the end.
    pub odds: Option<Box<Odds>>,
    pub whole: bool,
    /// The bits ended where the last symbol did.
    #[cfg(test)]
    pub ended: bool,
}
/// How many rows of blocks of 4 x 4 before those at hand are looked at.
const BACK: usize = 8;
impl Column {
    /// Makes ready for a tile, which may have more than one segment. (What lies there from another
    /// picture is not asked for before it is written.)
    pub fn begin(&mut self, place: Place, segments: bool, odds: &Odds) {
        let (long, high) = (place.columns.len(), place.rows.len());
        self.above.line.clear(long);
        self.above.made.clear();
        self.above.made.resize(long + 32, place.rows.start as u16);
        self.moves.resize(long * (BACK + 32), Cell::default());
        self.left.clear();
        self.left.resize(long / 2 * (high / 2), Kept::default());
        self.segments.clear();
        if segments {
            self.segments.resize(long * high, 0);
        }
        match &mut self.odds {
            Some(own) => (**own).clone_from(odds),
            own => *own = Some(Box::new(odds.clone())),
        }
        self.whole = false;
        self.place = place;
    }
    /// Reads it from its first bit to its last. `spare`: where its rows are from. Each goes to `done` as
    /// soon as it is read, which says whether anybody wants the next one. (After what cannot be read
    /// there are none.)
    pub fn read(
        &mut self,
        rules: &Rules,
        data: &[u8],
        spare: &Parts,
        done: &mut dyn FnMut(Part) -> bool,
    ) {
        let mut reading = Reading {
            rules,
            rows: rules.rows,
            columns: rules.columns,
            tile_rows: self.place.rows.clone(),
            tile_columns: self.place.columns.clone(),
            above: &mut self.above,
            moves: &mut self.moves,
            first: self.place.rows.start,
            left: &mut self.left,
            segments: &mut self.segments,
            sizes: &mut self.sizes,
            spare,
        };
        let Some(odds) = &mut self.odds else {
            return;
        };
        let mut tile = Tile {
            bits: Symbols::new(data, !rules.header.disable_cdf_update),
            odds,
            left: Line::default(),
            quantiser: rules.header.quant.base_q_idx,
            smooth: [0; 4],
            fresh: false,
            restored: [[[3, -7, 15]; 2]; 3],
            guided: [[-32, 31]; 3],
            split: Vec::new(),
            kinds: Box::new([0; 1024]),
        };
        self.whole = reading.tile(&mut tile, done).is_ok();
        #[cfg(test)]
        {
            self.ended = tile.bits.ended(data);
        }
    }
}

/// A tile being read: what all of it goes by.
pub(super) struct Reading<'a> {
    pub rules: &'a Rules,
    /// Of the picture.
    pub rows: usize,
    pub columns: usize,
    tile_rows: Range<usize>,
    tile_columns: Range<usize>,
    above: &'a mut Above,
    moves: &'a mut [Cell],
    /// The first row of the superblocks at hand.
    first: usize,
    left: &'a mut [Kept],
    segments: &'a mut [u8],
    sizes: &'a mut Sizes,
    spare: &'a Parts,
}
impl Deref for Reading<'_> {
    type Target = Rules;
    fn deref(&self) -> &Rules {
        self.rules
    }
}
/// And what changes from block to block.
pub(super) struct Tile<'a> {
    bits: Symbols<'a>,
    odds: &'a mut Odds,
    left: Line,
    /// The quantiser and how strongly edges are smoothed, as they were changed so far; and that the
    /// next block may change them.
    quantiser: u8,
    smooth: [i8; 4],
    fresh: bool,
    /// The numbers of the last units that were restored, by plane.
    restored: [[[i8; 3]; 2]; 3],
    guided: [[i8; 2]; 3],
    /// The transforms of luma of a block that divides them.
    split: Vec<Placed>,
    /// Of the superblock at hand, by blocks of 4 x 4: their kinds.
    kinds: Box<[u8; 1024]>,
}
/// Nothing sensible.
pub(super) struct Damaged;
type Done<T = ()> = Result<T, Damaged>;

/// The odds a symbol goes by are those of whatever lies above and to the left: of either, if it is
/// there.
#[derive(Clone, Copy)]
struct Around {
    above: Option<Beside>,
    left: Option<Beside>,
}
impl Around {
    /// In how many of them something is so.
    #[inline(always)]
    fn count(&self, of: impl Fn(&Beside) -> bool) -> usize {
        let one = |beside: &Option<Beside>| usize::from(beside.as_ref().is_some_and(&of));
        one(&self.above) + one(&self.left)
    }
    /// How often they are taken from each of the seven pictures (from place 1 on).
    fn pictures(&self) -> Pictures {
        let mut all = 0;
        for beside in [&self.above, &self.left].into_iter().flatten() {
            for from in beside.refs {
                // (Those of no other picture count at place 0.)
                all += 1u64 << (8 * (from.max(0) as u32 & 7));
            }
        }
        // (Each with all before it: there are four at most.)
        Pictures(all.wrapping_mul(0x0101_0101_0101_0101))
    }
    /// What the symbol goes by that says whether a block is taken from two pictures.
    fn both(&self) -> usize {
        let after = |b: &Beside| b.refs[0] > 4;
        match (&self.above, &self.left) {
            (Some(a), Some(b)) => match (a.one(), b.one()) {
                (true, true) => usize::from(after(a) != after(b)),
                (true, _) => 2 + usize::from(after(a) || a.own()),
                (_, true) => 2 + usize::from(after(b) || b.own()),
                _ => 4,
            },
            (Some(one), None) | (None, Some(one)) if one.one() => usize::from(after(one)),
            (None, None) => 1,
            _ => 3,
        }
    }
    /// And the one that says whether these lie on either side of it.
    fn one_way(&self) -> usize {
        let same = |a: i8, b: i8| (a > 4) == (b > 4);
        let both = |b: &Beside| !b.one() && !b.own();
        let one_way = |b: &Beside| both(b) && same(b.refs[0], b.refs[1]);
        match (&self.above, &self.left) {
            (Some(a), Some(b)) if !a.own() && !b.own() => {
                let alike = usize::from(same(a.refs[0], b.refs[0]));
                match (both(a), both(b)) {
                    (false, false) => 1 + 2 * alike,
                    (true, true) => match (one_way(a), one_way(b)) {
                        (false, false) => 0,
                        (true, true) => 3 + usize::from((a.refs[0] == 5) == (b.refs[0] == 5)),
                        _ => 2,
                    },
                    _ if one_way(a) || one_way(b) => 3 + alike,
                    _ => 1,
                }
            }
            (Some(a), Some(b)) => match [a, b].into_iter().find(|b| both(b)) {
                Some(one) => 1 + 2 * usize::from(one_way(one)),
                None => 2,
            },
            (Some(one), None) | (None, Some(one)) if both(one) => 4 * usize::from(one_way(one)),
            _ => 2,
        }
    }
}
/// How often each of the seven pictures (from place 1 on) and those before it were counted: a byte for
/// each.
struct Pictures(u64);
impl Pictures {
    /// Of which there are more, of those after place `from` up to `middle` or of those after that up to
    /// `end`: 0 for the second, 1 for as many, 2 for the first.
    #[inline(always)]
    fn more(&self, from: u32, middle: u32, end: u32) -> usize {
        let up_to = |i: u32| (self.0 >> (8 * i)) as u8;
        let first = up_to(middle) - up_to(from);
        let second = up_to(end) - up_to(middle);
        1 + usize::from(first > second) - usize::from(first < second)
    }
}
impl Beside {
    /// It is made from its own picture, or from one other.
    fn own(&self) -> bool {
        self.refs[0] <= 0
    }
    fn one(&self) -> bool {
        self.refs[1] <= 0
    }
}

impl Reading<'_> {
    pub fn inside(&self, row: i32, column: i32) -> bool {
        let within = |of: &Range<usize>, at: i32| at >= of.start as i32 && at < of.end as i32;
        within(&self.tile_rows, row) && within(&self.tile_columns, column)
    }
    fn at(&self, row: usize, column: usize) -> usize {
        (row - self.tile_rows.start) * self.tile_columns.len() + column - self.tile_columns.start
    }
    /// The same among [`Self::moves`].
    #[inline(always)]
    fn cell(&self, row: usize, column: usize) -> usize {
        let line = (row + BACK).wrapping_sub(self.first);
        line.wrapping_mul(self.tile_columns.len()) + column - self.tile_columns.start
    }
    #[inline(always)]
    pub fn moved(&self, row: i32, column: i32) -> Moved {
        self.moves[self.cell(row as usize, column as usize)].get()
    }
    /// So many places of a row of the tile from one on, as far as they are there.
    #[inline(always)]
    pub fn line(&self, row: i32, column: i32, many: i32) -> Option<&[Cell]> {
        let end = (column + many).min(self.tile_columns.end as i32);
        if !self.inside(row, column) || end <= column {
            return None;
        }
        self.moves
            .get(self.cell(row as usize, column as usize)..)?
            .get(..(end - column) as usize)
    }
    /// And of a column: from the first on, how far each lies from the one before it, and how many.
    #[inline(always)]
    pub fn column(&self, row: i32, column: i32, many: i32) -> Option<(&[Cell], usize, usize)> {
        let end = (row + many).min(self.tile_rows.end as i32);
        if !self.inside(row, column) || end <= row {
            return None;
        }
        let all = self.moves.get(self.cell(row as usize, column as usize)..)?;
        Some((all, self.tile_columns.len(), (end - row) as usize))
    }
    /// That place of the tile is made already.
    pub fn made(&self, row: i32, column: i32) -> bool {
        let there = self
            .above
            .made
            .get(column as usize - self.tile_columns.start);
        there.is_some_and(|made| row < i32::from(*made))
    }

    fn tile(&mut self, tile: &mut Tile, done: &mut dyn FnMut(Part) -> bool) -> Done {
        let (side, long) = (self.side(), self.tile_columns.len());
        for row in self.tile_rows.clone().step_by(side) {
            if row > self.tile_rows.start {
                // The last rows become those before the next ones.
                self.moves.copy_within(side * long..(side + BACK) * long, 0);
            }
            let mut part = self.spare.take();
            let read = self.superblocks(tile, &mut part, row);
            if !done(part) {
                return Err(Damaged);
            }
            read?;
        }
        Ok(())
    }
    /// A row of them.
    fn superblocks(&mut self, tile: &mut Tile, part: &mut Part, row: usize) -> Done {
        let side = self.side();
        let size = if side == 32 { BLOCK_128 } else { BLOCK_64 };
        self.first = row;
        tile.left.clear(side);
        part.ringing
            .resize(self.tile_columns.len().div_ceil(16) * (side / 16), -1);
        for column in self.tile_columns.clone().step_by(side) {
            tile.fresh = self.header.delta_q_present;
            self.units(tile, part, (row, column), side);
            self.divided(tile, part, (row, column), size)?;
            if tile.bits.overrun() {
                return Err(Damaged);
            }
        }
        Ok(())
    }

    /// A square block, or how it is divided (5.11.4).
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
        let (half, quarter) = (wide / 2, wide / 4);
        let (rows, columns) = (row + half < self.rows, column + half < self.columns);
        let around = self.around(tile, row, column);
        let narrow = |beside: Option<Beside>, long: &[u8; 22]| {
            beside.is_some_and(|b| usize::from(long[usize::from(b.size)]) < wide)
        };
        let by =
            2 * usize::from(narrow(around.left, &HIGH)) + usize::from(narrow(around.above, &WIDE));
        let how = if size < BLOCK_8 {
            0
        } else if rows && columns {
            match wide {
                2 => tile.bits.symbol(&mut tile.odds.partition_8[by], 4),
                32 => tile.bits.symbol(&mut tile.odds.partition_128[by], 8),
                _ => {
                    let of = wide.ilog2() as usize - 2;
                    tile.bits.symbol(&mut tile.odds.partition[of][by], 10)
                }
            }
        } else if rows || columns {
            // Only whether it is divided once more: as likely as all ways that do so there.
            // (No picture ends within a block of 8 x 8.)
            let odds = &tile.odds;
            let mut all = [0u16; 16];
            match wide {
                32 => all[..7].copy_from_slice(&odds.partition_128[by][..7]),
                _ => {
                    let of = (wide.ilog2() as usize).saturating_sub(2);
                    all[..9].copy_from_slice(&odds.partition[of][by][..9]);
                }
            }
            let one = |i: usize| if i == 0 { 32768 } else { all[i - 1] } - all[i];
            let some: &[usize] = match columns {
                true => &[2, 3, 4, 6, 7, 9],
                false => &[1, 3, 4, 5, 6, 8],
            };
            let some = &some[..if wide == 32 { 5 } else { 6 }];
            let split = tile.bits.once(some.iter().map(|i| one(*i)).sum());
            match (split, columns) {
                (true, _) => 3,
                (_, true) => 1,
                _ => 2,
            }
        } else {
            3
        };
        let parts = |how: usize| PARTS[how][usize::from(size)];
        let (own, small) = (parts(how), parts(3));
        if own == NO_SIZE {
            return Err(Damaged);
        }
        let mut block = |down: usize, across: usize, size: u8| {
            self.block(tile, part, (row + down, column + across), size)
        };
        match how {
            0 => block(0, 0, own),
            1 => {
                block(0, 0, own)?;
                if rows {
                    block(half, 0, own)?;
                }
                Ok(())
            }
            2 => {
                block(0, 0, own)?;
                if columns {
                    block(0, half, own)?;
                }
                Ok(())
            }
            3 => {
                for (down, across) in [(0, 0), (0, half), (half, 0), (half, half)] {
                    self.divided(tile, part, (row + down, column + across), own)?;
                }
                Ok(())
            }
            4 => {
                block(0, 0, small)?;
                block(0, half, small)?;
                block(half, 0, own)
            }
            5 => {
                block(0, 0, own)?;
                block(half, 0, small)?;
                block(half, half, small)
            }
            6 => {
                block(0, 0, small)?;
                block(half, 0, small)?;
                block(0, half, own)
            }
            7 => {
                block(0, 0, own)?;
                block(0, half, small)?;
                block(half, half, small)
            }
            8 => {
                for i in 0..4 {
                    if i < 3 || row + 3 * quarter < self.rows {
                        self.block(tile, part, (row + i * quarter, column), own)?;
                    }
                }
                Ok(())
            }
            _ => {
                for i in 0..4 {
                    if i < 3 || column + 3 * quarter < self.columns {
                        self.block(tile, part, (row, column + i * quarter), own)?;
                    }
                }
                Ok(())
            }
        }
    }
    fn around(&self, tile: &Tile, row: usize, column: usize) -> Around {
        let above = || self.above.line.all[column - self.tile_columns.start];
        Around {
            above: (row > self.tile_rows.start).then(above),
            left: (column > self.tile_columns.start).then(|| tile.left.all[row & 31]),
        }
    }

    // -- a block --------------------------------------------------------------------------------

    fn block(
        &mut self,
        tile: &mut Tile,
        part: &mut Part,
        (row, column): (usize, usize),
        size: u8,
    ) -> Done {
        if size == NO_SIZE {
            return Err(Damaged);
        }
        let of = usize::from(size);
        let (wide, high) = (usize::from(WIDE[of]), usize::from(HIGH[of]));
        let [half_x, half_y] = self.halved;
        // The smallest ones share their chroma, and the last of them has it.
        let chroma = self.planes > 1
            && !(high == 1 && half_y == 1 && row & 1 == 0)
            && !(wide == 1 && half_x == 1 && column & 1 == 0);
        let mut b = Block {
            row: row as u16,
            column: column as u16,
            size,
            chroma,
            refs: [0, -1],
            ..Block::default()
        };
        let around = self.around(tile, row, column);
        let mut segment = 0;
        let mut skip_mode = false;
        if self.intra {
            if self.segment_first {
                segment = self.own_segment(tile, &b)?;
            }
            self.skip(tile, &mut b, &around, segment);
            if !self.segment_first {
                segment = self.own_segment(tile, &b)?;
            }
        } else {
            segment = self.segment(tile, &b, true)?;
            skip_mode = self.skip_mode(tile, &b, &around, segment);
            if skip_mode {
                b.skip = true;
            } else {
                self.skip(tile, &mut b, &around, segment);
            }
            if !self.segment_first {
                segment = self.segment(tile, &b, false)?;
            }
        }
        b.lossless = self.lossless[usize::from(segment)];
        self.changes(tile, part, &b);
        tile.fresh = false;

        // How it is made.
        let mut near = Beside {
            size,
            skip_mode,
            ..Beside::default()
        };
        if self.intra {
            if self.header.allow_intrabc {
                b.copied = tile.bits.bool(&mut tile.odds.copied);
            }
            if b.copied {
                let found = candidates(self, &b);
                b.between = [3; 2];
                b.far[0] = self.copied_from(tile, &b, &found)?;
            } else {
                self.own_mode(tile, part, &mut b, &around, true);
            }
        } else {
            let taken = if skip_mode {
                true
            } else if self.on(segment, 5) {
                self.feature(segment, 5) != 0
            } else if self.on(segment, 7) {
                true
            } else {
                let by = match (around.above, around.left) {
                    (Some(a), Some(l)) if a.own() && l.own() => 3,
                    (Some(a), Some(l)) => usize::from(a.own() || l.own()),
                    (Some(one), None) | (None, Some(one)) => 2 * usize::from(one.own()),
                    (None, None) => 0,
                };
                tile.bits.bool(&mut tile.odds.inter[by])
            };
            if taken {
                self.taken(tile, &mut b, &mut near, &around, segment, skip_mode)?;
            } else {
                self.own_mode(tile, part, &mut b, &around, false);
            }
        }
        let taken = b.copied || b.mode >= NEAREST;
        self.colors(tile, part, &b);
        self.sizes_of(tile, &mut b, &around, taken);
        if b.lossless {
            b.tx[1] = TX_4;
        } else if chroma {
            let plane = usize::from(CHROMA[of][half_x][half_y]);
            let largest = *LARGEST_TX.get(plane).ok_or(Damaged)?;
            b.tx[1] = match largest {
                TX_16_64 => TX_16_32,
                TX_64_16 => TX_32_16,
                11 | 12 | TX_64 => TX_32,
                _ => largest,
            };
        }
        for i in 0..4 {
            b.smooth[i] = self.level(tile, &b, segment, i);
        }

        // What those after it go by.
        near.mode = if taken { MEAN } else { b.mode };
        (near.refs, near.skip, near.taken) = (b.refs, b.skip, taken);
        (near.between, near.palette) = (b.between, b.palette);
        let x = column - self.tile_columns.start;
        let y = row & 31;
        self.above.line.all[x..x + wide].fill(near);
        tile.left.all[y..(y + high).min(32)].fill(near);
        self.above.made[x..x + wide].fill((row + high) as u16);
        let moved = Moved {
            far: b.far,
            refs: b.refs,
            size,
            mode: match (b.copied, taken) {
                (true, _) => COPIED,
                (_, true) => b.mode,
                _ => 0,
            },
            between: b.between,
        };
        let long = self.tile_columns.len();
        let at = self.at(row, column);
        let inside = wide.min(self.tile_columns.end - column);
        let lines = high.min(self.tile_rows.end - row);
        let (cell, mut line) = (Cell::of(&moved), self.cell(row, column));
        for _ in 0..lines {
            self.moves[line..line + inside].fill(cell);
            line += long;
        }
        if !self.intra {
            // (The lower right one of each four that it has.)
            let kept = Kept::of(&moved, &self.before_it);
            let (y, x) = (row - self.tile_rows.start, column - self.tile_columns.start);
            let (rows, columns) = (y / 2..(y + lines) / 2, x / 2..(x + inside) / 2);
            for row in rows {
                self.left[row * (long / 2)..][columns.clone()].fill(kept);
            }
        }
        if self.header.segmentation.enabled {
            for line in self.segments[at..].chunks_mut(long).take(lines) {
                line[..inside].fill(segment);
            }
        }
        self.neighbours(part, &mut b);
        for (from, far) in b.refs.into_iter().zip(b.far) {
            if from > 0 {
                let reach = &mut part.reach[from as usize & 7];
                *reach = (*reach).max((row + high) as i32 * 32 + i32::from(far[0]));
            }
        }
        part.add(b, self.spare);

        if b.skip {
            self.nothing(tile, &b);
        } else {
            self.coefficients(tile, part, &b, segment, taken);
        }
        Ok(())
    }
    /// Notes those whose motion counts when a block is made.
    #[inline(always)]
    fn neighbours(&self, part: &mut Part, b: &mut Block) {
        let of = usize::from(b.size);
        let (wide, high) = (WIDE[of], HIGH[of]);
        let overlaps = b.motion == Motion::Overlapped;
        let shares = b.chroma && [wide, high].contains(&1);
        if overlaps || shares {
            self.these(part, b, overlaps);
        }
    }
    #[inline(never)]
    fn these(&self, part: &mut Part, b: &mut Block, overlaps: bool) {
        let of = usize::from(b.size);
        let (row, column) = (i32::from(b.row), i32::from(b.column));
        let (wide, high) = (i32::from(WIDE[of]), i32::from(HIGH[of]));
        b.others = part.others.len() as u32;
        if !overlaps {
            // The last of two or of four that share their chroma has all of them, itself as well.
            let before = [
                i32::from(self.halved[0] == 1 && wide == 1),
                i32::from(self.halved[1] == 1 && high == 1),
            ];
            for down in 0..=before[1] {
                for across in 0..=before[0] {
                    let (row, column) = (row - before[1] + down, column - before[0] + across);
                    part.others.push(self.moved(row, column));
                }
            }
            return;
        }
        // (Four at most that are taken from other pictures; those between them count for their size.)
        let far = |long: i32| long.ilog2().min(4);
        if row > self.tile_rows.start as i32 {
            let (mut x, mut many) = (column, 0);
            while many < far(wide) && x < (column + wide).min(self.columns as i32) {
                let other = self.moved(row - 1, x | 1);
                x += i32::from(WIDE[usize::from(other.size)]).clamp(2, 16);
                many += u32::from(other.refs[0] > 0);
                part.others.push(other);
                b.beside[0] += 1;
            }
        }
        if column > self.tile_columns.start as i32 {
            let (mut y, mut many) = (row, 0);
            while many < far(high) && y < (row + high).min(self.rows as i32) {
                let other = self.moved(y | 1, column - 1);
                y += i32::from(HIGH[usize::from(other.size)]).clamp(2, 16);
                many += u32::from(other.refs[0] > 0);
                part.others.push(other);
                b.beside[1] += 1;
            }
        }
    }
    fn feature(&self, segment: u8, which: usize) -> i16 {
        self.header.segmentation.feature_data[usize::from(segment & 7)][which]
    }
    fn skip(&self, tile: &mut Tile, b: &mut Block, around: &Around, segment: u8) {
        b.skip = self.segment_first && self.on(segment, 6) || {
            let by = around.count(|b| b.skip);
            tile.bits.bool(&mut tile.odds.skip[by])
        };
    }
    fn skip_mode(&self, tile: &mut Tile, b: &Block, around: &Around, segment: u8) -> bool {
        let of = usize::from(b.size);
        let never = (5..8).any(|feature| self.on(segment, feature))
            || !self.header.skip_mode_present
            || WIDE[of].min(HIGH[of]) < 2;
        !never && {
            let by = around.count(|b| b.skip_mode);
            tile.bits.bool(&mut tile.odds.skip_mode[by])
        }
    }

    /// The segment of a block in a picture of itself alone.
    fn own_segment(&self, tile: &mut Tile, b: &Block) -> Done<u8> {
        if !self.header.segmentation.enabled {
            return Ok(0);
        }
        self.read_segment(tile, b)
    }
    /// And in another one: before the block has said whether it has coefficients, or `first`, and
    /// after it.
    fn segment(&mut self, tile: &mut Tile, b: &Block, first: bool) -> Done<u8> {
        let segmentation = &self.rules.header.segmentation;
        if !segmentation.enabled || segmentation.update_map && first && !self.segment_first {
            return Ok(0);
        }
        if !segmentation.update_map {
            return Ok(self.before(b));
        }
        let of = usize::from(b.size);
        let (wide, high) = (usize::from(WIDE[of]), usize::from(HIGH[of]));
        let x = usize::from(b.column) - self.tile_columns.start;
        let y = usize::from(b.row) & 31;
        let mut same = false;
        let segment = if !first && b.skip {
            self.read_segment(tile, b)?
        } else if !segmentation.temporal_update {
            return self.read_segment(tile, b);
        } else {
            let by = self.above.line.as_before[x] + tile.left.as_before[y];
            same = tile.bits.bool(&mut tile.odds.as_before[usize::from(by)]);
            match same {
                true => self.before(b),
                false => self.read_segment(tile, b)?,
            }
        };
        self.above.line.as_before[x..x + wide].fill(u8::from(same));
        tile.left.as_before[y..y + high].fill(u8::from(same));
        Ok(segment)
    }
    /// The segment that this place had in an earlier picture (5.11.21).
    fn before(&self, b: &Block) -> u8 {
        let Some(map) = &self.rules.before else {
            return 0;
        };
        let (row, column) = (usize::from(b.row), usize::from(b.column));
        let inside = usize::from(WIDE[usize::from(b.size)]).min(self.columns - column);
        let lines = map[row * self.columns + column..].chunks(self.columns);
        let lines = lines.take(usize::from(HIGH[usize::from(b.size)]));
        let all = lines.flat_map(|line| &line[..inside.min(line.len())]);
        all.copied().min().unwrap_or(0).min(7)
    }
    /// One like those around it, or not (5.11.9).
    fn read_segment(&self, tile: &mut Tile, b: &Block) -> Done<u8> {
        let (row, column) = (usize::from(b.row), usize::from(b.column));
        let (up, left) = (row > self.tile_rows.start, column > self.tile_columns.start);
        let at = self.at(row, column);
        let long = self.tile_columns.len();
        let of = |there: bool, back: usize| there.then(|| self.segments[at - back]);
        let (corner, above, beside) = (of(up && left, long + 1), of(up, long), of(left, 1));
        let guess = match (above, beside) {
            (None, beside) => beside.unwrap_or(0),
            (Some(above), None) => above,
            (Some(above), _) if corner == Some(above) => above,
            (_, Some(beside)) => beside,
        };
        if b.skip {
            return Ok(guess);
        }
        let by = match corner {
            None => 0,
            _ if corner == above && corner == beside => 2,
            _ if corner == above || corner == beside || above == beside => 1,
            _ => 0,
        };
        let far = tile.bits.symbol(&mut tile.odds.segment[by], 8) as i32;
        // The nearest numbers come first, above and below by turns.
        let (guess, most) = (i32::from(guess), i32::from(self.last_segment) + 1);
        let around = |far: i32| match far & 1 {
            1 => guess + ((far + 1) >> 1),
            _ => guess - (far >> 1),
        };
        let segment = if guess == 0 {
            far
        } else if guess >= most - 1 {
            most - far - 1
        } else if 2 * guess < most {
            if far <= 2 * guess {
                around(far)
            } else {
                far
            }
        } else if far <= 2 * (most - guess - 1) {
            around(far)
        } else {
            most - (far + 1)
        };
        match (0..most).contains(&segment) {
            true => Ok(segment as u8),
            false => Err(Damaged),
        }
    }

    /// What changes with a block: the filter against ringing, the quantiser, and how strongly edges
    /// are smoothed (5.11.35 to 5.11.38, 5.11.56).
    fn changes(&self, tile: &mut Tile, part: &mut Part, b: &Block) {
        let header = &self.header;
        let of = usize::from(b.size);
        let (row, column) = (usize::from(b.row), usize::from(b.column));
        if !(b.skip || header.coded_lossless || !self.sequence.enable_cdef || header.allow_intrabc)
        {
            let side = if self.sequence.use_128x128_superblock {
                32
            } else {
                16
            };
            let long = self.tile_columns.len().div_ceil(16);
            let at = (row % side / 16) * long + (column - self.tile_columns.start) / 16;
            if part.ringing.get(at).is_some_and(|v| *v < 0) {
                let v = tile.bits.bits(u32::from(header.cdef.bits)) as i8;
                for down in 0..usize::from(HIGH[of]).div_ceil(16) {
                    for across in 0..usize::from(WIDE[of]).div_ceil(16) {
                        let at = at + down * long + across;
                        let column = (column - self.tile_columns.start) / 16 + across;
                        if let Some(place) = part.ringing.get_mut(at).filter(|_| column < long) {
                            *place = v;
                        }
                    }
                }
            }
        }
        let whole = match self.sequence.use_128x128_superblock {
            true => BLOCK_128,
            false => BLOCK_64,
        };
        if !tile.fresh || b.size == whole && b.skip {
            return;
        }
        let change = |bits: &mut Symbols, odds: &mut [u16; 4]| {
            let mut far = bits.symbol(odds, 4) as i32;
            if far == 3 {
                let long = bits.bits(3) + 1;
                far = bits.bits(long) as i32 + (1 << long) + 1;
            }
            if far > 0 && bits.bit() == 1 {
                far = -far;
            }
            far
        };
        let far = change(&mut tile.bits, &mut tile.odds.less_fine);
        if far != 0 {
            let now = i32::from(tile.quantiser) + (far << header.delta_q_res);
            tile.quantiser = now.clamp(1, 255) as u8;
        }
        if !header.delta_lf_present {
            return;
        }
        let many = match (header.delta_lf_multi, self.planes) {
            (false, _) => 1,
            (_, 1) => 2,
            _ => 4,
        };
        for i in 0..many {
            let odds = &mut tile.odds.less_smooth[if header.delta_lf_multi { 1 + i } else { 0 }];
            let far = change(&mut tile.bits, odds) << header.delta_lf_res;
            tile.smooth[i] = (i32::from(tile.smooth[i]) + far).clamp(-63, 63) as i8;
        }
    }
    /// How strongly edges of a kind are smoothed in a block (7.14.5).
    fn level(&self, tile: &Tile, b: &Block, segment: u8, i: usize) -> u8 {
        let filter = &self.header.loop_filter;
        let change = tile.smooth[if self.header.delta_lf_multi { i } else { 0 }];
        let mut level = (i32::from(change) + i32::from(filter.level[i])).clamp(0, 63);
        if self.on(segment, 1 + i) {
            level = (level + i32::from(self.feature(segment, 1 + i))).clamp(0, 63);
        }
        if filter.delta_enabled {
            let up = level >> 5;
            level += i32::from(filter.ref_deltas[b.refs[0].max(0) as usize & 7]) << up;
            if b.refs[0] > 0 {
                let moves = !matches!(b.mode, GLOBAL | GLOBAL_GLOBAL);
                level += i32::from(filter.mode_deltas[usize::from(moves)]) << up;
            }
            level = level.clamp(0, 63);
        }
        level as u8
    }

    // -- made from its own picture --------------------------------------------------------------

    /// (5.11.7, 5.11.22) `alone`: in a picture of itself alone, where the mode goes by those around.
    fn own_mode(
        &mut self,
        tile: &mut Tile,
        part: &mut Part,
        b: &mut Block,
        around: &Around,
        alone: bool,
    ) {
        let of = usize::from(b.size);
        let (bits, odds) = (&mut tile.bits, &mut *tile.odds);
        let odds_of_mode = if alone {
            const ALIKE: [u8; 13] = [0, 1, 2, 3, 4, 4, 4, 4, 3, 0, 1, 2, 0];
            let by = |beside: Option<Beside>| {
                let mode = beside.map_or(MEAN, |beside| beside.mode);
                usize::from(ALIKE[usize::from(mode).min(12)])
            };
            &mut odds.key_mode[by(around.above)][by(around.left)]
        } else {
            &mut odds.mode[usize::from(GROUP[of])]
        };
        b.mode = bits.symbol(odds_of_mode, 13) as u8;
        // How far a direction is turned.
        let turned = |bits: &mut Symbols, odds: &mut Odds, mode: u8| {
            let one = (DOWN..=LAST_DIRECTION).contains(&mode) && b.size >= BLOCK_8;
            let odds = &mut odds.angle[usize::from(mode.max(1) - 1) & 7];
            if one {
                bits.symbol(odds, 7) as i8 - 3
            } else {
                0
            }
        };
        b.angle[0] = turned(bits, odds, b.mode);
        if b.chroma {
            let [half_x, half_y] = self.halved;
            let like_luma = match b.lossless {
                true => CHROMA[of][half_x][half_y] == BLOCK_4,
                false => WIDE[of].max(HIGH[of]) <= 8,
            };
            let odds_of_mode = &mut odds.chroma_mode[usize::from(like_luma)][usize::from(b.mode)];
            b.chroma_mode = bits.symbol(odds_of_mode, 13 + usize::from(like_luma)) as u8;
            if b.chroma_mode == AS_LUMA {
                // Of either chroma plane: 0 for nothing, 1 for less than nothing, 2 for more.
                let signs = bits.symbol(&mut odds.luma_signs, 8) + 1;
                let signs = [signs / 3, signs % 3];
                for i in 0..2 {
                    if let Some(sign) = signs[i].checked_sub(1) {
                        let by = sign * 3 + signs[1 - i];
                        let share = 1 + bits.symbol(&mut odds.luma_share[by], 16) as i8;
                        b.share[i] = if sign == 0 { -share } else { share };
                    }
                }
            }
            b.angle[1] = turned(bits, odds, b.chroma_mode);
        }
        let small = WIDE[of].max(HIGH[of]) <= 16;
        if self.header.allow_screen_content_tools && b.size >= BLOCK_8 && small {
            self.palette(tile, part, b, around);
        }
        let small = WIDE[of].max(HIGH[of]) <= 8;
        let plain = b.mode == MEAN && b.palette[0] == 0;
        if self.sequence.enable_filter_intra && plain && small {
            let (bits, odds) = (&mut tile.bits, &mut *tile.odds);
            if bits.bool(&mut odds.filtered[of]) {
                b.filter = 1 + bits.symbol(&mut odds.filter_mode, 5) as u8;
            }
        }
    }
    /// The colours of a block that has few (5.11.46).
    fn palette(&mut self, tile: &mut Tile, part: &mut Part, b: &mut Block, around: &Around) {
        let of = usize::from(b.size);
        let by = (WIDE[of].ilog2() + HIGH[of].ilog2()) as usize - 2;
        let mut all = [[0; 8]; 3];
        if b.mode == MEAN {
            let near = around.count(|b| b.palette[0] > 0);
            if tile.bits.bool(&mut tile.odds.palette[by][near]) {
                let many = 2 + tile.bits.symbol(&mut tile.odds.palette_size[by], 7);
                b.palette[0] = many as u8;
                self.colors_of(tile, b, around, 0, &mut all[0][..many]);
            }
        }
        if b.chroma && b.chroma_mode == MEAN {
            let with = usize::from(b.palette[0] > 0);
            if tile.bits.bool(&mut tile.odds.palette_chroma[with]) {
                let many = 2 + tile.bits.symbol(&mut tile.odds.palette_size_chroma[by], 7);
                b.palette[1] = many as u8;
                self.colors_of(tile, b, around, 1, &mut all[1][..many]);
                self.colors_of_v(&mut tile.bits, &mut all[2][..many]);
            }
        }
        if b.palette != [0; 2] {
            let x = usize::from(b.column) - self.tile_columns.start;
            let y = usize::from(b.row) & 31;
            let own = [all[0], all[1]];
            self.above.line.colors[x..x + usize::from(WIDE[of])].fill(own);
            tile.left.colors[y..y + usize::from(HIGH[of])].fill(own);
            part.palettes.push(all);
        }
    }
    /// Those of luma or of the first chroma plane: some that a block beside it has as well, and new
    /// ones, each by how much it is above the last.
    fn colors_of(
        &self,
        tile: &mut Tile,
        b: &Block,
        around: &Around,
        plane: usize,
        out: &mut [u16],
    ) {
        // Those of the blocks above, if that is within the same 64 lines, and to the left.
        let many = |beside: Option<Beside>| usize::from(beside.map_or(0, |b| b.palette[plane]));
        let above = if b.row % 16 > 0 {
            many(around.above)
        } else {
            0
        };
        let x = usize::from(b.column) - self.tile_columns.start;
        let above = &self.above.line.colors[x][plane][..above];
        let left = &tile.left.colors[usize::from(b.row) & 31][plane][..many(around.left)];
        let mut near = [0; 16];
        let both = above.len() + left.len();
        near[..above.len()].copy_from_slice(above);
        near[above.len()..both].copy_from_slice(left);
        near[..both].sort_unstable();
        let mut last = None;
        let near = near[..both]
            .iter()
            .filter(|v| last.replace(**v) != Some(**v));

        let bits = &mut tile.bits;
        let mut i = 0;
        for color in near {
            if i == out.len() {
                break;
            }
            if bits.bit() == 1 {
                out[i] = *color;
                i += 1;
            }
        }
        let new = &mut out[i..];
        if let Some((first, rest)) = new.split_first_mut() {
            *first = bits.bits(self.depth) as u16;
            let mut last = u32::from(*first);
            let mut long = if rest.is_empty() {
                0
            } else {
                self.depth - 3 + bits.bits(2)
            };
            // (Of luma no two are the same.)
            let least = u32::from(plane == 0);
            for color in rest {
                last = (last + bits.bits(long) + least).min((1 << self.depth) - 1);
                *color = last as u16;
                let left = (1 << self.depth) - last - least;
                long = long.min(left.next_power_of_two().ilog2());
            }
        }
        out.sort_unstable();
    }
    /// And those of the second one.
    fn colors_of_v(&self, bits: &mut Symbols, out: &mut [u16]) {
        if bits.bit() == 0 {
            for color in out {
                *color = bits.bits(self.depth) as u16;
            }
            return;
        }
        let long = self.depth - 4 + bits.bits(2);
        let all = 1 << self.depth;
        let mut last = bits.bits(self.depth) as i32;
        out[0] = last as u16;
        for color in &mut out[1..] {
            let mut far = bits.bits(long) as i32;
            if far != 0 && bits.bit() == 1 {
                far = -far;
            }
            last = (last + far).rem_euclid(all);
            *color = last as u16;
        }
    }
    /// Which of its colours every sample has, diagonal by diagonal (5.11.49).
    fn colors(&self, tile: &mut Tile, part: &mut Part, b: &Block) {
        let of = usize::from(b.size);
        for (kind, many) in b.palette.into_iter().enumerate() {
            let many = usize::from(many);
            if many == 0 {
                continue;
            }
            let long = |all: u8, left: usize, half: usize| {
                let half = if kind == 0 { 0 } else { half };
                let long = [usize::from(all), usize::from(all).min(left)].map(|v| (v * 4) >> half);
                // (The smallest ones share their chroma.)
                long.map(|v| if long[0] < 4 { v + 2 } else { v })
            };
            let [wide, across] = long(
                WIDE[of],
                self.columns - usize::from(b.column),
                self.halved[0],
            );
            let [high, down] = long(HIGH[of], self.rows - usize::from(b.row), self.halved[1]);
            let odds = match kind {
                0 => &mut tile.odds.color[many - 2],
                _ => &mut tile.odds.color_chroma[many - 2],
            };
            let from = part.colors.len();
            part.colors.resize(from + wide * high, 0);
            let map = &mut part.colors[from..];
            map[0] = tile.bits.below(many as u32) as u8;
            for i in 1..across + down - 1 {
                for x in ((i + 1).saturating_sub(down)..=i.min(across - 1)).rev() {
                    let at = (i - x) * wide + x;
                    let left = (x > 0).then(|| map[at - 1]);
                    let above = (i > x).then(|| map[at - wide]);
                    let corner = left.and(above).map(|_| map[at - wide - 1]);
                    let (by, first) = likeliest(left, above, corner);
                    let i = tile.bits.symbol(&mut odds[by], many);
                    map[at] = color(first, i as u8);
                }
            }
            // What lies outside of the picture is as the last sample of its line, and the last line.
            for line in map.chunks_exact_mut(wide).take(down) {
                let last = line[across - 1];
                line[across..].fill(last);
            }
            for y in down..high {
                map.copy_within((y - 1) * wide..y * wide, y * wide);
            }
        }
    }

    // -- the sizes of transforms ----------------------------------------------------------------

    /// (5.11.15 to 5.11.17.)
    fn sizes_of(&mut self, tile: &mut Tile, b: &mut Block, around: &Around, taken: bool) {
        let of = usize::from(b.size);
        let (wide, high) = (usize::from(WIDE[of]), usize::from(HIGH[of]));
        let x = usize::from(b.column) - self.tile_columns.start;
        let y = usize::from(b.row) & 31;
        let largest = LARGEST_TX[of];
        let mut tx = if b.lossless { TX_4 } else { largest };
        let choice = self.header.tx_mode == TX_MODE_SELECT && b.size > BLOCK_4 && !b.lossless;
        tile.split.clear();
        if choice && taken && !b.skip {
            b.tx[0] = largest;
            let (step_x, step_y) = (TX_WIDE[usize::from(tx)], TX_HIGH[usize::from(tx)]);
            for down in (0..high).step_by(usize::from(step_y)) {
                for across in (0..wide).step_by(usize::from(step_x)) {
                    self.split(tile, b, (down, across), tx, 0);
                }
            }
            return;
        }
        if choice && !taken {
            let long = [TX_WIDE[usize::from(tx)], TX_HIGH[usize::from(tx)]].map(|v| v * 4);
            let above = around.above.map(|above| match above.taken {
                true => WIDE[usize::from(above.size)] * 4,
                false => self.above.line.tx[x],
            });
            let left = around.left.map(|left| match left.taken {
                true => HIGH[usize::from(left.size)] * 4,
                false => tile.left.tx[y],
            });
            let by = usize::from(above.is_some_and(|v| v >= long[0]))
                + usize::from(left.is_some_and(|v| v >= long[1]));
            let steps = match TX_STEPS[of] {
                0 | 1 => usize::from(tile.bits.bool(&mut tile.odds.tx_8[by])),
                steps => {
                    let odds = &mut tile.odds.tx[usize::from(steps) - 2][by];
                    tile.bits.symbol(odds, 3)
                }
            };
            for _ in 0..steps {
                tx = TX_HALF[usize::from(tx)];
            }
        }
        b.tx[0] = tx;
        let long = match b.skip && taken {
            true => [WIDE[of], HIGH[of]],
            false => [TX_WIDE[usize::from(tx)], TX_HIGH[usize::from(tx)]],
        };
        self.above.line.tx[x..x + wide].fill(long[0] * 4);
        tile.left.tx[y..y + high].fill(long[1] * 4);
    }
    /// A transform, or the parts of it.
    fn split(
        &mut self,
        tile: &mut Tile,
        b: &Block,
        (down, across): (usize, usize),
        tx: u8,
        depth: u8,
    ) {
        let (row, column) = (usize::from(b.row) + down, usize::from(b.column) + across);
        if row >= self.rows || column >= self.columns {
            return;
        }
        let (x, y) = (column - self.tile_columns.start, row & 31);
        let of = usize::from(tx);
        let (wide, high) = (usize::from(TX_WIDE[of]), usize::from(TX_HIGH[of]));
        if tx != TX_4 && depth < 2 {
            let narrow = usize::from(usize::from(self.above.line.tx[x]) < wide * 4)
                + usize::from(usize::from(tile.left.tx[y]) < high * 4);
            let size = usize::from(b.size);
            // The square one of its longer side: 1 for 8 x 8, up to 4.
            let most = WIDE[size].max(HIGH[size]).min(16).ilog2() as usize;
            let by = (4 - most) * 6 + usize::from(usize::from(TX_MOST[of]) != most) * 3 + narrow;
            if tile.bits.bool(&mut tile.odds.split[by.min(20)]) {
                let half = TX_HALF[of];
                let (step_x, step_y) = (TX_WIDE[usize::from(half)], TX_HIGH[usize::from(half)]);
                for i in (0..high).step_by(usize::from(step_y)) {
                    for j in (0..wide).step_by(usize::from(step_x)) {
                        self.split(tile, b, (down + i, across + j), half, depth + 1);
                    }
                }
                return;
            }
        }
        self.above.line.tx[x..x + wide].fill(wide as u8 * 4);
        tile.left.tx[y..y + high].fill(high as u8 * 4);
        tile.split.push(Placed {
            down: down as u8,
            across: across as u8,
            tx,
        });
    }

    // -- taken from somewhere -------------------------------------------------------------------

    /// Where in its own picture a block is copied from (5.11.26 and what 6.10.25 asks of it).
    fn copied_from(&self, tile: &mut Tile, b: &Block, found: &Candidates) -> Done<Far> {
        let large = self.sequence.use_128x128_superblock;
        let side = if large { 32 } else { 16 };
        let near = [found.far[0][0], found.far[1][0]];
        let near = near.into_iter().find(|far| *far != [0; 2]);
        let near = near.unwrap_or(match usize::from(b.row) < self.tile_rows.start + side {
            true => [0, -(side as i16 * 4 + 256) * 8],
            false => [-(side as i16 * 4 * 8), 0],
        });
        let far = self.anew(tile, near, 1)?;
        let of = usize::from(b.size);
        let (wide, high) = (i32::from(WIDE[of]) * 4, i32::from(HIGH[of]) * 4);
        let (row, column) = (i32::from(b.row), i32::from(b.column));
        let (mut top, mut left) = (
            row * 4 + i32::from(far[0] >> 3),
            column * 4 + i32::from(far[1] >> 3),
        );
        let (bottom, right) = (top + high, left + wide);
        if b.chroma {
            left -= if wide < 8 && self.halved[0] == 1 {
                4
            } else {
                0
            };
            top -= if high < 8 && self.halved[1] == 1 {
                4
            } else {
                0
            };
        }
        let of = |range: &Range<usize>| [range.start as i32 * 4, range.end as i32 * 4];
        let ([first, last], [first_x, last_x]) = (of(&self.tile_rows), of(&self.tile_columns));
        // It lies in the tile, and long enough ago: 256 samples before this block, more for each row
        // of superblocks that it is higher.
        let (own, own_x) = (row / side as i32, column / 16);
        let (from, from_x) = ((bottom - 1) / (side as i32 * 4), (right - 1) >> 6);
        let across = (last_x - first_x - 1) / 64 + 1;
        let ago = (own - from) * across + own_x - from_x;
        let right_there = [far[0], far[1]].iter().all(|v| v & 7 == 0)
            && (top >= first && left >= first_x && bottom <= last && right <= last_x)
            && ago > 4
            && from <= own
            && from_x < own_x - 4 + (5 + i32::from(large)) * (own - from);
        match right_there {
            true => Ok(far),
            false => Err(Damaged),
        }
    }
    /// A motion that is new, by how far it is from one that is known (5.11.32). `which`: 1 within one
    /// picture.
    fn anew(&self, tile: &mut Tile, near: Far, which: usize) -> Done<Far> {
        let (bits, odds) = (&mut tile.bits, &mut tile.odds.moves[which]);
        let header = &self.rules.header;
        let joint = bits.symbol(&mut odds.joint, 4);
        let mut far = near.map(i32::from);
        for (i, far) in far.iter_mut().enumerate() {
            // (The upper bit is that of the way down.)
            if joint & (2 >> i) == 0 {
                continue;
            }
            let minus = bits.bool(&mut odds.sign[i]);
            let class = bits.symbol(&mut odds.class[i], 11);
            let (part, half);
            let whole = if class == 0 {
                let whole = usize::from(bits.bool(&mut odds.small[i]));
                part = &mut odds.small_part[i][whole];
                half = &mut odds.small_half[i];
                whole
            } else {
                part = &mut odds.part[i];
                half = &mut odds.half[i];
                let all = odds.bits[i].iter_mut().take(class).enumerate();
                all.fold(1 << class, |v, (k, odds)| {
                    v | usize::from(bits.bool(odds)) << k
                })
            };
            let part = match header.force_integer_mv {
                true => 3,
                false => bits.symbol(part, 4),
            };
            let half = !header.allow_high_precision_mv || bits.bool(half);
            let v = (whole << 3 | part << 1 | usize::from(half)) as i32 + 1;
            *far += if minus { -v } else { v };
        }
        match far.iter().all(|v| v.abs() < 1 << 14) {
            true => Ok(far.map(|v| v as i16)),
            false => Err(Damaged),
        }
    }
    /// From which pictures (5.11.25).
    fn pictures(&self, tile: &mut Tile, b: &Block, around: &Around, segment: u8) -> [i8; 2] {
        if self.on(segment, 5) {
            return [(self.feature(segment, 5) & 7) as i8, -1];
        }
        if self.on(segment, 6) || self.on(segment, 7) {
            return [1, -1];
        }
        let of = usize::from(b.size);
        let (bits, odds) = (&mut tile.bits, &mut *tile.odds);
        let near = around.pictures();
        let both = self.header.reference_select
            && WIDE[of].min(HIGH[of]) >= 2
            && bits.bool(&mut odds.both[around.both()]);
        // Whether it is a picture before this one or one after it, and which of either.
        let any = near.more(0, 4, 7);
        let before = near.more(0, 2, 4);
        let first = near.more(0, 1, 2);
        let third = near.more(2, 3, 4);
        let after = near.more(4, 6, 7);
        let fifth = near.more(4, 5, 6);
        if !both {
            let odds = &mut odds.single;
            let mut one = |by: usize, i: usize| bits.bool(&mut odds[by][i]);
            let from = if one(any, 0) {
                if one(after, 1) {
                    7
                } else {
                    5 + i8::from(one(fifth, 5))
                }
            } else if one(before, 2) {
                3 + i8::from(one(third, 4))
            } else {
                1 + i8::from(one(first, 3))
            };
            return [from, -1];
        }
        if !bits.bool(&mut odds.one_way[around.one_way()]) {
            // Both before it, or both after it.
            let odds = &mut odds.same_side;
            let mut one = |by: usize, i: usize| bits.bool(&mut odds[by][i]);
            return if one(any, 0) {
                [5, 7]
            } else if !one(near.more(1, 2, 4), 1) {
                [1, 2]
            } else {
                [1, 3 + i8::from(one(third, 2))]
            };
        }
        let one = if bits.bool(&mut odds.forward[before][0]) {
            3 + i8::from(bits.bool(&mut odds.forward[third][2]))
        } else {
            1 + i8::from(bits.bool(&mut odds.forward[first][1]))
        };
        let other = if bits.bool(&mut odds.backward[after][0]) {
            7
        } else {
            5 + i8::from(bits.bool(&mut odds.backward[fifth][1]))
        };
        [one, other]
    }
    /// All of a block that is taken from other pictures (5.11.23).
    #[allow(clippy::too_many_arguments)]
    fn taken(
        &mut self,
        tile: &mut Tile,
        b: &mut Block,
        near: &mut Beside,
        around: &Around,
        segment: u8,
        skip_mode: bool,
    ) -> Done {
        let of = usize::from(b.size);
        b.refs = match skip_mode {
            true => self.pair,
            false => self.pictures(tile, b, around, segment),
        };
        let both = b.refs[1] > 0;
        let found = candidates(self, b);
        let (bits, odds) = (&mut tile.bits, &mut *tile.odds);
        b.mode = if skip_mode {
            NEAREST_NEAREST
        } else if self.on(segment, 6) || self.on(segment, 7) {
            GLOBAL
        } else if both {
            const BY: [[u8; 5]; 3] = [[0, 1, 1, 1, 1], [1, 2, 3, 4, 4], [4, 4, 5, 6, 7]];
            let by = usize::from(BY[found.near >> 1][found.new.min(4)]);
            NEAREST_NEAREST + bits.symbol(&mut odds.both_modes[by], 8) as u8
        } else if !bits.bool(&mut odds.new_move[found.new]) {
            ANEW
        } else if !bits.bool(&mut odds.no_move[found.still]) {
            GLOBAL
        } else if !bits.bool(&mut odds.near_move[found.near]) {
            NEAREST
        } else {
            NEAR
        };
        // Which of those that were found: the first one, or one further on.
        let second = matches!(b.mode, NEAR | NEAR_NEAR | NEAR_ANEW | ANEW_NEAR);
        let first = usize::from(second);
        let mut which = first;
        if second || matches!(b.mode, ANEW | ANEW_ANEW) {
            for i in first..first + 2 {
                if found.many > i + 1 {
                    if !bits.bool(&mut odds.further[usize::from(found.further[i])]) {
                        break;
                    }
                    which = i + 1;
                }
            }
        }
        for i in 0..1 + usize::from(both) {
            let own = one_of(b.mode, i);
            b.far[i] = match own {
                GLOBAL => found.global[i],
                NEAREST => found.far[0][i],
                NEAR => found.far[which][i],
                _ => {
                    let known = if found.many > 1 { which } else { 0 };
                    self.anew(tile, found.far[known][i], 0)?
                }
            };
        }

        self.mixed(tile, b, skip_mode);
        b.motion = self.motion(tile, b, skip_mode);
        near.alike = true;
        if both && !skip_mode {
            self.mix(tile, b, near, around);
        }

        let warped = matches!(b.motion, Motion::Warped(_));
        let kind = self.header.interpolation_filter;
        if kind != INTERP_SWITCHABLE {
            b.between = [kind; 2];
            return Ok(());
        }
        let shifted = |i: usize| self.header.gm_type[b.refs[i].max(0) as usize & 7] == TRANSLATION;
        let large = WIDE[of].min(HIGH[of]) >= 2;
        let said = !skip_mode
            && !warped
            && match b.mode {
                GLOBAL if large => shifted(0),
                GLOBAL_GLOBAL if large => shifted(0) || shifted(1),
                _ => true,
            };
        if !said {
            return Ok(());
        }
        let dual = self.sequence.enable_dual_filter;
        for i in 0..1 + usize::from(dual) {
            // The filters of those beside it, if they are taken from the same picture.
            let one = |beside: Option<Beside>| {
                let there = beside.filter(|beside| beside.refs.contains(&b.refs[0]));
                there.map_or(3, |beside| usize::from(beside.between[i]))
            };
            let by = match (one(around.left), one(around.above)) {
                (left, above) if left == above => left,
                (3, one) | (one, 3) => one,
                _ => 3,
            };
            let by = (i * 2 + usize::from(both)) * 4 + by.min(3);
            b.between[i] = tile.bits.symbol(&mut tile.odds.between[by], 3) as u8;
        }
        if !dual {
            b.between[1] = b.between[0];
        }
        Ok(())
    }
    /// Whether a block made from its own picture is mixed in (5.11.28).
    fn mixed(&self, tile: &mut Tile, b: &mut Block, skip_mode: bool) {
        let right = (BLOCK_8..=BLOCK_32).contains(&b.size) && b.refs[1] < 0;
        if skip_mode || !self.sequence.enable_interintra_compound || !right {
            return;
        }
        let of = usize::from(b.size);
        let by = usize::from(GROUP[of]).max(1) - 1;
        let (bits, odds) = (&mut tile.bits, &mut *tile.odds);
        if !bits.bool(&mut odds.mixed[by]) {
            return;
        }
        let mode = bits.symbol(&mut odds.mixed_mode[by], 4);
        let wedge = bits.bool(&mut odds.mixed_wedge[of]);
        b.refs[1] = 0;
        b.mixed = Some(Mixed {
            mode: [MEAN, DOWN, ACROSS, SMOOTH][mode & 3],
            wedge: wedge.then(|| bits.symbol(&mut odds.wedge[of], 16) as u8),
        });
    }
    /// How it moves (5.11.27).
    fn motion(&self, tile: &mut Tile, b: &Block, skip_mode: bool) -> Motion {
        let of = usize::from(b.size);
        let header = &self.rules.header;
        let from = b.refs[0].max(0) as usize & 7;
        let whole = matches!(b.mode, GLOBAL | GLOBAL_GLOBAL)
            && !header.force_integer_mv
            && header.gm_type[from] > TRANSLATION;
        if skip_mode
            || !header.is_motion_mode_switchable
            || WIDE[of].min(HIGH[of]) < 2
            || whole
            || b.refs[1] >= 0
            || !self.overlaps(b)
        {
            return Motion::Simple;
        }
        let (samples, many) = self.samples(b);
        let (bits, odds) = (&mut tile.bits, &mut *tile.odds);
        if header.force_integer_mv || many == 0 || !header.allow_warped_motion || self.scaled[from]
        {
            return match bits.bool(&mut odds.overlap[of]) {
                true => Motion::Overlapped,
                false => Motion::Simple,
            };
        }
        match bits.symbol(&mut odds.motion[of], 3) {
            0 => Motion::Simple,
            1 => Motion::Overlapped,
            _ => {
                let middle = |at: u16, long: u8| i32::from(at) * 4 + i32::from(long) * 2 - 1;
                let middle = [middle(b.row, HIGH[of]), middle(b.column, WIDE[of])];
                Motion::Warped(fitted(&samples[..many], middle, b.far[0]))
            }
        }
    }
    /// A block above it or to the left is taken from another picture (7.10.3).
    fn overlaps(&self, b: &Block) -> bool {
        let of = usize::from(b.size);
        let (row, column) = (i32::from(b.row), i32::from(b.column));
        let across = i32::from(WIDE[of]).min(self.columns as i32 - column);
        let down = i32::from(HIGH[of]).min(self.rows as i32 - row);
        let there =
            |row: i32, column: i32| self.inside(row, column) && self.moved(row, column).refs[0] > 0;
        (0..across)
            .step_by(2)
            .any(|i| there(row - 1, (column + i) | 1))
            || (0..down)
                .step_by(2)
                .any(|i| there((row + i) | 1, column - 1))
    }
    /// How the blocks around it move that are taken from the same picture (7.10.4), and how many of
    /// them there are.
    fn samples(&self, b: &Block) -> ([Sample; 8], usize) {
        let of = usize::from(b.size);
        let (row, column) = (i32::from(b.row), i32::from(b.column));
        let (wide, high) = (i32::from(WIDE[of]), i32::from(HIGH[of]));
        let most = (wide.max(high) * 4).clamp(16, 112);
        let (mut all, mut many, mut seen) = ([[0; 4]; 8], 0, 0);
        let mut add = |row: i32, column: i32| {
            if seen >= 8 || !self.inside(row, column) || !self.made(row, column) {
                return;
            }
            let other = self.moved(row, column);
            if other.refs != [b.refs[0], -1] {
                return;
            }
            let size = usize::from(other.size);
            let middle = |at: i32, long: i32| ((at & !(long - 1)) * 4 + long * 2 - 1) * 8;
            let y = middle(row, i32::from(HIGH[size]));
            let x = middle(column, i32::from(WIDE[size]));
            let far = other.far[0].map(i32::from);
            let off = |i: usize| (far[i] - i32::from(b.far[0][i])).abs();
            seen += 1;
            let near = off(0) + off(1) <= most;
            if near || seen == 1 {
                all[many] = [y, x, y + far[0], x + far[1]];
                many += usize::from(near);
            }
        };
        let (mut corner, mut right) = (true, true);
        if self.inside(row - 1, column) {
            let other = |at: i32| i32::from(WIDE[usize::from(self.moved(row - 1, at).size)]);
            let first = other(column);
            if wide <= first {
                let back = column & (first - 1);
                corner &= back == 0;
                right &= first - back <= wide;
                add(row - 1, column);
            } else {
                let mut i = 0;
                while i < wide.min(self.columns as i32 - column) {
                    let long = other(column + i).min(wide);
                    add(row - 1, column + i);
                    i += long;
                }
            }
        }
        if self.inside(row, column - 1) {
            let other = |at: i32| i32::from(HIGH[usize::from(self.moved(at, column - 1).size)]);
            let first = other(row);
            if high <= first {
                corner &= row & (first - 1) == 0;
                add(row, column - 1);
            } else {
                let mut i = 0;
                while i < high.min(self.rows as i32 - row) {
                    let long = other(row + i).min(high);
                    add(row + i, column - 1);
                    i += long;
                }
            }
        }
        if corner {
            add(row - 1, column - 1);
        }
        if right && wide.max(high) <= 16 {
            add(row - 1, column + wide);
        }
        // If none of them moves nearly as this one does, the first one counts.
        let many = if seen > 0 { many.max(1) } else { 0 };
        (all, many)
    }
    /// How two pictures are mixed (5.11.29).
    fn mix(&self, tile: &mut Tile, b: &mut Block, near: &mut Beside, around: &Around) {
        let of = usize::from(b.size);
        let (bits, odds) = (&mut tile.bits, &mut *tile.odds);
        // What those beside it say, or, of one that is taken from the last picture alone, `alone`.
        let count = |alone: usize, said: fn(&Beside) -> bool| -> usize {
            let one = |beside: &Beside| match beside.one() {
                false => usize::from(said(beside)),
                true => usize::from(beside.refs[0] == 7) * alone,
            };
            around.above.as_ref().map_or(0, one) + around.left.as_ref().map_or(0, one)
        };
        if self.sequence.enable_masked_compound {
            let by = count(3, |b| b.masked).min(5);
            near.masked = bits.bool(&mut odds.masked[by]);
        }
        if near.masked {
            // (Only some sizes have wedges.)
            let wedged = matches!(b.size, 3..=9 | 18 | 19);
            b.mix = if wedged && !bits.bool(&mut odds.mask[of]) {
                let which = bits.symbol(&mut odds.wedge[of], 16) as u8;
                Mix::Wedge(which, bits.bit() == 1)
            } else {
                Mix::Difference(bits.bit() == 1)
            };
        } else if self.sequence.enable_jnt_comp {
            let far = b.refs.map(|r| self.distances[r.max(0) as usize & 7].abs());
            let by = usize::from(far[0] == far[1]) * 3 + count(1, |b| b.alike);
            near.alike = bits.bool(&mut odds.distance[by]);
            if !near.alike {
                b.mix = Mix::Distance;
            }
        }
    }

    // -- coefficients ---------------------------------------------------------------------------

    /// A block without any: those after it go by that.
    fn nothing(&mut self, tile: &mut Tile, b: &Block) {
        let of = usize::from(b.size);
        let x = usize::from(b.column) - self.tile_columns.start;
        let y = usize::from(b.row) & 31;
        for plane in 0..if b.chroma { 3 } else { 1 } {
            let [half_x, half_y] = if plane > 0 { self.halved } else { [0; 2] };
            let across = x >> half_x..(x + usize::from(WIDE[of])) >> half_x;
            let down = y >> half_y..(y + usize::from(HIGH[of])) >> half_y;
            self.above.line.levels[plane][across].fill(0);
            tile.left.levels[plane][down].fill(0);
        }
    }
    /// Those of a block, by parts of 64 x 64 (5.11.34).
    fn coefficients(
        &mut self,
        tile: &mut Tile,
        part: &mut Part,
        b: &Block,
        segment: u8,
        taken: bool,
    ) {
        let of = usize::from(b.size);
        let (wide, high) = (usize::from(WIDE[of]), usize::from(HIGH[of]));
        let header = &self.rules.header;
        let kinds = {
            // Of luma the stream may tell the kind, unless nothing is coarser than the picture itself.
            quantiser(header, usize::from(segment), header.quant.base_q_idx) > 0
        };
        let with = quantiser(header, usize::from(segment), tile.quantiser);
        let of = Of {
            b,
            taken,
            kinds,
            quantisers: [0, 1, 2].map(|plane| self.quantisers(plane, with)),
            levels: match b.lossless || !header.quant.using_qmatrix {
                true => [15; 3],
                false => [header.quant.qm_y, header.quant.qm_u, header.quant.qm_v],
            },
        };
        let split = std::mem::take(&mut tile.split);
        let mut luma = split.iter().peekable();
        for down in (0..high).step_by(16) {
            for across in (0..wide).step_by(16) {
                let (lines, columns) = ((high - down).min(16), (wide - across).min(16));
                // Those of luma as they were divided, or all of one size.
                if split.is_empty() {
                    self.grid(tile, part, &of, 0, (down, across), (lines, columns));
                }
                let inside = |at: &&Placed| {
                    usize::from(at.down) < down + 16 && usize::from(at.across) < across + 16
                };
                while let Some(at) = luma.next_if(inside) {
                    let place = (usize::from(at.down), usize::from(at.across));
                    self.transform(tile, part, &of, 0, at.tx, place);
                }
                for plane in 1..if b.chroma { 3 } else { 1 } {
                    let [half_x, half_y] = self.halved;
                    let from = (down >> half_y, across >> half_x);
                    let long = ((lines >> half_y).max(1), (columns >> half_x).max(1));
                    self.grid(tile, part, &of, plane, from, long);
                }
            }
        }
        tile.split = split;
    }
    /// All transforms of a plane, line by line.
    fn grid(
        &mut self,
        tile: &mut Tile,
        part: &mut Part,
        of: &Of,
        plane: usize,
        (down, across): (usize, usize),
        (lines, columns): (usize, usize),
    ) {
        let tx = of.b.tx[usize::from(plane > 0)];
        let (wide, high) = (TX_WIDE[usize::from(tx)], TX_HIGH[usize::from(tx)]);
        for y in (0..lines).step_by(usize::from(high)) {
            for x in (0..columns).step_by(usize::from(wide)) {
                self.transform(tile, part, of, plane, tx, (down + y, across + x));
            }
        }
    }
    fn quantisers(&self, plane: usize, with: u8) -> [u32; 2] {
        let quant = &self.header.quant;
        let [first, others] = [
            [quant.delta_q_y_dc, 0],
            [quant.delta_q_u_dc, quant.delta_q_u_ac],
            [quant.delta_q_v_dc, quant.delta_q_v_ac],
        ][plane];
        let depth = (self.depth as usize - 8) / 2;
        let at = |more: i8| (i32::from(with) + i32::from(more)).clamp(0, 255) as usize;
        let of = [&FIRST[depth.min(2)], &OTHERS[depth.min(2)]];
        [u32::from(of[0][at(first)]), u32::from(of[1][at(others)])]
    }
    /// One transform (5.11.35, 5.11.39, 5.11.47), whose place in the block is told in blocks of 4 x 4
    /// of its plane.
    fn transform(
        &mut self,
        tile: &mut Tile,
        part: &mut Part,
        of: &Of,
        plane: usize,
        tx: u8,
        (down, across): (usize, usize),
    ) {
        let (b, rules) = (of.b, self.rules);
        let [half_x, half_y] = if plane > 0 { self.halved } else { [0; 2] };
        let x = (usize::from(b.column) >> half_x) + across;
        let y = (usize::from(b.row) >> half_y) + down;
        let (columns, rows) = (self.columns >> half_x, self.rows >> half_y);
        if x >= columns || y >= rows {
            return;
        }
        let t = usize::from(tx);
        let (wide, high) = (usize::from(TX_WIDE[t]), usize::from(TX_HIGH[t]));
        let from_x = x - (self.tile_columns.start >> half_x);
        let from_y = ((usize::from(b.row) & 31) >> half_y) + down;
        // (Sixteen of either, as one number: there is room for more than there are.)
        let above = self.above.line.levels[plane][from_x..]
            .first_chunk_mut()
            .expect("room");
        let left = tile.left.levels[plane][from_y..]
            .first_chunk_mut()
            .expect("room");
        let (up, side) = (u128::from_le_bytes(*above), u128::from_le_bytes(*left));
        let near = [up & FEW[wide], side & FEW[high]];

        // Whether it has any, by how large those around it were.
        let size = usize::from((TX_LEAST[t] + TX_MOST[t] + 1) >> 1);
        let own = match plane {
            0 => usize::from(b.size),
            _ => usize::from(CHROMA[usize::from(b.size)][half_x][half_y]).min(21),
        };
        let (all_x, all_y) = (usize::from(WIDE[own]), usize::from(HIGH[own]));
        let by = if plane > 0 {
            let near = usize::from(near[0] != 0) + usize::from(near[1] != 0);
            7 + near + if all_x * all_y > wide * high { 3 } else { 0 }
        } else if (all_x, all_y) == (wide, high) {
            0
        } else {
            // The largest on either side: nothing, up to three, or more.
            const SOME: u128 = u128::from_le_bytes([63; 16]);
            const LARGE: u128 = u128::from_le_bytes([60; 16]);
            let [a, b] = near.map(|v| usize::from(v & SOME != 0) + usize::from(v & LARGE != 0));
            [[1, 2, 3], [2, 4, 5], [3, 5, 6]][a][b]
        };
        let (bits, odds) = (&mut tile.bits, &mut *tile.odds);
        let none = bits.bool(&mut odds.coefficients.none[size][by]);
        // (Of a block that is taken from somewhere, chroma has the kind luma has there.)
        let place = ((usize::from(b.row) & 31) + (down << half_y)) * 32
            + ((usize::from(b.column) & 31) + (across << half_x));
        let kind = match (plane, none) {
            (0, true) => COSINE,
            (0, _) => rules.kind(bits, odds, of, tx),
            _ if b.lossless || TX_MOST[t] > TX_32 => COSINE,
            _ => {
                let kind = match of.taken {
                    true => tile.kinds[place & 1023],
                    false => KIND_OF[usize::from(b.chroma_mode).min(13)],
                };
                match KINDS[usize::from(of.taken)][rules.set(tx, of.taken)] >> kind & 1 {
                    1 => kind,
                    _ => COSINE,
                }
            }
        };
        if plane == 0 && of.taken && b.chroma {
            for line in tile.kinds[place & 1023..].chunks_mut(32).take(high) {
                let long = wide.min(line.len());
                line[..long].fill(kind);
            }
        }
        let piece = part.stream.room(self.spare);
        let room: &mut [u32; LARGEST] = piece.all[piece.many..].first_chunk_mut().expect("as many");
        let (level, many);
        if none {
            (level, many) = (0, 0);
            room[0] = Transform::word(tx, kind, 0, [0; 2]);
        } else {
            // (Those with the sign of one kind and of the other: which are more.)
            const LESS: u128 = u128::from_le_bytes([64; 16]);
            const MORE: u128 = u128::from_le_bytes([128; 16]);
            let count = |kind: u128| near.iter().map(|v| (v & kind).count_ones()).sum::<u32>();
            let signs = match count(LESS).cmp(&count(MORE)) {
                std::cmp::Ordering::Equal => 0,
                std::cmp::Ordering::Greater => 1,
                std::cmp::Ordering::Less => 2,
            };
            let way = match kind {
                10 | 12 | 14 => Way::Down,
                11 | 13 | 15 => Way::Across,
                _ => Way::Both,
            };
            let (word, out) = room.split_first_mut().expect("as many");
            let read = Residue {
                tx,
                way,
                chroma: plane > 0,
                quantiser: of.quantisers[plane],
                matrix: match kind < AS_IS {
                    true => Matrix::new(of.levels[plane], plane > 0, tx),
                    false => None,
                },
                depth: rules.depth,
                sizes: self.sizes,
            }
            .read(
                bits,
                &mut odds.coefficients,
                signs,
                out.first_chunk_mut().expect("as many"),
            );
            *word = Transform::word(tx, kind, read.many, read.last);
            (level, many) = (read.level, read.many);
        }
        piece.many += 1 + many;
        // (Beyond the picture there is nothing.)
        let level = u128::from_le_bytes([level; 16]);
        let new = |old: u128, all: usize, inside: usize| {
            (old & !FEW[all] | level & FEW[all.min(inside)]).to_le_bytes()
        };
        *above = new(up, wide, columns - x);
        *left = new(side, high, rows - y);
    }

    // -- restoration ----------------------------------------------------------------------------

    /// The units that begin in a superblock (5.11.57).
    fn units(&self, tile: &mut Tile, part: &mut Part, (row, column): (usize, usize), side: usize) {
        let header = &self.rules.header;
        if header.allow_intrabc || !header.lr.uses_lr {
            return;
        }
        for plane in 0..self.planes {
            let kind = header.lr.frame_restoration_type[plane];
            if kind == RESTORE_NONE {
                continue;
            }
            let [half_x, half_y] = if plane > 0 { self.halved } else { [0; 2] };
            let size = self.unit(plane);
            let [columns, rows] = self.units_of(plane);
            let first = |at: usize| (at * (4 >> half_y)).div_ceil(size);
            // (They lie in the picture as it is once it is as wide as it should be.)
            let across = |at: usize| {
                let wide = (4 >> half_x) * header.superres_denom as usize;
                (at * wide).div_ceil(size * 8)
            };
            for y in first(row)..first(row + side).min(rows) {
                for x in across(column)..across(column + side).min(columns) {
                    part.units.push(Unit {
                        plane: plane as u8,
                        row: y as u16,
                        column: x as u16,
                        how: restored(tile, plane, kind),
                    });
                }
            }
        }
    }
}
impl Rules {
    /// Which kinds of transforms there may be (5.11.48).
    fn set(&self, tx: u8, taken: bool) -> usize {
        let t = usize::from(tx);
        let (least, most) = (TX_LEAST[t], TX_MOST[t]);
        let few = self.header.reduced_tx_set;
        match (taken, most) {
            (_, TX_64) => 0,
            (true, TX_32) => 3,
            (true, _) if few => 3,
            (true, _) => 1 + usize::from(least == TX_16),
            (false, TX_32) => 0,
            (false, _) => 1 + usize::from(few || least == TX_16),
        }
    }
    fn kind(&self, bits: &mut Symbols, odds: &mut Odds, of: &Of, tx: u8) -> u8 {
        let set = self.set(tx, of.taken);
        if set == 0 || !of.kinds {
            return COSINE;
        }
        let size = usize::from(TX_LEAST[usize::from(tx)]);
        if of.taken {
            return match set {
                1 => {
                    let i = bits.symbol(&mut odds.kind_inter_1[size.min(1)], 16);
                    [9, 10, 11, 12, 13, 14, 15, 0, 1, 2, 4, 5, 3, 6, 7, 8][i & 15]
                }
                2 => {
                    let i = bits.symbol(&mut odds.kind_inter_2, 12);
                    [9, 10, 11, 0, 1, 2, 4, 5, 3, 6, 7, 8][i.min(11)]
                }
                _ => match bits.bool(&mut odds.kind_inter_3[size.min(3)]) {
                    true => COSINE,
                    false => AS_IS,
                },
            };
        }
        // (A filter counts as one of these modes.)
        let mode = match of.b.filter {
            0 => of.b.mode,
            filter => [MEAN, DOWN, ACROSS, 6, MEAN][usize::from(filter - 1).min(4)],
        };
        let mode = usize::from(mode).min(12);
        if set == 1 {
            let i = bits.symbol(&mut odds.kind_intra_1[size.min(1)][mode], 7);
            [9, 0, 10, 11, 3, 1, 2][i.min(6)]
        } else {
            let i = bits.symbol(&mut odds.kind_intra_2[size.min(2)][mode], 5);
            [9, 0, 3, 1, 2][i.min(4)]
        }
    }
    /// How long the units are in which a plane is restored.
    pub fn unit(&self, plane: usize) -> usize {
        let lr = &self.header.lr;
        let less = if plane > 0 { lr.uv_shift } else { 0 };
        64 << lr.unit_shift.min(2) >> less.min(1)
    }
    /// How many of them there are across and down (`count_units_in_frame`).
    pub fn units_of(&self, plane: usize) -> [usize; 2] {
        let halved = if plane > 0 { self.halved } else { [0; 2] };
        let size = self.unit(plane);
        let long = [self.header.upscaled_width, self.header.frame_height];
        [0, 1].map(|i| {
            let long = (long[i] as usize + halved[i]) >> halved[i];
            ((long + size / 2) / size).max(1)
        })
    }
}
/// How one of them is (5.11.58).
fn restored(tile: &mut Tile, plane: usize, kind: u8) -> Restored {
    let (bits, odds) = (&mut tile.bits, &mut *tile.odds);
    let kind = match kind {
        RESTORE_WIENER => u8::from(bits.bool(&mut odds.wiener)) * RESTORE_WIENER,
        RESTORE_SGRPROJ => u8::from(bits.bool(&mut odds.guided)) * RESTORE_SGRPROJ,
        _ => bits.symbol(&mut odds.restored, 3) as u8,
    };
    match kind {
        RESTORE_NONE => Restored::Not,
        RESTORE_WIENER => {
            const RANGE: [[i32; 2]; 3] = [[-5, 11], [-23, 9], [-17, 47]];
            let first = usize::from(plane > 0);
            let mut out = [[0; 3]; 2];
            for (out, last) in out.iter_mut().zip(&mut tile.restored[plane]) {
                for i in first..3 {
                    out[i] = close_to(bits, last[i], RANGE[i], i as u32 + 1);
                    last[i] = out[i];
                }
            }
            Restored::Wiener(out)
        }
        _ => {
            let set = bits.bits(4) as u8;
            let last = &mut tile.guided[plane];
            // (Some sets have only one of the two filters.)
            last[0] = match set {
                10..=13 => 0,
                _ => close_to(bits, last[0], [-96, 32], 4),
            };
            last[1] = match set {
                14.. => (128 - i32::from(last[0])).clamp(-32, 95) as i8,
                _ => close_to(bits, last[1], [-32, 96], 4),
            };
            Restored::Guided(set, *last)
        }
    }
}
/// A number of a range, the likelier the nearer it is to another one of it.
fn close_to(bits: &mut Symbols, near: i8, [low, high]: [i32; 2], k: u32) -> i8 {
    let (all, near) = ((high - low) as u32, (i32::from(near) - low) as u32);
    let (mut from, mut long) = (0, k);
    let far = loop {
        if all <= from + (3 << long) {
            break from + bits.below(all - from);
        }
        if bits.bit() == 0 {
            break from + bits.bits(long);
        }
        // (The first two parts are as long as each other.)
        from += 1 << long;
        long += u32::from(from > 1 << k);
    };
    let from = |near: u32| match far {
        _ if far > 2 * near => far,
        _ if far & 1 == 1 => near - far.div_ceil(2),
        _ => near + far / 2,
    };
    let v = if 2 * near <= all {
        from(near)
    } else {
        all - 1 - from(all - 1 - near)
    };
    (low + v as i32) as i8
}

/// A transform of luma: where in its block, in blocks of 4 x 4, and its size.
#[derive(Clone, Copy, Debug)]
struct Placed {
    down: u8,
    across: u8,
    tx: u8,
}
/// What all transforms of a block go by.
struct Of<'a> {
    b: &'a Block,
    taken: bool,
    /// The stream tells the kinds of those of luma.
    kinds: bool,
    /// Of each plane, for the first coefficient and for the others; and which matrix changes them.
    quantisers: [[u32; 2]; 3],
    levels: [u8; 3],
}
/// The kinds that the sets of transforms have, a bit for each: of a block made from its own picture,
/// and of one from another.
const KINDS: [[u16; 4]; 2] = [
    [1, 0b1110_0000_1111, 0b0010_0000_1111, 0],
    [1, 0xffff, 0x0fff, 0b0010_0000_0001],
];
/// The kind of the chroma of a block made from its own picture, by its mode (`Mode_To_Txfm`).
const KIND_OF: [u8; 14] = [0, 1, 2, 0, 3, 1, 2, 2, 1, 3, 1, 2, 3, 0];

/// The mode of one of two motions of a block (`get_mode`).
fn one_of(mode: u8, i: usize) -> u8 {
    let both = match mode {
        NEAREST_NEAREST => [NEAREST; 2],
        NEAR_NEAR => [NEAR; 2],
        NEAREST_ANEW => [NEAREST, ANEW],
        ANEW_NEAREST => [ANEW, NEAREST],
        NEAR_ANEW => [NEAR, ANEW],
        ANEW_NEAR => [ANEW, NEAR],
        GLOBAL_GLOBAL => [GLOBAL; 2],
        ANEW_ANEW => [ANEW; 2],
        one => [one; 2],
    };
    both[i & 1]
}
/// The colours those around a sample have, the likeliest first, and what the symbol for its own goes
/// by (5.11.50). Three that are the same stand for none.
fn likeliest(left: Option<u8>, above: Option<u8>, corner: Option<u8>) -> (usize, [u8; 3]) {
    let (Some(a), Some(b), Some(c)) = (left, above, corner) else {
        let one = left.or(above).unwrap_or(0);
        return (0, [one; 3]);
    };
    match (a == b, a == c, b == c) {
        (true, true, _) => (4, [a; 3]),
        (true, ..) => (3, [a, c, c]),
        (_, true, _) => (2, [a, b, b]),
        (.., true) => (2, [b, a, a]),
        _ => (1, [a.min(b), a.max(b), c]),
    }
}
/// The `i`-th of all colours, where some come first and the others after them in their order.
fn color(first: [u8; 3], i: u8) -> u8 {
    let [a, b, c] = first;
    let many = 1 + u8::from(a != b) + u8::from(b != c);
    if i < many {
        return first[usize::from(i)];
    }
    let mut sorted = first;
    sorted.sort_unstable();
    let mut v = i - many;
    let mut last = None;
    for before in sorted {
        // (Each counts once.)
        if last.replace(before) != Some(before) && v >= before {
            v += 1;
        }
    }
    v
}
