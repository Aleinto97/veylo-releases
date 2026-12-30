//! A picture under way: a row of macroblocks after the other is read and made, and four of them at a
//! time are handed over.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::super::bands::{Band, Frame, Shape, Shelf};
use super::super::codes::{Bits, Damaged, Done};
use super::super::cosine::Block;
use super::super::halves::{between, Blend};
use super::blocks::blocks;
use super::header::{Kind, Lines, Picture, Sequence, Weights};
use super::tables::*;
use super::Kept;

pub(super) fn shape_of(sequence: &Sequence) -> Shape {
    let [columns, rows] = sequence.blocks();
    Shape {
        wide: columns * 16,
        high: rows * 16,
        planes: 3,
        halved: sequence.halved,
        band: 6,
        room: 0,
    }
}

/// A frame as it came, or one of its fields.
pub(super) struct Part {
    pub picture: Picture,
    /// (Each field may bring its own.)
    pub weights: [Weights; 4],
    pub data: Vec<u8>,
    /// In which row of macroblocks each slice begins, and where in the data it is.
    pub slices: Vec<(usize, Range<usize>)>,
}
/// All that a picture is made from.
pub(super) struct Plan {
    pub sequence: Sequence,
    /// All of it, or a field after the other.
    pub parts: Vec<Part>,
    /// The one that is shown before it, and the one after it. (Where it needs none the first one stands in
    /// for what is lost of it.)
    pub references: [Option<Kept>; 2],
}

/// What one thread needs for a picture, kept for the next one.
#[derive(Default)]
pub(super) struct Own {
    blocks: [Block; 12],
    /// Fields, before both are one frame.
    fields: Arc<Shelf<u8>>,
}

/// Makes a picture. Says whether all of it could be made.
pub(super) fn make(
    frame: &Frame<u8, ()>,
    plan: &Plan,
    own: &mut Own,
    shelf: &Shelf<u8>,
    stop: &AtomicBool,
) -> bool {
    let Some(first) = plan.parts.first() else {
        return false;
    };
    let shape = frame.shape;
    let Lines::Field(field) = first.picture.lines else {
        return Maker::new(plan, first, frame, None, shelf).make(own, stop);
    };
    // The first field is a picture by itself, and the second one may be made from it.
    let half = Shape {
        high: shape.high / 2,
        band: shape.band - 1,
        ..shape
    };
    let fields = Arc::clone(&own.fields);
    let half = Frame::new(half, 0, 0, &fields);
    let sound = Maker::new(plan, first, &half, None, &fields).make(own, stop);
    if !half.whole() {
        return false;
    }
    let second = plan.parts.get(1);
    if let Some(second) = second.filter(|part| part.picture.lines == Lines::Field(1 - field)) {
        let maker = Maker::new(plan, second, frame, Some((&half, field)), shelf);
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
    sound
}
/// Puts the lines of a field in their places in band `i` of a frame.
fn weave(band: &mut Band<u8>, shape: Shape, from: &Frame<u8, ()>, i: usize, field: usize) {
    for (c, plane) in band.iter_mut().enumerate() {
        let (stride, wide) = (shape.stride(c), shape.wide(c));
        let first = i << (shape.band(c) - 1);
        let lines = plane.chunks_exact_mut(stride).skip(field).step_by(2);
        for (out, y) in lines.zip(first..shape.high(c) / 2) {
            out[..wide].copy_from_slice(from.line(c, y));
        }
    }
}

/// Where a macroblock is taken from.
#[derive(Clone, Copy)]
struct Taken {
    /// One before it, one after it, or both.
    sides: [bool; 2],
    how: How,
    /// How far, in halves of a sample: of the first and of the second motion, to either side.
    far: [[[i16; 2]; 2]; 2],
    /// From which field.
    field: [[u8; 2]; 2],
    /// By how much another motion is off, where there are two for one ([`How::Both`]).
    off: [i8; 2],
}
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// In one piece.
    Whole,
    /// Each of its fields by itself, or, in a picture that is a field, its upper and its lower half.
    Halves,
    /// From both fields of what is before it.
    Both,
}
/// What goes on from one macroblock of a slice to the next.
struct State {
    scale: u8,
    /// The first coefficients of the last blocks.
    before: [i32; 3],
    /// The last motions, first and second, to either side.
    motions: [[[i16; 2]; 2]; 2],
    /// Where the last macroblock was taken from.
    sides: [bool; 2],
}

