//! A picture under way: a row of superblocks after the other it is made from what is read of it
//! ([`super::read`]), and each row is finished with the next one ([`super::finish`]).

use std::collections::VecDeque;
use std::ops::Range;
use std::sync::Arc;

use super::super::bands::{Frame, Sample, Shape, Shelf};
use super::edges::{Edges, Outline, Sides, Smooth};
use super::finish::{Finish, Marks};
use super::inter::{self, apart, filter_of, Between, From, Keep, Made, Put, Source, SIDE};
use super::intra::{self, Around, How, Luma, FIRST};
use super::mix::{self, by_distance, Mask, Onto};
use super::moves::{Far, Moved, GLOBAL, GLOBAL_GLOBAL, TRANSLATION};
use super::odds::Odds;
use super::read::{
    Block, Column, Mix, Motion, Part, Place, Rules, Transforms, AS_LUMA, MEAN, SMOOTH,
};
use super::ringing::Rung;
use super::sizes::*;
use super::told::{self, Others, Told};
use super::transform;
use super::warp::{shear, Shear, Warp};
use crate::bitstream::av1::{Av1FrameHeader, Av1SequenceHeader};

/// How a picture is kept.
pub(super) fn shape_of(header: &Av1FrameHeader, sequence: &Av1SequenceHeader) -> Shape {
    let color = &sequence.color;
    let wide = header.upscaled_width as usize;
    Shape {
        wide,
        high: header.frame_height as usize,
        planes: color.num_planes(),
        halved: [
            u32::from(color.subsampling_x),
            u32::from(color.subsampling_y),
        ],
        band: 6,
        // (The last eight samples of a line may be written together.)
        room: wide.next_multiple_of(16) - wide + 16,
    }
}

/// A picture this one is made from.
pub(super) struct Reference<S: Sample> {
    pub frame: Arc<Frame<S, ()>>,
    /// How large it is against this one, in parts of `2^14`, across and down.
    scale: [i32; 2],
}
impl<S: Sample> Reference<S> {
    /// `None` if it is so much larger or smaller that the format does not allow it (7.11.3.3), or
    /// another kind of picture.
    pub fn new(frame: Arc<Frame<S, ()>>, header: &Av1FrameHeader, shape: Shape) -> Option<Self> {
        let from = frame.shape;
        let own = [header.frame_width as usize, header.frame_height as usize];
        let fits = |own: usize, other: usize| 2 * own >= other && own <= 16 * other;
        if !fits(own[0], from.wide)
            || !fits(own[1], from.high)
            || (from.planes, from.halved) != (shape.planes, shape.halved)
        {
            return None;
        }
        let scale = |other: usize, own: usize| (((other << 14) + own / 2) / own) as i32;
        Some(Self {
            scale: [scale(from.wide, own[0]), scale(from.high, own[1])],
            frame,
        })
    }
}

/// All that a picture is made from.
pub(super) struct Plan<S: Sample> {
    pub header: Av1FrameHeader,
    pub sequence: Arc<Av1SequenceHeader>,
    pub data: Vec<u8>,
    /// Where each tile lies in it, as far as they came.
    pub tiles: Vec<Range<usize>>,
    pub references: [Option<Reference<S>>; 7],
    /// What these tell of themselves, and how large they are.
    pub others: [Option<Arc<Told>>; 7],
    pub sizes: [[u32; 2]; 7],
    /// What this one does.
    pub told: Arc<Told>,
    /// Nothing is smoothed or restored in the end.
    pub plain: bool,
}

/// So many blocks ahead the memory of a PC is asked for what one will be made from, where samples have
/// two bytes: 6 % less time for a picture in 4K. (Where they have one byte, and on other processors, to
/// ask takes longer than it saves.)
const AHEAD: usize = 5;
/// So many lines of luma above the row at hand are kept: what is finished with that row.
pub(super) const BEFORE: usize = 16;
pub(super) const AFTER: usize = 8;
/// The lines at hand, of each plane: a row of superblocks, and the last ones before it.
#[derive(Default)]
pub(super) struct Window<S> {
    pub planes: [Vec<S>; 3],
    pub stride: [usize; 3],
}
impl<S: Sample> Window<S> {
    fn begin(&mut self, shape: Shape, columns: usize, side: usize) {
        for c in 0..3 {
            let there = c < shape.planes;
            let [across, down] = shape.halved(c);
            // (Blocks end with their superblock, and are written to a little beyond that.)
            let stride = ((columns.next_multiple_of(side) * 4) >> across) + 16;
            // (And two lines below them may be looked at, though they do not count.)
            let lines = (BEFORE + side * 4 + AFTER) >> down;
            self.stride[c] = stride;
            // (What is in it is nobody's.)
            self.planes[c].resize(if there { stride * lines } else { 0 }, S::default());
        }
    }
    /// The last lines of the row before become those above this one.
    fn after(&mut self, before: &Self, shape: Shape) {
        for c in 0..shape.planes {
            let down = shape.halved(c)[1];
            let many = (BEFORE >> down) * self.stride[c];
            let end = self.planes[c].len() - (AFTER >> down) * self.stride[c];
            if before.planes[c].len() == self.planes[c].len() {
                self.planes[c][..many].copy_from_slice(&before.planes[c][end - many..end]);
            }
        }
    }
}

