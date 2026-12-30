//! A picture under way: a row of macroblocks after the other is read and made, blocks go over into each other,
//! edges are smoothed, and four rows at a time are handed over as soon as nothing below them changes them any
//! more.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::super::bands::{Band, Frame, Shape, Shelf};
use super::super::codes::{Bits, Damaged, Done};
use super::super::lanes::I16x8;
use super::blocks::{Edge, Near, Own as OwnBlock, Scale, Sizes, Way, NO_EDGE};
use super::edges::{Edges, Kept, Lines as Sides, Seen, Smooth};
use super::header::{Entry, Kind, Lap as Lapped, Lines, Picture, Steps};
use super::lap::Lap;
use super::looks::{Tables, TABLES};
use super::motion::Far;
use super::moves::Reference;
use super::transform::{self, transformed, Block};
use super::Notes;

pub(super) fn shape_of(size: [usize; 2], advanced: bool) -> Shape {
    let whole = size.map(|v| v.next_multiple_of(16));
    // (Beyond the edge of a picture its last samples go on: in the advanced profile those of the film, else
    // those of the last macroblocks.)
    let [wide, high] = if advanced { size } else { whole };
    Shape {
        wide,
        high,
        planes: 3,
        halved: [1; 2],
        band: 6,
        room: whole[0] - wide,
    }
}

/// A frame as it came, or one of its fields.
pub(super) struct Part {
    pub picture: Picture,
    pub data: Vec<u8>,
    /// In which row of macroblocks each slice begins, where in the data it is, and how many bits there come
    /// before its macroblocks.
    pub slices: Vec<(usize, Range<usize>, usize)>,
}
impl Part {
    /// `at`: how many bits of `data` its header has. (One that is the last picture again has nothing else.)
    pub fn new(picture: Picture, data: Vec<u8>, at: usize) -> Self {
        let slices = match picture.kind {
            Kind::Same => Vec::new(),
            _ => vec![(0, 0..data.len(), at)],
        };
        Self {
            picture,
            data,
            slices,
        }
    }
    /// A slice that begins with row `row`.
    pub fn add(&mut self, row: usize, data: &[u8], at: usize) {
        let from = self.data.len();
        self.data.extend_from_slice(data);
        self.slices.push((row, from..self.data.len(), at));
    }
}
/// All that a picture is made from.
pub(super) struct Plan {
    pub advanced: bool,
    pub entry: Entry,
    /// Markers may stand between the rows of macroblocks.
    pub marked: bool,
    /// All of it, or a field after the other.
    pub parts: Vec<Part>,
    /// For each of these the one that is shown before it, and the one after it. (Where it needs none the
    /// first one stands in for what is lost of it.)
    pub references: Vec<[Option<Reference>; 2]>,
    /// How others see the first field once the second one is made from it.
    pub first_light: Option<Arc<super::moves::Light>>,
}

/// What one thread needs for a picture, kept for the next one.
#[derive(Default)]
pub(super) struct Own {
    /// Macroblocks of the row at hand, and of the one above it.
    rows: [Vec<Square>; 2],
    /// What those of the row above leave for blocks that need no other picture either.
    below: Vec<Kin>,
    lap: Lap,
    kept: Kept,
    /// Fields, before both are one frame.
    fields: Arc<Shelf<u8>>,
}