struct Maker<'a> {
    plan: &'a Plan,
    part: &'a Part,
    /// Where the bands go.
    frame: &'a Frame<u8, ()>,
    /// The field that came first, and which one it is, if this is the second one of a frame.
    first: Option<(&'a Frame<u8, ()>, usize)>,
    shelf: &'a Shelf<u8>,
    now: Band<u8>,
    /// Which band that is.
    band: usize,
    /// How far it is from one line of what is made to the next, and how often each plane is halved.
    strides: [usize; 3],
    halved: [[u32; 2]; 3],
    spot: Spot,
    /// (For what lies beyond the edges of another picture.)
    beyond: Box<[u8; 17 * 17]>,
}
/// The macroblock at hand.
#[derive(Clone, Copy, Default)]
struct Spot {
    row: usize,
    column: usize,
    /// Its first sample in the band, in each plane.
    first: [usize; 3],
}
impl<'a> Maker<'a> {
    fn new(
        plan: &'a Plan,
        part: &'a Part,
        frame: &'a Frame<u8, ()>,
        first: Option<(&'a Frame<u8, ()>, usize)>,
        shelf: &'a Shelf<u8>,
    ) -> Self {
        let shape = frame.shape;
        let apart = if first.is_some() { 2 } else { 1 };
        Self {
            plan,
            part,
            frame,
            first,
            shelf,
            now: Band::default(),
            band: 0,
            strides: [0, 1, 2].map(|c| shape.stride(c) * apart),
            halved: [0, 1, 2].map(|c| shape.halved(c)),
            // (Before the first one: at the end of a row.)
            spot: Spot {
                column: shape.wide / 16,
                ..Spot::default()
            },
            beyond: Box::new([0; 17 * 17]),
        }
    }
    fn make(mut self, own: &mut Own, stop: &AtomicBool) -> bool {
        let [columns, rows] = self.blocks();
        self.now = self.shelf.take(self.frame.shape);
        // The first macroblock that is not made yet.
        let mut next = 0;
        let mut sound = true;
        for (row, place) in &self.part.slices {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            let bits = Bits::new(&self.part.data[place.clone()]);
            if self.slice(bits, *row, &mut next, own).is_err() {
                sound = false;
                own.blocks = Default::default();
            }
        }
        sound &= next == columns * rows;
        self.mend(next, columns * rows);
        while self.band < self.frame.shape.bands() {
            self.give();
        }
        sound
    }
    /// Columns and rows of macroblocks.
    fn blocks(&self) -> [usize; 2] {
        let shape = self.frame.shape;
        let rows = shape.high / 16;
        let rows = if self.first.is_some() { rows / 2 } else { rows };
        [shape.wide / 16, rows]
    }
    /// How many rows of macroblocks a band has.
    fn rows(&self) -> usize {
        match self.part.picture.lines {
            Lines::All => 4,
            Lines::Field(_) => 2,
        }
    }
    /// Hands over the band at hand, and begins the next one.
    fn give(&mut self) {
        let shape = self.frame.shape;
        let mut band = std::mem::take(&mut self.now);
        if let Some((first, field)) = self.first {
            weave(&mut band, shape, first, self.band, field);
        }
        self.frame.give(self.band, band);
        self.band += 1;
        if self.band < shape.bands() {
            self.now = self.shelf.take(shape);
        }
    }
    /// On to a macroblock. (They come one after the other.)
    #[inline(always)]
    fn go_to(&mut self, at: usize) {
        let columns = self.frame.shape.wide / 16;
        if at == self.spot.row * columns + self.spot.column + 1 && self.spot.column + 1 < columns {
            self.spot.column += 1;
            for (first, [across, _]) in self.spot.first.iter_mut().zip(self.halved) {
                *first += 16 >> across;
            }
        } else {
            self.jump_to(at / columns, at % columns);
        }
    }
    #[inline(never)]
    fn jump_to(&mut self, row: usize, column: usize) {
        while self.band < row / self.rows() {
            self.give();
        }
        // (Every other line belongs to the other field, which may be the first one.)
        let (lower, apart) = match (self.first, self.part.picture.lines) {
            (Some(_), Lines::Field(field)) => (field, 2),
            _ => (0, 1),
        };
        let shape = self.frame.shape;
        self.spot = Spot {
            row,
            column,
            first: std::array::from_fn(|c| {
                let [across, down] = self.halved[c];
                let line = row % self.rows() * (16 >> down) * apart + lower;
                line * shape.stride(c) + column * (16 >> across)
            }),
        };
    }

    /// What nobody can read comes from where it was in the picture before, or is grey.
    fn mend(&mut self, from: usize, to: usize) {
        for at in from..to {
            self.go_to(at);
            let taken = self.same_place([true, false]);
            if self.taken(&taken).is_err() {
                for c in 0..3 {
                    let (first, stride) = (self.spot.first[c], self.strides[c]);
                    let [across, down] = self.halved[c];
                    let lines = self.now[c][first..].chunks_mut(stride);
                    for line in lines.take(16 >> down) {
                        line[..16 >> across].fill(128);
                    }
                }
            }
        }
    }
    /// From the same place in other pictures, or in the same field of them.
    fn same_place(&self, sides: [bool; 2]) -> Taken {
        let field = match self.part.picture.lines {
            Lines::Field(field) => field as u8,
            Lines::All => 0,
        };
        Taken {
            sides,
            how: How::Whole,
            far: [[[0; 2]; 2]; 2],
            field: [[field; 2]; 2],
            off: [0; 2],
        }
    }

    /// `next`: the first macroblock that is not made yet, before the slice and after it.
    fn slice(&mut self, mut bits: Bits, row: usize, next: &mut usize, own: &mut Own) -> Done {
        let bits = &mut bits;
        let (plan, part) = (self.plan, self.part);
        let picture = &part.picture;
        let [columns, rows] = self.blocks();
        let row = match plan.sequence.size[1] > 2800 {
            true => row | (bits.read(3) as usize) << 7,
            false => row,
        };
        let mut state = State {
            scale: self.scale(bits.read(5))?,
            before: [128 << picture.finer; 3],
            motions: Default::default(),
            sides: [false; 2],
        };
        // (Nothing that matters here.)
        while bits.flag() {
            bits.read(8);
        }
        let mut at = row * columns + step(bits, plan.sequence.old)? - 1;
        if at < *next || at >= columns * rows {
            return Err(Damaged);
        }
        self.mend(*next, at);
        loop {
            if at >= columns * rows {
                return Err(Damaged);
            }
            *next = at;
            self.go_to(at);
            self.macroblock(bits, &mut state, own)?;
            *next = at + 1;
            bits.fill();
            if bits.peek(23) == 0 {
                return Ok(());
            }
            let step = step(bits, plan.sequence.old)?;
            if step > 1 {
                // Those that nothing is said of.
                let taken = self.unsaid(&mut state)?;
                for _ in 1..step {
                    at += 1;
                    if at >= columns * rows {
                        return Err(Damaged);
                    }
                    self.go_to(at);
                    self.taken(&taken)?;
                    *next = at + 1;
                }
            }
            at += 1;
        }
    }
    /// What a quantiser's number stands for.
    fn scale(&self, number: u32) -> Done<u8> {
        match (number, self.part.picture.scaled) {
            (0, _) => Err(Damaged),
            (n, true) => Ok(SCALE[n as usize & 31]),
            (n, false) => Ok(n as u8 * 2),
        }
    }
    /// Where macroblocks are taken from that nothing is said of (7.6.6).
    fn unsaid(&self, state: &mut State) -> Done<Taken> {
        state.before = [128 << self.part.picture.finer; 3];
        match self.part.picture.kind {
            Kind::After => {
                state.motions = Default::default();
                Ok(self.same_place([true, false]))
            }
            Kind::Between if state.sides != [false; 2] => {
                let mut taken = self.same_place(state.sides);
                let whole = self.part.picture.whole;
                for (side, far) in taken.far[0].iter_mut().enumerate() {
                    let last = state.motions[0][side];
                    *far = if whole[side] {
                        last.map(|v| v * 2)
                    } else {
                        last
                    };
                }
                Ok(taken)
            }
            _ => Err(Damaged),
        }
    }

    fn macroblock(&mut self, bits: &mut Bits, state: &mut State, own: &mut Own) -> Done {
        let (plan, picture) = (self.plan, &self.part.picture);
        let frame = picture.lines == Lines::All;
        bits.fill();
        let kind = match picture.kind {
            Kind::Own | Kind::Rough => 0,
            Kind::After => 1,
            Kind::Between => 2,
        };
        let kind = KIND[kind].read(bits)?;
        let has = |bit: u32| kind >> bit & 1 > 0;
        let (sides, pattern, alone) = ([has(1), has(2)], has(3), has(4));
        let moved = sides != [false; 2];
        let how = match moved && !(frame && picture.frames) {
            true => bits.take(2),
            // (In one piece.)
            false => 1 + u32::from(frame),
        };
        let how = match (how, frame) {
            (1, true) | (2, false) => How::Halves,
            (2, true) | (1, false) => How::Whole,
            (3, _) => How::Both,
            _ => return Err(Damaged),
        };
        let fields = frame && !picture.frames && (alone || pattern) && bits.take(1) > 0;
        if has(0) {
            state.scale = self.scale(bits.take(5))?;
        }
        let mut taken = Taken {
            how,
            ..self.same_place(sides)
        };
        for (side, moved) in sides.into_iter().enumerate() {
            if moved || side == 0 && alone && picture.spare_motions {
                self.motions(bits, state, &mut taken, side)?;
            }
        }
        if alone && picture.spare_motions {
            bits.read(1);
        }
        let mut these = 0;
        if alone {
            these = 0xFFF >> (12 - self.many());
            if !picture.spare_motions {
                state.motions = Default::default();
            }
        } else {
            state.before = [128 << picture.finer; 3];
            if !moved {
                if picture.kind != Kind::After {
                    return Err(Damaged);
                }
                // (From the same place in the picture before it.)
                state.motions = Default::default();
                taken = self.same_place([true, false]);
            }
        }
        if pattern {
            bits.fill();
            // (The first block has the highest bit.)
            let six = u32::from(PATTERN.read(bits)?);
            let more = self.many() - 6;
            let all = six << more | bits.take(more as u32);
            these = (all << (32 - self.many())).reverse_bits();
        }
        state.sides = taken.sides;
        if these > 0 {
            let of = (picture, &self.part.weights, plan.sequence.old);
            let before = &mut state.before;
            blocks(bits, of, these, alone, state.scale, before, &mut own.blocks)?;
        }
        if picture.kind == Kind::Rough {
            bits.read(1);
        }
        if !alone {
            self.taken(&taken)?;
        }
        while these > 0 {
            let i = these.trailing_zeros() as usize;
            these &= these - 1;
            self.block(&mut own.blocks[i % 12], i, fields, alone);
        }
        Ok(())
    }
    /// How many blocks a macroblock has.
    fn many(&self) -> usize {
        match self.plan.sequence.halved {
            [1, 1] => 6,
            [1, _] => 8,
            _ => 12,
        }
    }
    /// Puts block `i` to its place, or adds it to what is there.
    #[inline(always)]
    fn block(&mut self, block: &mut Block, i: usize, fields: bool, alone: bool) {
        let c = if i < 4 { 0 } else { 1 + i % 2 };
        let (x, y) = match i {
            0..4 => (i % 2, i / 2),
            // (Below each other first, and then beside each other.)
            _ => ((i - 4) / 4, (i - 4) / 2 % 2),
        };
        let (first, stride) = (self.spot.first[c], self.strides[c]);
        // (Chroma that has half as many lines is never apart by fields.)
        let fields = fields && self.halved[c][1] == 0;
        let (line, stride) = match fields {
            true => (y * stride, stride * 2),
            false => (y * 8 * stride, stride),
        };
        let out = &mut self.now[c][first + line + x * 8..];
        match alone {
            true => block.make::<false>(out, stride),
            false => block.make::<true>(out, stride),
        }
    }

    /// Reads the motions of a macroblock to one side (6.2.5.2 and 7.6.3).
    fn motions(&self, bits: &mut Bits, state: &mut State, taken: &mut Taken, side: usize) -> Done {
        let picture = &self.part.picture;
        let frame = picture.lines == Lines::All;
        // (Those of fields in a frame go half as far down.)
        let of_fields = frame && taken.how != How::Whole;
        let named = taken.how != How::Both && (of_fields || !frame);
        let many = if taken.how == How::Halves { 2 } else { 1 };
        for i in 0..many {
            if named {
                taken.field[i][side] = bits.read(1) as u8;
            }
            for axis in 0..2 {
                bits.fill();
                let last = &mut state.motions[i][side][axis];
                let down = of_fields && axis == 1;
                let was = if down { *last >> 1 } else { *last };
                let v = motion(bits, was, picture.reach[side][axis])?;
                *last = if down { v * 2 } else { v };
                taken.far[i][side][axis] = if picture.whole[side] { v * 2 } else { v };
                if taken.how == How::Both {
                    taken.off[axis] = match bits.take(1) {
                        0 => 0,
                        _ => 1 - 2 * bits.take(1) as i8,
                    };
                }
            }
        }
        if many == 1 {
            state.motions[1][side] = state.motions[0][side];
        }
        Ok(())
    }

    /// Writes what a macroblock is taken from to its place (7.6.4 to 7.6.7).
    fn taken(&mut self, taken: &Taken) -> Done {
        let (row, lines) = (self.spot.row, self.part.picture.lines);
        let mut second = false;
        for side in 0..2 {
            if !taken.sides[side] {
                continue;
            }
            let (far, field) = (&taken.far, &taken.field);
            let mut piece = |field, far, to, high| self.piece((side, field), far, to, high, second);
            match (lines, taken.how) {
                (Lines::All, How::Whole) => piece(None, far[0][side], (row * 16, 0, 1), 16)?,
                (Lines::All, How::Halves) => {
                    for i in 0..2 {
                        piece(
                            Some(field[i][side].into()),
                            far[i][side],
                            (row * 8, i, 2),
                            8,
                        )?;
                    }
                }
                (Lines::Field(_), How::Whole) => {
                    piece(
                        Some(field[0][side].into()),
                        far[0][side],
                        (row * 16, 0, 1),
                        16,
                    )?;
                }
                (Lines::Field(_), How::Halves) => {
                    for i in 0..2 {
                        let lines = (row * 16 + i * 8, i * 8, 1);
                        piece(Some(field[i][side].into()), far[i][side], lines, 8)?;
                    }
                }
                (_, How::Both) => self.both(taken, lines)?,
            }
            second = true;
        }
        Ok(())
    }
    /// Each field from both: from the one like it by the motion that is told, and from the other one by one
    /// worked out of it (7.6.3.6).
    fn both(&mut self, taken: &Taken, lines: Lines) -> Done {
        let row = self.spot.row;
        let far = taken.far[0][0].map(i32::from);
        for (second, other) in [(false, 0), (true, 1)] {
            for own in 0..2 {
                let (to, high, times) = match lines {
                    Lines::All => {
                        // (The other field is one half of a frame away, or three.)
                        let near = usize::from(!self.part.picture.upper_first);
                        ((row * 8, own, 2), 8, if own == near { 1 } else { 3 })
                    }
                    Lines::Field(field) if field == own => ((row * 16, 0, 1), 16, 1),
                    Lines::Field(_) => continue,
                };
                let far = match second {
                    false => far,
                    true => {
                        let half = |v: i32| (v * times + i32::from(v > 0)) >> 1;
                        let down = if own == 0 { -1 } else { 1 };
                        [
                            half(far[0]) + i32::from(taken.off[0]),
                            half(far[1]) + down + i32::from(taken.off[1]),
                        ]
                    }
                };
                self.piece(
                    (0, Some(own ^ other)),
                    far.map(|v| v as i16),
                    to,
                    high,
                    second,
                )?;
            }
        }
        Ok(())
    }
    /// A piece of a macroblock, all of its width. `from`: to which side, and from which field of what is
    /// there; `to`: its first line among those of what it is taken from, its first one in the macroblock,
    /// and how far it is from one to the next there.
    #[inline(always)]
    fn piece(
        &mut self,
        (side, field): (usize, Option<usize>),
        far: [i16; 2],
        (y, line, apart): (usize, usize, usize),
        high: usize,
        second: bool,
    ) -> Done {
        // (The second field of a frame is made from the first one, too.)
        let near = self
            .first
            .filter(|(_, first)| self.part.picture.kind == Kind::After && field == Some(*first));
        let (from, field) = match near {
            Some((first, _)) => (first, None),
            None => (
                &**self.plan.references[side].as_ref().ok_or(Damaged)?,
                field,
            ),
        };
        let Spot { column, first, .. } = self.spot;
        let far = far.map(i32::from);
        let blend = if second { Blend::Mean } else { Blend::Put };
        // (Both planes of chroma have the same places.)
        for these in [0..1, 1..3] {
            let [across, down] = self.halved[these.start];
            // (Toward zero.)
            let far = [far[0] / (1 << across), far[1] / (1 << down)];
            let place = (
                (column * (16 >> across)) as i32 + (far[0] >> 1),
                (y >> down) as i32 + (far[1] >> 1),
            );
            let part = far.map(|far| far & 1 > 0);
            let high = high >> down;
            let line = line >> if apart == 1 { down } else { 0 };
            let many = high + usize::from(part[1]);
            for c in these {
                let stride = self.strides[c];
                let out = (&mut self.now[c][first[c] + line * stride..], stride * apart);
                let own = &mut self.beyond[..];
                // (One sample more than needed, now and then: so there is one way less to go.)
                if across == 0 {
                    let from = from.of_field::<17>(field, c, place, many, own);
                    between::<16, 17>(from, part, out, high, blend);
                } else {
                    let from = from.of_field::<9>(field, c, place, many, own);
                    between::<8, 9>(from, part, out, high, blend);
                }
            }
        }
        Ok(())
    }
}
/// How far it is to the next macroblock that something is said of.
#[inline(always)]
fn step(bits: &mut Bits, old: bool) -> Done<usize> {
    let mut all = 0;
    loop {
        bits.fill();
        if old && bits.peek(11) == 15 {
            // (MPEG-1 may have these anywhere, for no other reason than to be longer.)
            bits.skip(11);
            continue;
        }
        match STEP.read(bits)? {
            // (More than 33, for which there is no code.)
            0 => all += 33,
            step => return Ok(all + usize::from(step)),
        }
        if bits.overrun() {
            return Err(Damaged);
        }
    }
}
/// A part of a motion, by what it is more than the last one (7.6.3.1).
#[inline(always)]
fn motion(bits: &mut Bits, last: i16, reach: u32) -> Done<i16> {
    if !(1..=9).contains(&reach) {
        return Err(Damaged);
    }
    let code = i32::from(MOTION.read(bits)?) - 16;
    let more = reach - 1;
    let v = match (code, more) {
        (0, _) | (_, 0) => code,
        _ => {
            let v = ((code.abs() - 1) << more) + bits.take(more) as i32 + 1;
            v * code.signum()
        }
    };
    // (Beyond its reach it comes back at the other end.)
    let (v, half) = (i32::from(last) + v, 16 << more);
    Ok((((v + half) & (2 * half - 1)) - half) as i16)
}