/// With what a picture is read, from its beginning until all of its tiles are.
#[derive(Default)]
pub(super) struct Reader {
    /// What reads each tile, and what every one of them began with.
    pub columns: Vec<Column>,
    odds: Option<Box<Odds>>,
}
impl Reader {
    /// Makes ready to read the tiles of a picture. (All that others tell is there.)
    pub fn begin<S: Sample>(&mut self, plan: &Plan<S>) -> Rules {
        let others = Others {
            told: plan.others.each_ref().map(|told| told.as_deref()),
            sizes: plan.sizes,
        };
        told::begin(
            &plan.header,
            &plan.sequence,
            &others,
            &mut self.columns,
            &mut self.odds,
        )
    }
    /// They are read: says what the picture leaves for others.
    pub fn end<S: Sample>(&self, plan: &Plan<S>, rules: &Rules) {
        if let Some(odds) = &self.odds {
            told::end(rules, &self.columns, odds, &plan.told);
        }
    }
    /// All of them could be read.
    pub fn whole(&self) -> bool {
        self.columns.iter().all(|tile| tile.whole)
    }
}
/// What is read of each tile and not made yet: its rows of superblocks, in their order.
#[derive(Default)]
pub(super) struct Said(Vec<VecDeque<Part>>);
impl Said {
    pub fn begin(&mut self, rules: &Rules) {
        self.0.clear();
        self.0.resize_with(rules.tiles.len(), VecDeque::new);
    }
    /// The next row of a tile.
    pub fn add(&mut self, tile: usize, part: Part) {
        if let Some(rows) = self.0.get_mut(tile) {
            rows.push_back(part);
        }
    }
    /// The tiles that have a part of row `number` of superblocks.
    fn of(rules: &Rules, number: usize) -> impl Iterator<Item = usize> + '_ {
        let row = number * rules.side();
        let all = rules.tiles.iter().enumerate();
        all.filter(move |(_, tile)| tile.rows.contains(&row))
            .map(|(i, _)| i)
    }
    /// Whether row `number` can be made, those before it being taken: it is read, and all is there that
    /// it is made from, as far as can be seen before.
    pub fn there<S: Sample>(&self, plan: &Plan<S>, rules: &Rules, number: usize) -> bool {
        Self::of(rules, number).all(|i| {
            let part = self.0.get(i).and_then(VecDeque::front);
            part.is_some_and(|part| {
                let reach = part.reach.iter().skip(1).zip(&plan.references);
                reach
                    .filter(|(reach, _)| **reach > i32::MIN)
                    .all(|(reach, reference)| {
                        let Some(reference) = reference else {
                            return true;
                        };
                        // (A filter looks at four lines more.)
                        let line = i64::from((*reach >> 3) + 4);
                        let line = (line * i64::from(reference.scale[1])) >> 14;
                        let frame = &reference.frame;
                        frame.there(line.clamp(0, frame.shape.high as i64 - 1) as usize)
                    })
            })
        })
    }
    /// Its parts, each with the number of its tile.
    pub fn take(&mut self, rules: &Rules, number: usize) -> Vec<(usize, Part)> {
        let of = Self::of(rules, number);
        of.filter_map(|i| Some((i, self.0.get_mut(i)?.pop_front()?)))
            .collect()
    }
}

/// A row of superblocks, from when it is begun until it is finished and the next one, too.
#[derive(Default)]
pub(super) struct Row<S> {
    /// What it is made from, until it is finished.
    pub parts: Vec<(usize, Part)>,
    window: Window<S>,
    edges: Edges,
    some: Marks,
}
/// How rows are finished, one after the other.
pub(super) struct Ending<S: Sample> {
    filter: Smooth,
    finish: Finish<S>,
}
impl<S: Sample> Default for Ending<S> {
    fn default() -> Self {
        Self {
            filter: Smooth::new(0, 8),
            finish: Finish::default(),
        }
    }
}
/// How they are made: what a picture needs from one row to the next.
pub(super) struct Own<S: Sample> {
    /// The lowest line of the row above, from before anything smoothed it, as the prediction inside
    /// the picture wants it.
    above: [Vec<S>; 3],
    sides: Sides,
    /// The blocks above are of smooth modes, of luma and of chroma, by columns of 4 x 4.
    smooth: [Vec<bool>; 2],
    /// How the whole picture moves against each of the seven, where that is more than a shift.
    globals: [Option<(Warp, Shear)>; 8],
    /// Nothing was asked for that is not there.
    pub sound: bool,
}
impl<S: Sample> Default for Own<S> {
    fn default() -> Self {
        Self {
            above: Default::default(),
            sides: Sides::default(),
            smooth: Default::default(),
            globals: Default::default(),
            sound: true,
        }
    }
}
/// Room to work in, of each thread.
pub(super) struct Room<S> {
    around: Around<S>,
    transform: transform::Work,
    inter: inter::Work<S>,
    made: [Made; 2],
    /// How two are mixed: that of the whole block, and what chroma has of it.
    mask: [Mask; 2],
    /// Another prediction of the same block.
    other: [S; SIDE * SIDE],
    /// What luma has beside its mean, for both planes of chroma.
    luma: Luma,
}
impl<S: Sample> Default for Room<S> {
    fn default() -> Self {
        Self {
            around: Around::default(),
            transform: transform::Work::default(),
            inter: inter::Work::default(),
            made: [[0; SIDE * SIDE]; 2],
            mask: [[0; SIDE * SIDE]; 2],
            other: [S::default(); SIDE * SIDE],
            luma: Luma::default(),
        }
    }
}