/// A macroblock as those beside and below it want to know it.
#[derive(Clone, Copy)]
pub(super) struct Square {
    /// How far its blocks of luma go, to either side.
    pub far: [[Far; 4]; 2],
    /// Which of them lead to the field that is not its own, to either side.
    pub other: [u8; 2],
    /// They are those of its fields: two for the upper lines, two for the lower ones.
    pub fields: bool,
    pub seen: Seen,
}
impl Default for Square {
    fn default() -> Self {
        Self {
            far: Default::default(),
            other: [0; 2],
            fields: false,
            seen: Seen::default(),
        }
    }
}
/// What a macroblock leaves for blocks of those below it or beside it that need no other picture: the edges
/// of two of its blocks of luma, and of both of chroma, if these need none.
#[derive(Clone, Copy)]
struct Kin {
    own: u8,
    /// Which blocks of luma have more than one coefficient.
    some: u8,
    scale: Scale,
    edges: [Edge; 4],
}
impl Kin {
    fn none(scale: Scale) -> Self {
        Self {
            own: 0,
            some: 0,
            scale,
            edges: [NO_EDGE; 4],
        }
    }
    fn edge(&self, i: usize) -> Option<(&Edge, &Scale)> {
        (self.own >> i & 1 > 0).then_some((&self.edges[i], &self.scale))
    }
    /// The first coefficient of one.
    fn first(&self, i: usize, scale: &Scale) -> Option<i16> {
        let (edge, own) = self.edge(i)?;
        Some(own.first_for(scale, edge.first))
    }
}

/// The macroblock at hand.
#[derive(Clone, Copy, Default)]
pub(super) struct Spot {
    pub at: usize,
    pub row: usize,
    pub column: usize,
    /// Its first sample in the band, in each plane.
    pub first: [usize; 3],
}
/// What is told of its blocks.
#[derive(Clone, Copy)]
pub(super) struct Told {
    /// Which of them need no other picture, and which have coefficients (the former: more than one).
    pub own: u8,
    pub these: u8,
    pub scale: Scale,
    /// Those of the former differ from those of a neighbour.
    pub foreseen: bool,
    /// Those of the latter: how they are transformed.
    pub shape: Option<super::looks::Shape>,
    /// Every other line of luma is another block's.
    pub split: bool,
}

/// Makes a picture. Says whether all of it could be made.
pub(super) fn make(
    frame: &Frame<u8, Notes>,
    plan: &Plan,
    own: &mut Own,
    shelf: &Shelf<u8>,
    stop: &AtomicBool,
) -> bool {
    let Some(first) = plan.parts.first() else {
        return false;
    };
    let shape = frame.shape;
    let to = |frame, first| To {
        frame,
        notes: Some(frame),
        first,
    };
    if first.picture.front.lines != Lines::Fields {
        return Maker::new(plan, 0, to(frame, None), shelf).make(own, stop);
    }
    // The first field is a picture by itself, and the second one may be made from it.
    let half = Shape {
        high: shape.high / 2,
        band: shape.band - 1,
        ..shape
    };
    let fields = Arc::clone(&own.fields);
    let half = Frame::new(half, 0, 0, &fields);
    let field = first.picture.front.first;
    let first = To {
        frame: &half,
        notes: Some(frame),
        first: None,
    };
    let sound = Maker::new(plan, 0, first, &fields).make(own, stop);
    if !half.whole() {
        return false;
    }
    if plan.parts.len() > 1 {
        let maker = Maker::new(plan, 1, to(frame, Some((&half, field))), shelf);
        return maker.make(own, stop) && sound;
    }
    // (The other one never came: this one does for both.)
    for i in 0..shape.bands() {
        let mut band = shelf.take(shape);
        for field in 0..2 {
            weave(&mut band, shape, &half, i, field);
        }
        frame.give(i, band);
    }
    false
}
/// Puts the lines of a field in their places in band `i` of a frame.
fn weave(band: &mut Band<u8>, shape: Shape, from: &Frame<u8, Notes>, i: usize, field: usize) {
    for (c, plane) in band.iter_mut().enumerate() {
        let (stride, wide) = (shape.stride(c), shape.wide(c));
        let first = i << (shape.band(c) - 1);
        let lines = plane.chunks_exact_mut(stride).skip(field).step_by(2);
        for (out, y) in lines.zip(first..from.shape.high(c)) {
            out[..wide].copy_from_slice(from.line(c, y));
        }
    }
}