impl<S: Rung + Between> Own<S> {
    /// Makes ready to make a picture, and to finish it.
    pub fn begin(&mut self, ending: &mut Ending<S>, shape: Shape, plan: &Plan<S>, rules: &Rules) {
        let header = &plan.header;
        for above in &mut self.above {
            above.clear();
        }
        for smooth in &mut self.smooth {
            smooth.clear();
            smooth.resize(rules.columns + 32, false);
        }
        self.sides
            .begin(header.frame_width as usize, shape.halved[0]);
        self.globals = std::array::from_fn(|i| {
            let warp = header.gm_params[i];
            let turned = header.gm_type[i] > TRANSLATION && !rules.scaled[i];
            turned.then(|| shear(&warp).map(|shear| (warp, shear)))?
        });
        self.sound = true;
        ending.filter = Smooth::new(header.loop_filter.sharpness, rules.depth);
        ending.finish.begin(rules, shape, plan.plain);
    }
    /// How many rows of superblocks there are.
    pub fn rows(rules: &Rules) -> usize {
        rules.rows.div_ceil(rules.side())
    }
    /// Makes row `number` of superblocks.
    pub fn row(
        &mut self,
        frame: &Frame<S, ()>,
        plan: &Plan<S>,
        rules: &Rules,
        room: &mut Room<S>,
        row: &mut Row<S>,
        number: usize,
    ) {
        let (header, shape, side) = (&plan.header, frame.shape, rules.side());
        let Row {
            parts,
            window,
            edges,
            some,
        } = row;
        window.begin(shape, rules.columns, side);
        edges.begin(header.frame_width as usize, shape.halved[0], side);
        some.begin(rules.columns, side);
        let Self {
            above,
            sides,
            smooth,
            globals,
            sound,
        } = self;
        for (above, stride) in above.iter_mut().zip(window.stride) {
            above.resize(stride, S::default());
        }
        sides.row();
        let mut maker = Maker {
            plan,
            rules,
            shape,
            side,
            top: number * side,
            window,
            above,
            frame,
            edges,
            sides,
            some,
            room,
            smooth: Beside {
                above: smooth,
                left: [[false; 32]; 2],
            },
            decoded: Default::default(),
            superblock: None,
            globals,
            sound,
        };
        for (tile, part) in parts.iter() {
            maker.smooth.left = Default::default();
            maker.part(&rules.tiles[*tile], part);
        }
        maker.keep_last();
    }
}

impl<S: Rung + Between> Ending<S> {
    /// Finishes what can be of row `number`, which is made; `before`: the one before it, which is
    /// finished as far as it could be.
    pub fn row(
        &mut self,
        frame: &Frame<S, ()>,
        (plan, rules): (&Plan<S>, &Rules),
        shelf: &Shelf<S>,
        row: &mut Row<S>,
        before: Option<&Row<S>>,
        number: usize,
    ) {
        let (header, shape, side) = (&plan.header, frame.shape, rules.side());
        for (tile, part) in &row.parts {
            let tile = &rules.tiles[*tile];
            self.finish.said(tile, number * (side / 16), part);
        }
        let (top, window) = (number * side * 4, &mut row.window);
        if let Some(before) = before {
            window.after(&before.window, shape);
        }
        let level = &header.loop_filter.level;
        if (level[0] > 0 || level[1] > 0) && !plan.plain {
            for c in 0..shape.planes {
                if c > 0 && level[1 + c] == 0 {
                    continue;
                }
                let [_, down] = shape.halved(c);
                let stride = window.stride[c];
                let first = (BEFORE >> down) * stride;
                // (No edge below the picture is smoothed, nor to the right of it.)
                let high = (side >> down).min((shape.high - top).div_ceil(4 << down));
                let lines = &mut window.planes[c];
                self.filter.row(&row.edges, c, lines, first, stride, high);
            }
        }
        let last = top + side * 4 >= header.mi_rows as usize * 4;
        self.finish.row(window, &row.some, frame, shelf, top, last);
    }
}

/// Where in a superblock there is something already, by places of 4 x 4 samples of a plane: from the
/// line above it and the column before it on.
#[derive(Clone, Copy)]
struct Decoded([u64; 34]);
impl Default for Decoded {
    fn default() -> Self {
        Self([0; 34])
    }
}
impl Decoded {
    /// `side`: how many places it has across and down; `there`: how many the tile has from it on.
    fn begin(&mut self, side: [usize; 2], there: [usize; 2]) {
        let many = there[0].min(side[0] + 1);
        self.0 = [0; 34];
        self.0[0] = (1 << (many + 1)) - 1;
        // (What lies below on the left of a whole superblock is not there yet.)
        self.0[1..=side[1].min(there[1])].fill(1);
    }
    fn at(&self, x: isize, y: isize) -> bool {
        self.0[(y + 1) as usize] >> (x + 1) & 1 == 1
    }
    fn add(&mut self, [x, y]: [usize; 2], [wide, high]: [usize; 2]) {
        let places = ((1u64 << wide) - 1) << (x + 1);
        for line in &mut self.0[y + 1..y + 1 + high] {
            *line |= places;
        }
    }
}
/// The blocks beside one that are of smooth modes, of luma and of chroma.
struct Beside<'a> {
    above: &'a mut [Vec<bool>; 2],
    left: [[bool; 32]; 2],
}

struct Maker<'a, S: Sample> {
    plan: &'a Plan<S>,
    rules: &'a Rules,
    shape: Shape,
    /// How many blocks of 4 x 4 a superblock has a side, and the first row of those at hand.
    side: usize,
    top: usize,
    window: &'a mut Window<S>,
    above: &'a mut [Vec<S>; 3],
    frame: &'a Frame<S, ()>,
    edges: &'a mut Edges,
    sides: &'a mut Sides,
    some: &'a mut Marks,
    room: &'a mut Room<S>,
    smooth: Beside<'a>,
    decoded: [Decoded; 3],
    superblock: Option<usize>,
    /// How the whole picture moves against each of the seven, where that is more than a shift.
    globals: &'a [Option<(Warp, Shear)>; 8],
    /// Nothing was asked for that is not there.
    sound: &'a mut bool,
}
/// What is left of what a tile says of the row at hand.
struct Rest<'a> {
    others: &'a [Moved],
    transforms: Transforms<'a>,
    palettes: &'a [[[u16; 8]; 3]],
    colors: &'a [u8],
}
/// A block in one plane.
#[derive(Clone, Copy)]
struct Spot {
    c: usize,
    halved: [u32; 2],
    /// Its first place in blocks of 4 x 4 samples of the plane, in the picture, and its size.
    at: [usize; 2],
    size: [usize; 2],
    /// There is something to its left, and above it.
    there: [bool; 2],
}

impl<'a, S: Rung + Between> Maker<'a, S> {
    fn halved(&self, c: usize) -> [u32; 2] {
        self.shape.halved(c)
    }
    /// The place of a sample of plane `c` among the lines at hand, whose numbers are those of the
    /// picture.
    fn index(&self, c: usize, x: usize, y: usize) -> usize {
        let down = self.halved(c)[1];
        (y + (BEFORE >> down) - ((self.top * 4) >> down)) * self.window.stride[c] + x
    }
    /// The last line of the row, before it is smoothed.
    fn keep_last(&mut self) {
        for c in 0..self.shape.planes {
            let (stride, down) = (self.window.stride[c], self.halved(c)[1]);
            let last = ((BEFORE + self.side * 4) >> down) * stride - stride;
            self.above[c].copy_from_slice(&self.window.planes[c][last..last + stride]);
        }
    }

    /// All blocks of a tile in the row at hand.
    fn part(&mut self, tile: &Place, part: &Part) {
        let mut rest = Rest {
            others: &part.others,
            transforms: part.stream.all(),
            palettes: &part.palettes,
            colors: &part.colors,
        };
        for blocks in &part.blocks {
            for (i, b) in blocks.iter().enumerate() {
                if cfg!(target_arch = "x86_64") && !S::SMALL {
                    if let Some(next) = blocks.get(i + AHEAD) {
                        self.fetch(next);
                    }
                }
                self.block(tile, b, &mut rest);
            }
        }
    }
    /// Has the memory bring what a block will be made from.
    #[inline(always)]
    fn fetch(&self, b: &Block) {
        let of = usize::from(b.size);
        let size = [usize::from(WIDE[of]) * 4, usize::from(HIGH[of]) * 4];
        let first = [i32::from(b.column) * 4, i32::from(b.row) * 4];
        for (from, far) in b.refs.into_iter().zip(b.far) {
            if from <= 0 {
                continue;
            }
            let Some(reference) = &self.plan.references[(from as usize & 7).max(1) - 1] else {
                continue;
            };
            for c in 0..if b.chroma { self.shape.planes } else { 1 } {
                let [across, down] = self.shape.halved(c);
                let x = ((first[0] + (i32::from(far[1]) >> 3)) >> across) - 3;
                let y = ((first[1] + (i32::from(far[0]) >> 3)) >> down) - 3;
                let size = [(size[0] >> across) + 8, (size[1] >> down) + 7];
                reference.frame.fetch(c, (x, y), size);
            }
        }
    }
    fn block(&mut self, tile: &Place, b: &Block, rest: &mut Rest) {
        let (row, column) = (usize::from(b.row), usize::from(b.column));
        let superblock = column / self.side;
        let planes = self.shape.planes;
        if self.superblock.replace(superblock) != Some(superblock) {
            let there = [
                tile.columns.end - superblock * self.side,
                tile.rows.end - self.top,
            ];
            for c in 0..planes {
                let halved = self.halved(c);
                let of = |long: [usize; 2]| [long[0] >> halved[0], long[1] >> halved[1]];
                self.decoded[c].begin(of([self.side; 2]), of(there));
            }
        }
        let of = usize::from(b.size);
        let (wide, high) = (usize::from(WIDE[of]), usize::from(HIGH[of]));
        if !b.skip {
            self.some.add(row - self.top, column, [wide, high]);
        }
        let taken = b.copied || b.refs[0] > 0;
        let spot = |c: usize| {
            let halved = self.halved(c);
            let at = [column >> halved[0], row >> halved[1]];
            let first = [
                tile.columns.start >> halved[0],
                tile.rows.start >> halved[1],
            ];
            Spot {
                c,
                halved,
                at,
                size: [(wide >> halved[0]).max(1), (high >> halved[1]).max(1)],
                there: [at[0] > first[0], at[1] > first[1]],
            }
        };
        let spots = [spot(0), spot(1), spot(2)];
        let spots = &spots[..if b.chroma { 3 } else { 1 }];
        // (Of chroma those beside it that have it count.)
        let line = row & 31;
        let smooth = [0, 1].map(|kind| {
            let (above, left) = (&self.smooth.above[kind], &self.smooth.left[kind]);
            let spot = spots.get(kind).unwrap_or(&spots[0]);
            let (x, y) = match kind {
                0 => (column, line),
                _ => (
                    column | self.shape.halved[0] as usize,
                    line | self.shape.halved[1] as usize,
                ),
            };
            spot.there[1] && above[x] || spot.there[0] && left[y]
        });
        if taken {
            self.taken(b, spots, smooth, rest);
        } else {
            self.own(b, spots, smooth, rest);
        }
        let is_smooth = |mode: u8| (SMOOTH..SMOOTH + 3).contains(&mode);
        let kinds = [
            Some(!taken && is_smooth(b.mode)),
            b.chroma.then_some(!taken && is_smooth(b.chroma_mode)),
        ];
        for (kind, own) in kinds.into_iter().enumerate() {
            if let Some(own) = own {
                self.smooth.above[kind][column..column + wide].fill(own);
                self.smooth.left[kind][line..(line + high).min(32)].fill(own);
            }
        }
    }

    // -- made from the picture itself -----------------------------------------------------------