/// Where the lines go.
struct To<'a> {
    frame: &'a Frame<u8, Notes>,
    /// Where it is noted how far its macroblocks go.
    notes: Option<&'a Frame<u8, Notes>>,
    /// The field that came first, and which one it is, if this is the second one of a frame.
    first: Option<(&'a Frame<u8, Notes>, usize)>,
}
pub(super) struct Maker<'a> {
    pub plan: &'a Plan,
    pub part: &'a Part,
    pub picture: &'a Picture,
    pub references: &'a [Option<Reference>; 2],
    pub tables: &'static Tables,
    pub way: Way,
    to: To<'a>,
    shelf: &'a Shelf<u8>,
    pub now: Band<u8>,
    before: Band<u8>,
    /// Which band that is, and how many rows of macroblocks it has.
    band: usize,
    rows: usize,
    /// How far it is from one line of what is made to the next, and where the first one begins.
    pub strides: [usize; 3],
    first: [usize; 3],
    /// Columns and rows of macroblocks.
    pub blocks: [usize; 2],
    /// Which field it is, if it is one.
    pub field: Option<usize>,
    pub spot: Spot,
    /// The scale of the picture, and the other one some of its macroblocks have.
    scales: [Scale; 2],
    sizes: Sizes,
    left: Kin,
    corner: Kin,
    /// Nothing above the last row that was made belongs to it.
    alone: bool,
    /// Blocks go over into each other: all, or those of this macroblock.
    lapped: bool,
    /// What stands in for the first coefficient of neighbours that are not there.
    missing: Option<i16>,
    /// What is noted of the same row of the picture after it.
    pub after: &'a [super::Moved],
    /// (For what lies beyond the edges of another picture, or is made brighter or darker first.)
    pub beyond: Box<[[u8; 19 * 19]; 2]>,
    /// The macroblocks of this row, and those of the row above it.
    pub row: Vec<Square>,
    pub above: Vec<Square>,
    /// Where the bits of the last macroblock begin.
    #[cfg(test)]
    began: usize,
}
/// For streams that are drawn by lot: where the bits of each slice of the last picture end, or, if one has a
/// macroblock that cannot be, where that begins.
#[cfg(test)]
pub(super) type Ends = Vec<(usize, bool)>;
#[cfg(test)]
thread_local! {
    pub(super) static ENDS: std::cell::RefCell<Ends> = const { std::cell::RefCell::new(Vec::new()) };
    /// Blocks with numbers that no stream has cannot be either.
    pub(super) static STRICT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

impl<'a> Maker<'a> {
    fn new(plan: &'a Plan, part: usize, to: To<'a>, shelf: &'a Shelf<u8>) -> Self {
        let (references, part) = (&plan.references[part], &plan.parts[part]);
        let picture = &part.picture;
        let shape = to.frame.shape;
        let (apart, field) = match to.first {
            Some((_, first)) => (2, 1 - first),
            None => (1, 0),
        };
        let lines = picture.front.lines;
        let tables: &'static Tables = &TABLES;
        let scale = Scale::new(picture, picture.q, true);
        let other = match picture.steps {
            Steps::Edges(_, q) | Steps::Two(q) => Scale::new(picture, q, false),
            _ => scale,
        };
        let own = matches!(picture.kind, Kind::Own | Kind::Alone);
        // (Overlap brings 128 with it, and so do the advanced profile and pictures made from others; what
        // came before them had it in the first coefficients.)
        let missing = (own && !plan.advanced).then(|| {
            let step = scale.first_step();
            match picture.lap {
                Lapped::None => (1024 + step / 2) / step,
                _ => 0,
            }
        });
        Self {
            plan,
            part,
            picture,
            references,
            tables,
            way: Way::new(picture, tables, plan.advanced),
            now: Band::default(),
            before: Band::default(),
            band: 0,
            rows: (if lines == Lines::Fields { 2 } else { 4 }),
            strides: [0, 1, 2].map(|c| shape.stride(c) * apart),
            first: [0, 1, 2].map(|c| shape.stride(c) * if apart > 1 { field } else { 0 }),
            blocks: picture.blocks,
            field: (lines == Lines::Fields).then_some(match to.first {
                Some(_) => field,
                None => picture.front.first,
            }),
            spot: Spot::default(),
            scales: [scale, other],
            sizes: Sizes::default(),
            left: Kin::none(scale),
            corner: Kin::none(scale),
            alone: true,
            lapped: picture.lap == Lapped::All,
            missing,
            after: &[],
            beyond: Box::new([[0; 19 * 19]; 2]),
            row: Vec::new(),
            above: Vec::new(),
            #[cfg(test)]
            began: 0,
            to,
            shelf,
        }
    }
    fn make(mut self, own: &mut Own, stop: &AtomicBool) -> bool {
        let [columns, rows] = self.blocks;
        let kind = self.picture.kind;
        for (row, squares) in [&mut self.row, &mut self.above]
            .into_iter()
            .zip(&mut own.rows)
        {
            *row = std::mem::take(squares);
            row.clear();
            row.resize(columns, Square::default());
        }
        if !matches!(kind, Kind::After | Kind::Between) {
            // (Nothing moved: that need not wait.)
            for row in 0..rows {
                self.note(row, Vec::new());
            }
        }
        if self.picture.lap != Lapped::None {
            own.lap.begin(columns);
        }
        self.now = self.shelf.take(self.to.frame.shape);
        // The first row that is not made yet.
        let mut next = 0;
        let mut sound = kind == Kind::Same || !self.part.slices.is_empty();
        for (i, (from, place, at)) in self.part.slices.iter().enumerate() {
            if *from < next || *from >= rows {
                sound = false;
                continue;
            }
            while next < *from {
                sound = false;
                self.begin(next, own);
                self.lost(0);
                self.over(next, next == 0, false, own);
                next += 1;
            }
            let end = match self.part.slices.get(i + 1) {
                Some((next, ..)) if (*from + 1..rows).contains(next) => *next,
                _ => rows,
            };
            let data = &self.part.data[place.clone()];
            let mut bits = Bits::new(data.get(at / 8..).unwrap_or(&[]));
            bits.read(*at as u32 % 8);
            self.sizes = Sizes::default();
            own.below.clear();
            own.below.resize(columns, Kin::none(self.scales[0]));
            let mut done = Ok(());
            while next < end {
                if stop.load(Ordering::Relaxed) {
                    return false;
                }
                self.begin(next, own);
                let cut = next == *from;
                if done.is_ok() {
                    done = self.read_row(&mut bits, cut, own);
                }
                if done.is_err() {
                    sound = false;
                    self.lost(self.spot.column);
                }
                self.over(next, cut, next + 1 == end, own);
                next += 1;
                if done.is_ok() && self.plan.marked && next < end {
                    #[cfg(test)]
                    let _ = self.began = bits.place();
                    done = marker(&mut bits);
                }
            }
            #[cfg(test)]
            ENDS.with_borrow_mut(|ends| {
                let place = if done.is_ok() {
                    bits.place()
                } else {
                    self.began
                };
                ends.push((at / 8 * 8 + place, done.is_ok()));
            });
        }
        while next < rows {
            sound &= kind == Kind::Same;
            self.begin(next, own);
            self.lost(0);
            self.over(next, next == 0, false, own);
            next += 1;
        }
        self.last(own);
        own.rows = [
            std::mem::take(&mut self.row),
            std::mem::take(&mut self.above),
        ];
        sound
    }
    fn note(&self, row: usize, notes: Notes) {
        if let Some(frame) = self.to.notes {
            // (Of a frame with two fields first those of the upper one.)
            frame.give_note(self.field.unwrap_or(0) * self.blocks[1] + row, notes);
        }
    }

    /// A row of macroblocks begins.
    fn begin(&mut self, row: usize, _own: &mut Own) {
        if row > 0 && row % self.rows == 0 {
            let next = self.shelf.take(self.to.frame.shape);
            self.before = std::mem::replace(&mut self.now, next);
        }
        std::mem::swap(&mut self.row, &mut self.above);
        self.go_to(row, 0);
        self.left.own = 0;
        self.left.some = 0;
        self.corner.own = 0;
        self.corner.some = 0;
        self.after = &[];
        if self.picture.kind == Kind::Between {
            if let Some(after) = &self.references[1] {
                self.after = after.notes(row, self.field, self.picture.front.lines);
            }
        }
    }
    #[inline(always)]
    fn go_to(&mut self, row: usize, column: usize) {
        self.spot = Spot {
            at: row * self.blocks[0] + column,
            row,
            column,
            first: std::array::from_fn(|c| {
                let size = if c == 0 { 16 } else { 8 };
                self.first[c] + row % self.rows * size * self.strides[c] + column * size
            }),
        };
    }
    /// On to the next macroblock of the row.
    #[inline(always)]
    fn go_on(&mut self) {
        self.spot.at += 1;
        self.spot.column += 1;
        self.spot.first[0] += 16;
        self.spot.first[1] += 8;
        self.spot.first[2] += 8;
    }
    /// Reads and makes a row of macroblocks. `cut`: nothing above it belongs to it.
    fn read_row(&mut self, bits: &mut Bits, cut: bool, own: &mut Own) -> Done {
        let (picture, lines) = (self.picture, self.picture.front.lines);
        while self.spot.column < self.blocks[0] {
            #[cfg(test)]
            let _ = self.began = bits.place();
            let told = match (picture.kind, lines) {
                (Kind::Own | Kind::Alone, _) => self.told_own(bits, own)?,
                (Kind::After, Lines::All) => self.told_after(bits, cut, own)?,
                (Kind::Between, Lines::All) => self.told_between(bits, cut)?,
                (_, Lines::Woven) => self.told_woven(bits, cut)?,
                (_, Lines::Fields) => self.told_field(bits, cut)?,
                (Kind::Same, _) => return Err(Damaged),
            };
            self.made(bits, &told, own)?;
            if bits.lost() {
                return Err(Damaged);
            }
            self.go_on();
        }
        Ok(())
    }
    /// What nobody can read of a row, from a column on, comes from where it was in the picture before, or is
    /// grey.
    #[cold]
    fn lost(&mut self, from: usize) {
        self.go_to(self.spot.row, from);
        while self.spot.column < self.blocks[0] {
            self.row[self.spot.column] = Square::default();
            if !self.same_place() {
                for (c, size) in [16, 8, 8].into_iter().enumerate() {
                    let lines = self.now[c][self.spot.first[c]..].chunks_mut(self.strides[c]);
                    for line in lines.take(size) {
                        line[..size].fill(128);
                    }
                }
            }
            self.go_on();
        }
    }
    /// A row is made: what waited for it is done now. `end`: nothing below it belongs to it.
    fn over(&mut self, row: usize, cut: bool, end: bool, own: &mut Own) {
        let (picture, lines) = (self.picture, self.picture.front.lines);
        let at = (row % self.rows) as isize;
        if picture.kind == Kind::After {
            self.note(row, self.noted());
        }
        let edges = self.edges();
        let bands = (&mut self.now, &mut self.before);
        let mut planes = sides(bands, self.first, self.strides);
        if picture.lap != Lapped::None {
            own.lap.over(&mut planes, at, lines != Lines::Woven);
            own.lap.next(end);
        }
        if self.plan.entry.smooth && picture.kind != Kind::Same && row > 0 {
            let smooth = Smooth {
                edges,
                q: picture.q,
                row: &self.above,
                below: (!cut).then_some(&self.row[..]),
                first: self.alone,
            };
            smooth.row(&mut planes, at - 1, &mut own.kept);
        }
        self.alone = cut;
        if at == 0 && row > 0 {
            self.give(row / self.rows - 1);
        }
    }
    fn edges(&self) -> Edges {
        match (self.picture.front.lines, self.picture.kind) {
            (Lines::Woven, _) => Edges::Woven,
            (_, Kind::After) => Edges::Unlike,
            (Lines::Fields, Kind::Between) => Edges::Inner,
            _ => Edges::All,
        }
    }
    /// Hands over the band before the one at hand.
    fn give(&mut self, i: usize) {
        let mut band = std::mem::take(&mut self.before);
        if let Some((first, field)) = self.to.first {
            weave(&mut band, self.to.frame.shape, first, i, field);
        }
        self.to.frame.give(i, band);
    }
    /// All rows are made.
    fn last(&mut self, own: &mut Own) {
        let rows = self.blocks[1];
        if self.plan.entry.smooth && self.picture.kind != Kind::Same && rows > 0 {
            let edges = self.edges();
            let bands = (&mut self.now, &mut self.before);
            let mut planes = sides(bands, self.first, self.strides);
            let smooth = Smooth {
                edges,
                q: self.picture.q,
                row: &self.row,
                below: None,
                first: self.alone,
            };
            let y = ((rows - 1) % self.rows) as isize;
            smooth.row(&mut planes, y, &mut own.kept);
        }
        self.before = std::mem::take(&mut self.now);
        self.give(rows.div_ceil(self.rows).max(1) - 1);
        self.band = rows;
    }

    /// The first field of the frame at hand, if this is the second one.
    pub fn first_field(&self) -> Option<&'a Frame<u8, Notes>> {
        self.to.first.map(|(first, _)| first)
    }
    /// Whether any of these blocks, which need no other picture, has a neighbour above it or beside it that
    /// needs none either.
    pub fn has_neighbours(&self, these: u8, own: &Own) -> bool {
        let (above, left) = (own.below[self.spot.column].own, self.left.own);
        let near = [
            above | left,
            above >> 1 | these,
            these | left >> 1,
            these >> 1 | these >> 2,
            (above | left) >> 2,
            (above | left) >> 3,
        ];
        near.iter()
            .zip(0..)
            .any(|(near, i)| near & these >> i & 1 > 0)
    }
    /// The scale of the macroblock at hand, said here if it may be another one than that of the picture.
    pub fn scale(&self, bits: &mut Bits) -> Done<Scale> {
        let [usual, other] = self.scales;
        Ok(match self.picture.steps {
            Steps::One => usual,
            Steps::Edges(these, _) => {
                let Spot { row, column, .. } = self.spot;
                let [columns, rows] = self.blocks;
                let at = [
                    column == 0,
                    row == 0,
                    column + 1 == columns,
                    row + 1 == rows,
                ];
                match these.iter().zip(at).any(|(this, at)| *this && at) {
                    true => other,
                    false => usual,
                }
            }
            Steps::Two(_) => self.scales[usize::from(bits.flag())],
            Steps::Many => {
                let q = match bits.read(3) as u8 {
                    7 => bits.read(5) as u8,
                    more => self.picture.q + more,
                };
                if !(1..=31).contains(&q) {
                    return Err(Damaged);
                }
                Scale::new(self.picture, q, false)
            }
        })
    }
    /// The scale of the picture itself.
    pub fn usual(&self) -> Scale {
        self.scales[0]
    }

    /// A macroblock of a picture that needs no others.
    fn told_own(&mut self, bits: &mut Bits, own: &Own) -> Done<Told> {
        let (picture, at) = (self.picture, self.spot.at);
        let split = picture.fields.of(at, bits);
        bits.fill();
        let coded = self.tables.blocks_of_own.read(bits)? as u8;
        // Which blocks of luma have more than one coefficient differs from what is known of their neighbours.
        let above = &own.below[self.spot.column];
        let near = |some: u8, i: u8| some >> i & 1;
        let (left, corner) = (self.left.some, self.corner.some);
        let foreseen = |left: u8, corner: u8, above: u8| match corner == above {
            true => left,
            false => above,
        };
        let one = foreseen(near(left, 1), near(corner, 3), near(above.some, 2)) ^ (coded >> 5 & 1);
        let two = foreseen(one, near(above.some, 2), near(above.some, 3)) ^ (coded >> 4 & 1);
        let three = foreseen(near(left, 3), near(left, 1), one) ^ (coded >> 3 & 1);
        let four = foreseen(three, one, two) ^ (coded >> 2 & 1);
        let these = one | two << 1 | three << 2 | four << 3;
        let these = these | (coded >> 1 & 1) << 4 | (coded & 1) << 5;
        let foreseen = picture.foreseen.of(at, bits);
        if let Lapped::Some(plane) = &picture.lap {
            self.lapped = plane.of(at, bits);
        }
        let scale = self.scale(bits)?;
        self.row[self.spot.column] = Square {
            seen: Seen {
                own: 63,
                split,
                ..Seen::default()
            },
            ..Square::default()
        };
        Ok(Told {
            own: 63,
            these,
            scale,
            foreseen,
            shape: None,
            split,
        })
    }

    /// Reads the blocks of a macroblock and makes them: those that come from other pictures are there already
    /// but for their coefficients.
    #[inline(always)]
    fn made(&mut self, bits: &mut Bits, told: &Told, own: &mut Own) -> Done {
        let column = self.spot.column;
        if told.own == 0 {
            // (What it leaves for those that need no other picture: nothing.)
            let above = &mut own.below[column];
            if (above.own | self.corner.own) > 0 {
                self.corner = *above;
                above.own = 0;
            }
            self.left.own = 0;
            if told.these == 0 {
                return Ok(());
            }
            let mut first = true;
            for i in 0..6 {
                if told.these >> i & 1 > 0 {
                    self.block(bits, told, i, first)?;
                    first = false;
                }
            }
            return Ok(());
        }
        self.made_alone(bits, told, own)
    }
    /// One that has coefficients, and is taken from another picture.
    #[inline(always)]
    fn block(&mut self, bits: &mut Bits, told: &Told, i: usize, first: bool) -> Done {
        let mut block: Block = [0; 64];
        let sizes = &mut self.sizes;
        let made = self
            .way
            .other(bits, &told.scale, sizes, told.shape, first, &mut block);
        let (parts, some, reach) = made?;
        let seen = &mut self.row[self.spot.column].seen;
        (seen.parts[i], seen.some[i]) = (parts, some);
        #[cfg(test)]
        if STRICT.get() && !transform::fits(&block, parts) {
            return Err(Damaged);
        }
        let (c, at, step) = self.place(i, told.split);
        let lines = transformed(&block, parts, reach);
        transform::add(lines, &mut self.now[c][at..], self.strides[c] * step);
        Ok(())
    }
    /// Where a block lies: its plane, its first sample, and how many lines apart its lines are.
    #[inline(always)]
    fn place(&self, i: usize, split: bool) -> (usize, usize, usize) {
        let c = i.saturating_sub(3).min(2);
        let (first, stride) = (self.spot.first[c], self.strides[c]);
        match (i, split) {
            (0..4, true) => (0, first + i / 2 * stride + i % 2 * 8, 2),
            (0..4, false) => (0, first + i / 2 * 8 * stride + i % 2 * 8, 1),
            _ => (c, first, 1),
        }
    }
    /// A macroblock some of whose blocks need no other picture.
    #[inline(never)]
    fn made_alone(&mut self, bits: &mut Bits, told: &Told, own: &mut Own) -> Done {
        let Spot { row: _, column, .. } = self.spot;
        let above = own.below[column];
        let scale = told.scale;
        let mut made = [[NO_EDGE; 2]; 6];
        let is_own = |i: usize| told.own >> i & 1 > 0;
        let alone = matches!(self.picture.kind, Kind::Own | Kind::Alone);
        let mut first = true;
        for i in 0..6 {
            if !is_own(i) {
                if told.these >> i & 1 > 0 {
                    self.block(bits, told, i, first)?;
                    first = false;
                }
                continue;
            }
            let inside = |i: usize, side: usize| is_own(i).then_some((&made[i][side], &scale));
            let inside_first = |i: usize| is_own(i).then_some(made[i][0].first);
            let left = &self.left;
            let near = Near {
                above: match i {
                    0 => above.edge(0),
                    1 => above.edge(1),
                    2 => inside(0, 0),
                    3 => inside(1, 0),
                    i => above.edge(i - 2),
                },
                left: match i {
                    0 => left.edge(0),
                    1 => inside(0, 1),
                    2 => left.edge(1),
                    3 => inside(2, 1),
                    i => left.edge(i - 2),
                },
                corner: match i {
                    0 => self.corner.first(1, &scale),
                    1 => above.first(0, &scale),
                    2 => left.first(0, &scale),
                    3 => inside_first(0),
                    i => self.corner.first(i - 2, &scale),
                },
                scale,
            };
            let how = OwnBlock {
                chroma: i > 3,
                some: told.these >> i & 1 > 0,
                foreseen: told.foreseen,
                scans: alone,
                missing: self.missing,
            };
            let mut block: Block = [0; 64];
            let sizes = (&scale, &mut self.sizes);
            let reach;
            (made[i], reach) = self.way.own(bits, sizes, how, &near, &mut block)?;
            #[cfg(test)]
            if STRICT.get() && !transform::fits(&block, Default::default()) {
                return Err(Damaged);
            }
            let lines = transformed(&block, Default::default(), reach);
            self.put(i, lines, told.split, &mut own.lap);
        }
        let of = |these: [usize; 4], side: usize| Kin {
            own: (0..4).map(|k| u8::from(is_own(these[k])) << k).sum(),
            some: told.these & 15,
            scale,
            edges: these.map(|i| made[i][side]),
        };
        self.corner = above;
        own.below[column] = of([2, 3, 4, 5], 0);
        self.left = of([1, 3, 4, 5], 1);
        Ok(())
    }
    /// Writes a block that needs no other picture, or has it wait for its neighbours.
    #[inline(always)]
    fn put(&mut self, i: usize, lines: [I16x8; 8], split: bool, lap: &mut Lap) {
        let (c, at, step) = self.place(i, split);
        if self.lapped {
            let place = match (i, split) {
                (0..4, true) => [i % 2 * 8, i / 2],
                (0..4, false) => [i % 2 * 8, i / 2 * 8],
                _ => [0; 2],
            };
            let size = if c == 0 { 16 } else { 8 };
            let place = [place[0] + self.spot.column * size, place[1]];
            lap.put(c, place, step, lines);
            return;
        }
        // (Those with a number that stands in for what is not there have it already.)
        let more = if self.missing.is_some() { 0 } else { 128 };
        transform::put(lines, more, &mut self.now[c][at..], self.strides[c] * step);
    }
}
/// The lines of each plane that are at hand, and those before them.
fn sides<'b>(
    (now, before): (&'b mut Band<u8>, &'b mut Band<u8>),
    first: [usize; 3],
    strides: [usize; 3],
) -> [Sides<'b>; 3] {
    let mut each = now
        .iter_mut()
        .zip(before)
        .zip(first.into_iter().zip(strides));
    std::array::from_fn(|_| {
        let ((now, before), (first, stride)) = each.next().expect("three planes");
        Sides {
            now,
            before,
            first,
            stride,
        }
    })
}
/// Between two rows of macroblocks, where the file has markers: whether one comes, which begins with the next
/// byte and brings something along that nobody needs (8.8).
fn marker(bits: &mut Bits) -> Done {
    if bits.flag() {
        return Ok(());
    }
    let left = (8 - bits.place() as u32 % 8) % 8;
    bits.read(left);
    let more = match bits.read(24) {
        0xAA => 5,
        0xAB => 11,
        _ => return Err(Damaged),
    };
    for _ in 0..more {
        bits.read(8);
    }
    Ok(())
}