    fn own(&mut self, b: &Block, spots: &[Spot], smooth: [bool; 2], rest: &mut Rest) {
        if b.palette != [0; 2] {
            self.colored(b, spots, rest);
        }
        let [wide, high] = spots[0].size;
        // By parts of 64 x 64, of each plane after the other, and transform by transform.
        for down in (0..high).step_by(16) {
            for across in (0..wide).step_by(16) {
                let mut luma_end = [0; 2];
                for spot in spots {
                    let kind = usize::from(spot.c > 0);
                    let tx = usize::from(b.tx[kind]);
                    let (tx_wide, tx_high) = (usize::from(TX_WIDE[tx]), usize::from(TX_HIGH[tx]));
                    let [half_x, half_y] = spot.halved;
                    let (from_x, from_y) = (across >> half_x, down >> half_y);
                    let to_x = (from_x + (16 >> half_x)).min(spot.size[0]);
                    let to_y = (from_y + (16 >> half_y)).min(spot.size[1]);
                    for y in (from_y..to_y).step_by(tx_high) {
                        for x in (from_x..to_x).step_by(tx_wide) {
                            let at = [spot.at[0] + x, spot.at[1] + y];
                            if at[0] >= self.rules.columns >> half_x
                                || at[1] >= self.rules.rows >> half_y
                            {
                                continue;
                            }
                            let there = [spot.there[0] || x > 0, spot.there[1] || y > 0];
                            if b.palette[kind] == 0 {
                                let how = self.how(b, spot, kind, smooth[kind], there, at);
                                self.predict(spot.c, at, [tx_wide, tx_high], &how);
                                if kind == 1 && b.chroma_mode == AS_LUMA {
                                    self.like_luma(b, spot, [tx_wide, tx_high], luma_end);
                                }
                            }
                            if kind == 0 {
                                luma_end = [(at[0] + tx_wide) * 4, (at[1] + tx_high) * 4];
                            }
                            if !b.skip {
                                self.next(b, spot.c, at, rest);
                            }
                            self.after(b, spot, at, [tx_wide, tx_high], [true; 2], tx);
                        }
                    }
                }
            }
        }
    }
    fn how(
        &self,
        b: &Block,
        spot: &Spot,
        kind: usize,
        smooth: bool,
        there: [bool; 2],
        at: [usize; 2],
    ) -> How {
        let all = [
            self.rules.columns >> spot.halved[0],
            self.rules.rows >> spot.halved[1],
        ];
        How {
            mode: match (kind, b.chroma_mode) {
                (0, _) => b.mode,
                (_, AS_LUMA) => MEAN,
                (_, mode) => mode,
            },
            turned: b.angle[kind],
            filter: if kind == 0 { b.filter } else { 0 },
            there,
            even: self.rules.sequence.enable_intra_edge_filter,
            smooth,
            inside: [0, 1].map(|i| (all[i] - at[i]) * 4),
            depth: self.rules.depth,
        }
    }
    /// Predicts so many places of 4 x 4 of a plane from what lies around them (7.11.2).
    fn predict(&mut self, c: usize, at: [usize; 2], size: [usize; 2], how: &How) {
        let halved = self.halved(c);
        let stride = self.window.stride[c];
        let [x, y] = at.map(|v| v * 4);
        let [wide, high] = size.map(|v| v * 4);
        let index = self.index(c, x, y);
        // Where it lies in its superblock.
        let first = [
            ((at[0] << halved[0]) / self.side * self.side) >> halved[0],
            self.top >> halved[1],
        ];
        let (place_x, place_y) = ((at[0] - first[0]) as isize, (at[1] - first[1]) as isize);
        let decoded = &self.decoded[c];
        let [right, below] = how.looks();
        let plane = &self.window.planes[c];
        let around = &mut self.room.around;
        let near = |v: i32| S::of((1 << (how.depth - 1)) + v);
        let [left_there, above_there] = how.there;
        // The line above: of the row before from what was kept of it.
        let line = match place_y {
            0 => &self.above[c][..],
            _ => &plane[index - stride - x..][..stride],
        };
        let above = &mut around.above[FIRST..];
        let long = if right { wide + high } else { wide };
        if above_there {
            let far = right && decoded.at(place_x + size[0] as isize, place_y - 1);
            let many = if far { 2 * wide } else { wide }
                .min(how.inside[0])
                .min(long);
            above[..many].copy_from_slice(&line[x..x + many]);
            let last = above[many - 1];
            above[many..long].fill(last);
        } else {
            let v = if left_there {
                plane[index - 1]
            } else {
                near(-1)
            };
            above[..long].fill(v);
        }
        let left = &mut around.left[FIRST..];
        let long = if below { wide + high } else { high };
        if left_there {
            let far = below && decoded.at(place_x - 1, place_y + size[1] as isize);
            let many = if far { 2 * high } else { high }
                .min(how.inside[1])
                .min(long);
            let lines = plane[index - 1..].iter().step_by(stride);
            for (left, v) in left[..many].iter_mut().zip(lines) {
                *left = *v;
            }
            let last = left[many - 1];
            left[many..long].fill(last);
        } else {
            let v = if above_there { line[x] } else { near(1) };
            left[..long].fill(v);
        }
        let corner = match (above_there, left_there) {
            (true, true) => line[x - 1],
            (true, _) => line[x],
            (_, true) => plane[index - 1],
            _ => near(0),
        };
        (around.above[FIRST - 1], around.left[FIRST - 1]) = (corner, corner);
        let out = &mut self.window.planes[c][index..];
        intra::predict(out, stride, [wide, high], how, around);
    }
    /// Chroma as its luma goes, on top of its mean (7.11.5). `end`: where the luma of the block ends.
    fn like_luma(&mut self, b: &Block, spot: &Spot, size: [usize; 2], end: [usize; 2]) {
        let [wide, high] = size.map(|v| v * 4);
        let halved = spot.halved;
        let [x, y] = [0, 1].map(|i| (spot.at[i] * 4) << halved[i]);
        let from = self.index(0, x, y);
        let (luma, chroma) = self.window.planes.split_at_mut(1);
        // (It is the same for both of them, and the first is made first.)
        let own = &mut self.room.luma;
        if spot.c == 1 {
            let there = [end[0] - x, end[1] - y];
            own.gather(
                &luma[0][from..],
                self.window.stride[0],
                [wide, high],
                halved,
                there,
            );
        }
        let stride = self.window.stride[spot.c];
        let down = halved[1];
        let line = spot.at[1] * 4 + (BEFORE >> down) - ((self.top * 4) >> down);
        let out = &mut chroma[spot.c - 1][line * stride + spot.at[0] * 4..];
        own.add(out, stride, high, b.share[spot.c - 1], self.rules.depth);
    }
    /// A block of few colours (7.11.4).
    fn colored(&mut self, b: &Block, spots: &[Spot], rest: &mut Rest) {
        let Some((colors, palettes)) = rest.palettes.split_first() else {
            return;
        };
        rest.palettes = palettes;
        for (kind, many) in b.palette.into_iter().enumerate() {
            let Some(first) = spots.get(kind).filter(|_| many > 0) else {
                continue;
            };
            let [wide, high] = first.size.map(|v| v * 4);
            let Some((map, colors_left)) = rest.colors.split_at_checked(wide * high) else {
                return;
            };
            rest.colors = colors_left;
            let planes = if kind == 0 { 0..1 } else { 1..3 };
            for c in planes {
                let from = self.index(c, first.at[0] * 4, first.at[1] * 4);
                let colors = colors[c].map(|v| S::of(i32::from(v)));
                let stride = self.window.stride[c];
                let lines = self.window.planes[c][from..].chunks_mut(stride);
                for (line, map) in lines.zip(map.chunks_exact(wide)) {
                    for (out, i) in line.iter_mut().zip(map) {
                        *out = colors[usize::from(*i & 7)];
                    }
                }
            }
        }
    }

    // -- what comes on top ----------------------------------------------------------------------

    /// Adds the next transform of the stream, whose place in the plane is `at`.
    fn next(&mut self, b: &Block, c: usize, at: [usize; 2], rest: &mut Rest) {
        let Some(next) = rest.transforms.next() else {
            return;
        };
        if next.list.is_empty() {
            return;
        }
        let depth = self.rules.depth;
        let stride = self.window.stride[c];
        let from = self.index(c, at[0] * 4, at[1] * 4);
        let to = transform::To {
            out: &mut self.window.planes[c][from..],
            stride,
            top: (1 << depth) - 1,
        };
        if b.lossless {
            transform::add_exact(next.list, to);
        } else {
            let of = (next.tx, next.kind);
            transform::add(
                &mut self.room.transform,
                of,
                next.list,
                next.last,
                depth,
                to,
            );
        }
    }
    /// Notes a transform, or many of one size: that it is there, and its edges.
    fn after(
        &mut self,
        b: &Block,
        spot: &Spot,
        at: [usize; 2],
        size: [usize; 2],
        edges: [bool; 2],
        tx: usize,
    ) {
        let halved = spot.halved;
        let first = [
            ((at[0] << halved[0]) / self.side * self.side) >> halved[0],
            self.top >> halved[1],
        ];
        let place = [at[0] - first[0], at[1] - first[1]];
        self.decoded[spot.c].add(place, size);
        if spot.c < 2 {
            let outline = Outline {
                chroma: spot.c > 0,
                at: [at[0], place[1]],
                size,
                tx: [usize::from(TX_WIDE[tx]), usize::from(TX_HIGH[tx])],
                edges: [edges[0] && at[0] > 0, edges[1] && at[1] > 0],
                levels: b.smooth,
            };
            self.edges.add(self.sides, &outline);
        }
    }

    // -- taken from somewhere -------------------------------------------------------------------

    fn taken(&mut self, b: &Block, spots: &[Spot], smooth: [bool; 2], rest: &mut Rest) {
        let others = rest.others.get(b.others as usize..).unwrap_or(&[]);
        for spot in spots {
            self.plane(b, others, spot, smooth[usize::from(spot.c > 0)]);
        }
        let [wide, high] = spots[0].size;
        if b.skip {
            // (Only its own edges are smoothed.)
            for spot in spots {
                let tx = usize::from(b.tx[usize::from(spot.c > 0)]);
                self.after(b, spot, spot.at, spot.size, [true; 2], tx);
            }
            return;
        }
        for down in (0..high).step_by(16) {
            for across in (0..wide).step_by(16) {
                for spot in spots {
                    let tx = b.tx[usize::from(spot.c > 0)];
                    let [half_x, half_y] = spot.halved;
                    let (from_x, from_y) = (across >> half_x, down >> half_y);
                    let to_x = (from_x + (16 >> half_x)).min(spot.size[0]);
                    let to_y = (from_y + (16 >> half_y)).min(spot.size[1]);
                    let (tx_wide, tx_high) = (TX_WIDE[usize::from(tx)], TX_HIGH[usize::from(tx)]);
                    for y in (from_y..to_y).step_by(usize::from(tx_high)) {
                        for x in (from_x..to_x).step_by(usize::from(tx_wide)) {
                            let at = [spot.at[0] + x, spot.at[1] + y];
                            self.divided(b, spot, at, tx, rest);
                        }
                    }
                }
            }
        }
    }
    /// A transform, or the smaller ones it is divided into, as the stream has them (5.11.36).
    fn divided(&mut self, b: &Block, spot: &Spot, at: [usize; 2], tx: u8, rest: &mut Rest) {
        let [half_x, half_y] = spot.halved;
        if at[0] >= self.rules.columns >> half_x || at[1] >= self.rules.rows >> half_y {
            return;
        }
        let of = usize::from(tx);
        let (wide, high) = (usize::from(TX_WIDE[of]), usize::from(TX_HIGH[of]));
        if tx == TX_4 || rest.transforms.size().is_none_or(|next| next == tx) {
            self.next(b, spot.c, at, rest);
            self.after(b, spot, at, [wide, high], [true; 2], of);
            return;
        }
        let half = TX_HALF[of];
        let (step_x, step_y) = (TX_WIDE[usize::from(half)], TX_HIGH[usize::from(half)]);
        for y in (0..high).step_by(usize::from(step_y)) {
            for x in (0..wide).step_by(usize::from(step_x)) {
                self.divided(b, spot, [at[0] + x, at[1] + y], half, rest);
            }
        }
    }

    /// The prediction of a block in one plane (5.11.33).
    fn plane(&mut self, b: &Block, others: &[Moved], spot: &Spot, smooth: bool) {
        let [wide, high] = spot.size.map(|v| v * 4);
        let [x, y] = spot.at.map(|v| v * 4);
        let own = Moved {
            far: b.far,
            refs: b.refs,
            size: b.size,
            mode: b.mode,
            between: b.between,
        };
        if let Some(mixed) = b.mixed {
            let how = How {
                mode: mixed.mode,
                turned: 0,
                filter: 0,
                ..self.how(
                    b,
                    spot,
                    usize::from(spot.c > 0),
                    smooth,
                    spot.there,
                    spot.at,
                )
            };
            self.predict(spot.c, spot.at, spot.size, &how);
        }
        // Chroma of the smallest blocks is taken from where each of those goes that share it, if all
        // of them are taken from another picture.
        let of = usize::from(b.size);
        let shared = [
            spot.halved[0] == 1 && WIDE[of] == 1,
            spot.halved[1] == 1 && HIGH[of] == 1,
        ];
        if spot.c > 0 && shared != [false; 2] {
            let [across, down] = shared.map(|shared| 1 + usize::from(shared));
            let others = &others[..across * down];
            if others.iter().all(|other| other.refs[0] > 0) {
                let size = [wide / across, high / down];
                for (i, other) in others.iter().enumerate() {
                    let at = [x + i % across * size[0], y + i / across * size[1]];
                    self.piece(b, spot, other, at, size);
                }
                return;
            }
        }
        self.piece(b, spot, &own, [x, y], [wide, high]);
        if b.motion == Motion::Overlapped {
            self.overlapped(b, others, spot);
        }
    }
    /// So many samples of a plane from `at` on, moved as `moved` says (7.11.3.1).
    fn piece(&mut self, b: &Block, spot: &Spot, moved: &Moved, at: [usize; 2], size: [usize; 2]) {
        let c = spot.c;
        let depth = self.rules.depth;
        let stride = self.window.stride[c];
        let index = self.index(c, at[0], at[1]);
        let both = moved.refs[1] > 0;
        for i in 0..1 + usize::from(both) {
            let from = moved.refs[i];
            // How it is turned, if it is: as those around it say, or as the whole picture.
            let warp = match b.motion {
                _ if size[0] < 8 || size[1] < 8 || self.rules.header.force_integer_mv => None,
                Motion::Warped(Some(warp)) => shear(&warp).map(|shear| (warp, shear)),
                Motion::Warped(None) => None,
                _ if matches!(b.mode, GLOBAL | GLOBAL_GLOBAL) => {
                    self.globals[from.max(0) as usize & 7]
                }
                _ => None,
            };
            let between = [
                filter_of(moved.between[1], size[0]),
                filter_of(moved.between[0], size[1]),
            ];
            let Self {
                plan,
                frame,
                window,
                room,
                shape,
                top,
                rules,
                ..
            } = self;
            let Room {
                inter: work,
                made,
                other,
                ..
            } = &mut **room;
            let own_lines;
            let copy;
            let (source, scale) = if b.copied {
                // (Nothing smooths a picture that copies from itself: its lines are as they were.)
                let down = shape.halved(c)[1];
                let first = (*top * 4) >> down;
                copy = window.planes[c].clone();
                let lines = &copy;
                own_lines = move |y: usize| match y.checked_sub(first) {
                    Some(y) => &lines[(y + (BEFORE >> down)) * stride..][..stride],
                    None => frame.line_with_room(c, y),
                };
                let all = [rules.columns * 4, rules.rows * 4];
                let all = [all[0] >> shape.halved(c)[0], all[1] >> down];
                (Source::Own(&own_lines, all), [1 << 14; 2])
            } else {
                let reference = &plan.references[(from.clamp(1, 7) - 1) as usize];
                let Some(reference) = reference else {
                    *self.sound = false;
                    return;
                };
                (Source::Frame(&reference.frame), reference.scale)
            };
            let (place, step) = place(at, moved.far[i], spot.halved, scale);
            let from = From {
                source,
                c,
                depth,
                at: place,
                step,
                between,
                size,
            };
            let top = (1 << depth) - 1;
            macro_rules! make {
                ($end:expr) => {{
                    let mut end = $end;
                    match &warp {
                        Some((warp, shear)) => {
                            from.warped(work, (warp, shear), at, spot.halved, &mut end);
                        }
                        None => from.make(work, &mut end),
                    }
                }};
            }
            if both {
                make!(Keep {
                    out: &mut made[i],
                    stride: apart(size[0]),
                });
            } else if b.mixed.is_some() {
                make!(Put {
                    out: &mut other[..],
                    stride: apart(size[0]),
                    top,
                });
            } else {
                make!(Put {
                    out: &mut window.planes[c][index..],
                    stride,
                    top,
                });
            }
        }
        let Room {
            made,
            other,
            mask,
            inter,
            ..
        } = &mut *self.room;
        let mut onto = Onto {
            out: &mut self.window.planes[c][index..],
            stride,
            size,
            depth,
            found: inter.found,
        };
        // A mask is made with luma; what chroma has of it, with the first of its planes.
        let [whole, half] = mask;
        let coarser = |half: &mut Mask, whole: &Mask| {
            let size = [size[0] << spot.halved[0], size[1] << spot.halved[1]];
            mix::coarser(half, whole, size, spot.halved);
        };
        if let Some(mixed) = b.mixed {
            match mixed.wedge {
                None => mix::own_share(half, mixed.mode, size),
                Some(which) if c == 0 => mix::wedge(whole, b.size, which, false),
                Some(_) if c == 1 => coarser(half, whole),
                Some(_) => {}
            }
            let mask = if mixed.wedge.is_some() && c == 0 {
                whole
            } else {
                half
            };
            onto.mixed(other, |y| &mask[y * apart(size[0])..]);
        } else if both {
            let distance = |r: i8| self.rules.distances[r.max(0) as usize & 7];
            match b.mix {
                Mix::Mean => return onto.mean(made),
                Mix::Distance => return onto.weighed(made, by_distance(moved.refs.map(distance))),
                _ if c == 1 => coarser(half, whole),
                Mix::Wedge(which, other) if c == 0 => mix::wedge(whole, b.size, which, other),
                Mix::Difference(inverse) if c == 0 => {
                    mix::difference(whole, made, size, depth, inverse);
                }
                _ => {}
            }
            onto.masked(made, if c == 0 { whole } else { half });
        }
    }
    fn overlapped(&mut self, b: &Block, others: &[Moved], spot: &Spot) {
        let of = usize::from(b.size);
        let (mut x, mut y) = (usize::from(b.column), usize::from(b.row));
        let [half_x, half_y] = spot.halved;
        let size = spot.size.map(|v| v * 4);
        let kind = CHROMA[of][half_x as usize][half_y as usize];
        let own = if spot.c == 0 { b.size } else { kind };
        let place = |x: usize, y: usize| [(x * 4) >> half_x, (y * 4) >> half_y];
        let (first, [above, left]) = (place(x, y), b.beside.map(usize::from));
        if (BLOCK_8..NO_SIZE).contains(&own) {
            for other in &others[..above] {
                let step = usize::from(WIDE[usize::from(other.size)]).clamp(2, 16);
                if other.refs[0] > 0 {
                    let part = [
                        size[0].min((step * 4) >> half_x),
                        (size[1] >> 1).min(32 >> half_y),
                    ];
                    self.overlap(spot, other, [place(x, y)[0], first[1]], part, false);
                }
                x += step;
            }
        }
        for other in &others[above..above + left] {
            let step = usize::from(HIGH[usize::from(other.size)]).clamp(2, 16);
            if other.refs[0] > 0 {
                let part = [
                    (size[0] >> 1).min(32 >> half_x),
                    size[1].min((step * 4) >> half_y),
                ];
                self.overlap(spot, other, [first[0], place(x, y)[1]], part, true);
            }
            y += step;
        }
    }
    fn overlap(
        &mut self,
        spot: &Spot,
        other: &Moved,
        at: [usize; 2],
        size: [usize; 2],
        beside: bool,
    ) {
        let c = spot.c;
        let depth = self.rules.depth;
        let reference = &self.plan.references[(other.refs[0].clamp(1, 7) - 1) as usize];
        let Some(reference) = reference else {
            *self.sound = false;
            return;
        };
        let (place, step) = place(at, other.far[0], spot.halved, reference.scale);
        let from = From {
            source: Source::Frame(&reference.frame),
            c,
            depth,
            at: place,
            step,
            between: [
                filter_of(other.between[1], size[0]),
                filter_of(other.between[0], size[1]),
            ],
            size,
        };
        let room = &mut *self.room;
        from.make(
            &mut room.inter,
            &mut Put {
                out: &mut room.other[..],
                stride: apart(size[0]),
                top: (1 << depth) - 1,
            },
        );
        let index = self.index(c, at[0], at[1]);
        let mut onto = Onto {
            out: &mut self.window.planes[c][index..],
            stride: self.window.stride[c],
            size,
            depth,
            found: self.room.inter.found,
        };
        onto.overlapped(&self.room.other, beside);
    }
}

/// Where a block lies in another picture, in parts of 1024 of a sample, and how far it is from one
/// sample to the next (7.11.3.3).
#[inline(always)]
fn place(at: [usize; 2], far: Far, halved: [u32; 2], scale: [i32; 2]) -> ([i32; 2], [i32; 2]) {
    // (A motion is told down first.)
    let far = [far[1], far[0]];
    let (mut place, mut step) = ([0; 2], [1024; 2]);
    for i in 0..2 {
        let here = ((at[i] as i32) << 4) + ((2 * i32::from(far[i])) >> halved[i]);
        if scale[i] == 1 << 14 {
            place[i] = here << 6;
            continue;
        }
        let round = |v: i64, by: u32| {
            let half = 1i64 << by >> 1;
            if v < 0 {
                -((-v + half) >> by)
            } else {
                (v + half) >> by
            }
        };
        let base = i64::from(here + 8) * i64::from(scale[i]) - (8 << 14);
        place[i] = round(base, 8) as i32 + 32;
        step[i] = round(i64::from(scale[i]), 4) as i32;
    }
    (place, step)
}
