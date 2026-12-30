//! A picture under way: macroblocks are read and made one after the other, and four rows of them at a time
//! are handed over.

use std::sync::atomic::{AtomicBool, Ordering};

use super::super::bands::{Band, Frame, Shape, Shelf};
use super::super::codes::{Bits, Damaged, Done};
use super::super::cosine::Block;
use super::super::halves::{between, Blend};
use super::blocks::{first, others, own as own_block, Edge, First, Near, Way, NO_EDGE};
use super::header::{name, trajectory, width, Habits, Kind, Layer, Picture};
use super::motion::{motion, Motions, Way as Go};
use super::quarter::quarters;
use super::tables::*;
use super::Kept;

pub(super) fn shape_of(layer: &Layer, habits: Habits) -> Shape {
    let whole = layer.blocks().map(|many| many * 16);
    // (What lies beyond the edge of a picture is the last sample of its last macroblock.)
    let [wide, high] = if habits.bare { layer.size } else { whole };
    Shape {
        wide,
        high,
        planes: 3,
        halved: [1; 2],
        band: 6,
        room: whole[0] - wide,
    }
}

/// All that a picture is made from.
pub(super) struct Plan {
    pub layer: Layer,
    pub picture: Picture,
    pub habits: Habits,
    pub data: Vec<u8>,
    /// The one that is shown before it, and the one after it. (Where it needs none the first one stands in
    /// for what is lost of it.)
    pub references: [Option<Kept>; 2],
    /// Of a picture between two others: how far it is from the first, and that one from the second; the
    /// same in fields, two to a picture.
    pub apart: [[i32; 2]; 2],
    /// The one after it is the one before it once more.
    pub same: bool,
}

/// What is noted of a macroblock for the pictures that lie between its own and the one before.
#[derive(Clone, Copy, Default)]
pub(super) struct Moved {
    /// Of its blocks, or of its two fields.
    motions: [[i16; 2]; 4],
    was: Was,
}
#[derive(Clone, Copy, Default, PartialEq)]
enum Was {
    /// It went in one piece, or not at all.
    #[default]
    Whole,
    Four,
    /// Each field by itself, and from which one.
    Fields([u8; 2]),
    /// Nothing was told of it: it is what was there before.
    Same,
}

/// Where a macroblock comes from.
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// It needs no other picture.
    Own,
    /// In one piece.
    Whole,
    /// Each of its four blocks by itself.
    Four,
    /// Each of its fields by itself.
    Fields,
    /// From where the picture as a whole went.
    Warped,
}
/// What the stream tells of a macroblock before its coefficients.
#[derive(Clone, Copy)]
struct Told {
    how: How,
    /// From the picture before it, from the one after it, or from both.
    sides: [bool; 2],
    /// Its motions to either side, in halves or in quarters of a sample: of its blocks, or of its fields.
    motions: [[[i16; 2]; 4]; 2],
    /// From which fields these are.
    from: [[u8; 2]; 2],
    /// A bit for each block that has coefficients, but for the first ones.
    these: u32,
    q: u8,
    /// First coefficients have the same codes as all the others.
    alike: bool,
    /// Those of the first row or column come from its neighbours.
    foreseen: bool,
    /// The lines of its luma are apart by fields.
    fields: bool,
    /// The differences of first coefficients, where they came before.
    firsts: Option<[i16; 6]>,
    /// Something is told of it at all; and a step to another quantiser.
    told: bool,
    requantised: bool,
}
impl Told {
    /// From the same place in the picture before it.
    const SAME: Self = Self {
        how: How::Whole,
        sides: [true, false],
        motions: [[[0; 2]; 4]; 2],
        from: [[0; 2]; 2],
        these: 0,
        q: 1,
        alike: false,
        foreseen: false,
        fields: false,
        firsts: None,
        told: false,
        requantised: false,
    };
    fn note(&self) -> Moved {
        Moved {
            motions: self.motions[0],
            was: match self.how {
                How::Four => Was::Four,
                How::Fields => Was::Fields(self.from[0]),
                How::Whole if !self.told => Was::Same,
                _ => Was::Whole,
            },
        }
    }
}

/// What a macroblock leaves for the one below it, or for the one beside it: the edges of two blocks of luma
/// and of both of chroma.
#[derive(Clone, Copy)]
struct Kin {
    /// It needed no other picture. (Else there is nothing.)
    own: bool,
    q: u8,
    edges: [Edge; 4],
}
const NO_KIN: Kin = Kin {
    own: false,
    q: 1,
    edges: [NO_EDGE; 4],
};
/// What one thread needs for a picture, kept for the next one.
#[derive(Default)]
pub(super) struct Own {
    blocks: [Block; 6],
    /// Of the row above, macroblock by macroblock.
    above: Vec<Kin>,
    motions: Motions,
    /// What was told of the macroblocks of a packet, where all of that comes first.
    told: Vec<Told>,
}

/// Makes a picture. Says whether all of it could be made.
pub(super) fn make(
    frame: &Frame<u8, Vec<Moved>>,
    plan: &Plan,
    own: &mut Own,
    shelf: &Shelf<u8>,
    stop: &AtomicBool,
) -> bool {
    let [columns, rows] = plan.layer.blocks();
    let shape = frame.shape;
    let mut maker = Maker {
        plan,
        frame,
        shelf,
        stop,
        now: shelf.take(shape),
        band: 0,
        strides: [0, 1, 2].map(|c| shape.stride(c)),
        blocks: [columns, rows],
        spot: Spot::default(),
        q: plan.picture.q,
        left: NO_KIN,
        corner: [1024; 3],
        last: [[[0; 2]; 2]; 2],
        after: &[],
        notes: Vec::new(),
        beyond: Box::new([0; 32 * 32]),
    };
    if plan.picture.kind == Kind::Own {
        // (Nothing moved: that need not wait.)
        for row in 0..rows {
            frame.give_note(row, Vec::new());
        }
    }
    maker.jump_to(0);
    maker.make(own)
}

struct Maker<'a> {
    plan: &'a Plan,
    frame: &'a Frame<u8, Vec<Moved>>,
    shelf: &'a Shelf<u8>,
    stop: &'a AtomicBool,
    now: Band<u8>,
    /// Which band that is.
    band: usize,
    /// How far it is from one line to the next.
    strides: [usize; 3],
    /// Columns and rows of macroblocks.
    blocks: [usize; 2],
    spot: Spot,
    /// The quantiser of the last macroblock.
    q: u8,
    /// What the last macroblock left, and the first coefficients of the one above it: of its last block of
    /// luma, and of chroma.
    left: Kin,
    corner: [i16; 3],
    /// The last motions to either side, of both fields, in a picture between two others.
    last: [[[i16; 2]; 2]; 2],
    /// What is noted of this row in the picture after it.
    after: &'a [Moved],
    /// What is noted of this row.
    notes: Vec<Moved>,
    /// (For what lies beyond the edges of another picture.)
    beyond: Box<[u8; 32 * 32]>,
}
/// The macroblock at hand.
#[derive(Clone, Copy, Default)]
struct Spot {
    at: usize,
    row: usize,
    column: usize,
    /// Its first sample in the band, in each plane.
    first: [usize; 3],
}
/// So many rows of macroblocks has a band.
const ROWS: usize = 4;

impl<'a> Maker<'a> {
    fn make(mut self, own: &mut Own) -> bool {
        let plan = self.plan;
        let all = self.blocks[0] * self.blocks[1];
        let at = plan.picture.at;
        // Where the packet at hand begins, and its bits.
        let mut from = at / 8;
        let mut bits = Bits::new(plan.data.get(from..).unwrap_or(&[]));
        bits.read(at as u32 % 8);
        // The first macroblock that is not made yet.
        let mut next = 0;
        let mut sound = true;
        loop {
            self.begin(own);
            let done = self.packet(&mut bits, &mut next, own);
            if self.stop.load(Ordering::Relaxed) {
                return false;
            }
            let mut place = match done {
                Ok(false) => break,
                // (After what fills the last byte.)
                Ok(true) => from + bits.place() / 8 + 1,
                Err(Damaged) => {
                    sound = false;
                    own.blocks = Default::default();
                    from + 1
                }
            };
            // The next packet that goes on from here, or from later on.
            let first = loop {
                let Some(at) = self.marker_from(place) else {
                    break all;
                };
                (from, place) = (at, at + 2);
                bits = Bits::new(&plan.data[at..]);
                match self.header(&mut bits) {
                    Ok(first) if (next..all).contains(&first) => break first,
                    _ => sound = false,
                }
            };
            if first > next && plan.picture.kind != Kind::Between {
                sound = false;
            }
            self.mend(&mut next, first);
            if first == all {
                break;
            }
        }
        sound &= next == all;
        self.mend(&mut next, all);
        while self.band < self.frame.shape.bands() {
            self.give();
        }
        sound
    }
    /// Hands over the band at hand, and begins the next one.
    fn give(&mut self) {
        let shape = self.frame.shape;
        self.frame.give(self.band, std::mem::take(&mut self.now));
        self.band += 1;
        if self.band < shape.bands() {
            self.now = self.shelf.take(shape);
        }
    }
    /// On to the next macroblock.
    #[inline(always)]
    fn go_on(&mut self) {
        let next = self.spot.column + 1;
        if next < self.blocks[0] {
            self.spot.column = next;
            self.spot.at += 1;
            self.spot.first[0] += 16;
            self.spot.first[1] += 8;
            self.spot.first[2] += 8;
        } else {
            self.jump_to(self.spot.at + 1);
        }
    }
    /// To the first one of a row, or anywhere.
    #[inline(never)]
    fn jump_to(&mut self, at: usize) {
        let (row, column) = (at / self.blocks[0], at % self.blocks[0]);
        if row >= self.blocks[1] {
            return;
        }
        while self.band < row / ROWS {
            self.give();
        }
        self.spot = Spot {
            at,
            row,
            column,
            first: [16, 8, 8].map(|size| row % ROWS * size),
        };
        for ((first, stride), size) in self.spot.first.iter_mut().zip(self.strides).zip([16, 8, 8])
        {
            *first = *first * stride + column * size;
        }
        // Nothing is foreseen from the end of the row above.
        self.apart();
        if let (Kind::Between, Some(after)) = (self.plan.picture.kind, &self.plan.references[1]) {
            self.after = after.note(row);
        }
    }
    /// What comes now has no neighbour on the left.
    fn apart(&mut self) {
        self.left = NO_KIN;
        self.corner = [1024; 3];
        self.last = Default::default();
    }
    /// Nor any above: a packet begins.
    fn begin(&mut self, own: &mut Own) {
        self.apart();
        own.above.clear();
        own.above.resize(self.blocks[0], NO_KIN);
        own.motions.begin(self.blocks[0], self.spot.column);
    }
    /// The macroblock at hand is made.
    #[inline(always)]
    fn done(&mut self, next: &mut usize, note: Moved) {
        if self.plan.picture.kind != Kind::Between {
            self.notes.push(note);
            if self.notes.len() == self.blocks[0] {
                let next = Vec::with_capacity(self.blocks[0]);
                let notes = std::mem::replace(&mut self.notes, next);
                self.frame.give_note(self.spot.row, notes);
            }
        }
        *next += 1;
        self.go_on();
    }
    /// What nobody can read comes from where it was in the picture before, or is grey.
    fn mend(&mut self, next: &mut usize, to: usize) {
        let before = self.plan.references[0].is_some();
        let same = Told {
            sides: [before, !before],
            ..Told::SAME
        };
        while *next < to {
            if self.taken(&same).is_err() {
                for (c, size) in [16, 8, 8].into_iter().enumerate() {
                    let lines = self.now[c][self.spot.first[c]..].chunks_mut(self.strides[c]);
                    for line in lines.take(size) {
                        line[..size].fill(128);
                    }
                }
            }
            self.done(next, Moved::default());
        }
    }

    /// How many bits the marker has that begins a packet: zeros, and a one.
    fn marker(&self) -> u32 {
        let picture = &self.plan.picture;
        match picture.kind {
            Kind::Own => 17,
            Kind::After | Kind::Warped => 16 + picture.reach[0],
            Kind::Between => 16 + picture.reach[0].max(picture.reach[1]).max(2),
        }
    }
    /// Whether one comes next.
    #[inline(always)]
    fn marker_next(&self, bits: &mut Bits) -> bool {
        if !self.plan.layer.packets {
            return false;
        }
        bits.fill();
        // (The byte before it ends with a zero and ones behind it, or is a whole one of these.)
        let fill = 8 - bits.place() as u32 % 8;
        let long = self.marker();
        bits.peek(fill + long) == ((1 << (fill - 1)) - 1) << long | 1
    }
    /// Where the next one is, from byte `from` on.
    fn marker_from(&self, from: usize) -> Option<usize> {
        let part = 24 - self.marker();
        let data = self.plan.data.get(from..)?;
        let mut places = data.windows(3);
        let found = places.position(|v| v[0] == 0 && v[1] == 0 && v[2] >> part == 1);
        found
            .filter(|_| self.plan.layer.packets)
            .map(|at| from + at)
    }
    /// What a packet says before its macroblocks: which one is the first.
    fn header(&mut self, bits: &mut Bits) -> Done<usize> {
        let (layer, picture) = (&self.plan.layer, &self.plan.picture);
        bits.read(self.marker());
        let first = bits.read(width((self.blocks[0] * self.blocks[1]) as u32)) as usize;
        let q = bits.read(5) as u8;
        if bits.flag() {
            // What the picture itself said, once more, should that be lost.
            while bits.flag() {
                if bits.lost() {
                    return Err(Damaged);
                }
            }
            bits.read(1 + width(layer.ticks) + 1);
            bits.read(2 + 3);
            if let (Kind::Warped, Some((points, _))) = (picture.kind, layer.warped) {
                for _ in 0..points {
                    trajectory(bits, self.plan.habits.early)?;
                }
            }
            bits.read(match picture.kind {
                Kind::Own => 0,
                Kind::After | Kind::Warped => 3,
                Kind::Between => 6,
            });
        }
        if layer.named {
            name(bits, layer);
        }
        if q > 0 {
            self.q = q;
        }
        match bits.lost() {
            true => Err(Damaged),
            false => Ok(first),
        }
    }

    /// Reads and makes the macroblocks of a packet from `next` on. Says whether there is another one.
    fn packet(&mut self, bits: &mut Bits, next: &mut usize, own: &mut Own) -> Done<bool> {
        let kind = self.plan.picture.kind;
        if self.plan.layer.apart && kind != Kind::Between {
            return self.packet_apart(bits, next, own);
        }
        let all = self.blocks[0] * self.blocks[1];
        while *next < all {
            if self.spot.column == 0 && self.stop.load(Ordering::Relaxed) {
                return Err(Damaged);
            }
            let told = match kind {
                Kind::Own => self.told_own(bits)?,
                Kind::After | Kind::Warped => self.told_after(bits, own)?,
                Kind::Between => Some(self.told_between(bits)?),
            };
            match told {
                Some((told, note)) => {
                    self.made(bits, &told, own)?;
                    if bits.lost() {
                        return Err(Damaged);
                    }
                    self.done(next, note);
                }
                // (It was nothing but to fill.)
                None if bits.lost() => return Err(Damaged),
                None => {}
            }
            if self.marker_next(bits) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// The same where the packet says first what its macroblocks are, and how they move, then which blocks
    /// they have, and then what these hold.
    fn packet_apart(&mut self, bits: &mut Bits, next: &mut usize, own: &mut Own) -> Done<bool> {
        let mut told = std::mem::take(&mut own.told);
        told.clear();
        let done = self.tell_apart(bits, *next, own, &mut told);
        if done.is_ok() {
            let mut sound = Ok(());
            for told in &mut told {
                if sound.is_err() {
                    // (What it is and where it came from is known all the same.)
                    told.these = 0;
                }
                if let Err(damaged) = self.made(bits, told, own) {
                    sound = Err(damaged);
                    own.blocks = Default::default();
                    told.these = 0;
                    self.made(bits, told, own)?;
                }
                if bits.lost() {
                    sound = Err(Damaged);
                }
                self.done(next, told.note());
            }
            own.told = told;
            sound?;
            return Ok(self.marker_next(bits));
        }
        own.told = told;
        done.map(|()| false)
    }
    fn tell_apart(
        &mut self,
        bits: &mut Bits,
        next: usize,
        own: &mut Own,
        told: &mut Vec<Told>,
    ) -> Done {
        let alone = self.plan.picture.kind == Kind::Own;
        let all = self.blocks[0] * self.blocks[1];
        let (marker, long) = match alone {
            true => (0b110_1011_0000_0000_0001, 19),
            false => (0b1_1111_0000_0000_0001, 17),
        };
        loop {
            bits.fill();
            if bits.peek(long) == marker {
                bits.skip(long);
                break;
            }
            if next + told.len() == all || bits.lost() {
                return Err(Damaged);
            }
            let one = match alone {
                true => self.kind_own(bits)?,
                false => self.kind_after(bits, next + told.len())?,
            };
            let Some(mut one) = one else {
                continue;
            };
            if alone {
                if one.requantised {
                    self.requantise(bits);
                }
                one.q = self.q;
                self.firsts(bits, &mut one)?;
            } else {
                one.motions[0] = own
                    .motions
                    .read(bits, one.way(), self.plan.picture.reach[0])?;
            }
            told.push(one);
        }
        for one in told.iter_mut().filter(|one| one.told) {
            bits.fill();
            let own = one.how == How::Own;
            one.foreseen = own && bits.take(1) > 0;
            let luma = PATTERN.read(bits)?;
            one.these |= pattern(if own { luma } else { 15 - luma }, 0);
            if !alone {
                one.alike = self.q >= self.plan.picture.alike;
                if one.requantised {
                    self.requantise(bits);
                }
                one.q = self.q;
                if own {
                    self.firsts(bits, one)?;
                }
            }
            if bits.lost() {
                return Err(Damaged);
            }
        }
        Ok(())
    }
}

/// Which blocks are something, a bit for each, the lowest one for the first: in the stream it is the other
/// way round.
#[inline(always)]
fn pattern(luma: u8, chroma: u8) -> u32 {
    (u32::from(luma << 2 | chroma) << 26).reverse_bits()
}
impl Told {
    /// How its motions are told.
    fn way(&self) -> Go {
        match self.how {
            How::Whole if self.told => Go::Whole,
            How::Four => Go::Four,
            How::Fields => Go::Fields,
            // (It is known already, or there is none.)
            _ => Go::Known(self.motions[0][0]),
        }
    }
}

/// What the stream says of macroblocks.
impl Maker<'_> {
    /// A step to another quantiser.
    #[inline(always)]
    fn requantise(&mut self, bits: &mut Bits) {
        bits.fill();
        let step = [-1, -2, 1, 2][bits.take(2) as usize];
        self.q = (self.q as i8 + step).clamp(1, 31) as u8;
    }
    /// The first coefficients, where they have codes of their own.
    fn firsts(&mut self, bits: &mut Bits, told: &mut Told) -> Done {
        if !told.alike {
            let mut all = [0; 6];
            for (i, one) in all.iter_mut().enumerate() {
                *one = first(bits, i < 4)?;
            }
            told.firsts = Some(all);
        }
        Ok(())
    }
    /// What kind of macroblock comes next in a picture that needs no other one. (`None`: nothing, but to
    /// fill.)
    #[inline(always)]
    fn kind_own(&mut self, bits: &mut Bits) -> Done<Option<Told>> {
        bits.fill();
        let kind = KIND[0].read(bits)?;
        Ok((kind < 255).then(|| Told {
            how: How::Own,
            sides: [false; 2],
            told: true,
            these: pattern(0, kind % 4),
            alike: self.q >= self.plan.picture.alike,
            requantised: kind / 4 == 4,
            ..Told::SAME
        }))
    }
    /// The same in one that is made from another. `at`: which one it is.
    #[inline(always)]
    fn kind_after(&mut self, bits: &mut Bits, at: usize) -> Done<Option<Told>> {
        let picture = &self.plan.picture;
        bits.fill();
        let warped = picture.kind == Kind::Warped;
        let told = bits.take(1) == 0;
        let kind = match told {
            true => KIND[1].read(bits)?,
            false => 0,
        };
        if kind == 255 {
            return Ok(None);
        }
        let (kind, chroma) = (kind / 4, kind % 4);
        // (In one that moved as a whole, those that nothing is told of went with it.)
        let how = match kind {
            3.. => How::Own,
            2 => How::Four,
            _ if warped && (!told || bits.take(1) > 0) => How::Warped,
            _ => How::Whole,
        };
        let mut motions = [[[0; 2]; 4]; 2];
        if how == How::Warped {
            let place = [at % self.blocks[0], at / self.blocks[0]];
            let quarters = self.plan.layer.quarters;
            motions[0] = [picture.warp.motion(place, quarters, picture.reach[0]); 4];
        }
        Ok(Some(Told {
            how,
            sides: [how != How::Own, false],
            motions,
            told,
            these: pattern(0, chroma),
            alike: self.q >= picture.alike,
            requantised: kind % 3 == 1,
            ..Told::SAME
        }))
    }
    #[inline(always)]
    fn told_own(&mut self, bits: &mut Bits) -> Done<Option<(Told, Moved)>> {
        let Some(mut told) = self.kind_own(bits)? else {
            return Ok(None);
        };
        told.foreseen = bits.take(1) > 0;
        told.these |= pattern(PATTERN.read(bits)?, 0);
        if told.requantised {
            self.requantise(bits);
        }
        told.q = self.q;
        told.fields = self.plan.layer.interlaced && bits.read(1) > 0;
        Ok(Some((told, Moved::default())))
    }
    #[inline(always)]
    fn told_after(&mut self, bits: &mut Bits, own: &mut Own) -> Done<Option<(Told, Moved)>> {
        let Some(mut told) = self.kind_after(bits, self.spot.at)? else {
            return Ok(None);
        };
        if told.told {
            let alone = told.how == How::Own;
            bits.fill();
            told.foreseen = alone && bits.take(1) > 0;
            let luma = PATTERN.read(bits)?;
            told.these |= pattern(if alone { luma } else { 15 - luma }, 0);
            if told.requantised {
                self.requantise(bits);
            }
            told.q = self.q;
            if self.plan.layer.interlaced {
                bits.fill();
                told.fields = (alone || told.these > 0) && bits.take(1) > 0;
                if told.how == How::Whole && bits.take(1) > 0 {
                    told.how = How::Fields;
                    told.from[0] = [bits.take(1) as u8, bits.take(1) as u8];
                }
            }
        }
        let reach = self.plan.picture.reach[0];
        told.motions[0] = own.motions.read(bits, told.way(), reach)?;
        Ok(Some((told, told.note())))
    }
    /// The same in a picture between two others (6.2.6 and 7.6.9).
    #[inline(always)]
    fn told_between(&mut self, bits: &mut Bits) -> Done<(Told, Moved)> {
        let (plan, picture) = (self.plan, &self.plan.picture);
        let note = Moved::default();
        let after = self.after.get(self.spot.column).copied();
        let after = after.unwrap_or_default();
        if after.was == Was::Same || plan.same {
            // Nothing is said of it here either.
            return Ok((Told::SAME, note));
        }
        bits.fill();
        if bits.take(1) > 0 {
            return Ok((self.halfway(after, [0; 2]), note));
        }
        let some = bits.take(1) == 0;
        let kind = (bits.peek(4) << 28).leading_zeros();
        if kind > 3 {
            return Err(Damaged);
        }
        bits.skip(kind + 1);
        let these = if some { bits.take(6) } else { 0 };
        let these = (these << 26).reverse_bits();
        let mut told = Told {
            sides: [kind != 2, kind != 3],
            told: true,
            these,
            ..Told::SAME
        };
        if kind > 0 && these > 0 && bits.take(1) > 0 {
            let step = if bits.take(1) > 0 { 2 } else { -2 };
            self.q = (self.q as i8 + step).clamp(1, 31) as u8;
        }
        told.q = self.q;
        if plan.layer.interlaced {
            told.fields = these > 0 && bits.take(1) > 0;
            if kind > 0 && bits.take(1) > 0 {
                told.how = How::Fields;
                for (from, side) in told.from.iter_mut().zip(told.sides) {
                    if side {
                        *from = [bits.take(1) as u8, bits.take(1) as u8];
                    }
                }
            }
        }
        if kind == 0 {
            // (Its motions are those of the one after it, and a little.)
            let more = [motion(bits, 0, 1)?, motion(bits, 0, 1)?];
            let half = self.halfway(after, more);
            return Ok((
                Told {
                    these,
                    q: told.q,
                    fields: told.fields,
                    ..half
                },
                note,
            ));
        }
        for side in 0..2 {
            if !told.sides[side] {
                continue;
            }
            let (last, reach) = (&mut self.last[side], picture.reach[side]);
            if told.how == How::Fields {
                for (field, last) in last.iter_mut().enumerate() {
                    let across = motion(bits, last[0], reach)?;
                    let down = motion(bits, last[1] / 2, reach)?;
                    *last = [across, down * 2];
                    told.motions[side][field] = [across, down];
                }
            } else {
                let one = [
                    motion(bits, last[0][0], reach)?,
                    motion(bits, last[0][1], reach)?,
                ];
                *last = [one; 2];
                told.motions[side] = [one; 4];
            }
        }
        Ok((told, note))
    }
    /// A macroblock on the way that the one in its place takes, `after` this picture, and `more` than that
    /// (7.6.9.5).
    #[inline(always)]
    fn halfway(&self, after: Moved, more: [i16; 2]) -> Told {
        let mut told = Told {
            sides: [true; 2],
            told: true,
            q: self.q,
            ..Told::SAME
        };
        let [frames, fields] = self.plan.apart;
        // Forward so much of the way as this picture is far from the first one, and backward the rest.
        let part = |motion: [i16; 2], [here, whole]: [i32; 2]| {
            let one = |axis: usize| {
                let (motion, more) = (i32::from(motion[axis]), i32::from(more[axis]));
                let forward = motion * here / whole + more;
                let backward = match more {
                    0 => motion * (here - whole) / whole,
                    _ => forward - motion,
                };
                [forward as i16, backward as i16]
            };
            let [across, down] = [one(0), one(1)];
            [[across[0], down[0]], [across[1], down[1]]]
        };
        if let Was::Fields(from) = after.was {
            told.how = How::Fields;
            told.from = [from, [0, 1]];
            for (i, from) in from.into_iter().enumerate() {
                // (One field more, or less, where they do not follow each other as frames do.)
                let turn = i as i32 - i32::from(from);
                let turn = if self.plan.picture.upper_first {
                    turn
                } else {
                    -turn
                };
                let both = part(after.motions[i], fields.map(|v| v + turn));
                (told.motions[0][i], told.motions[1][i]) = (both[0], both[1]);
            }
            return told;
        }
        let whole = after.was == Was::Whole;
        if !whole || self.plan.layer.quarters {
            told.how = How::Four;
        }
        if whole {
            told.motions = part(after.motions[0], frames).map(|motion| [motion; 4]);
        } else {
            for (i, motion) in after.motions.into_iter().enumerate() {
                let both = part(motion, frames);
                (told.motions[0][i], told.motions[1][i]) = (both[0], both[1]);
            }
        }
        told
    }
}

/// What macroblocks are made of.
impl Maker<'_> {
    /// Reads its blocks and makes it.
    #[inline(always)]
    fn made(&mut self, bits: &mut Bits, told: &Told, own: &mut Own) -> Done {
        let (plan, column) = (self.plan, self.spot.column);
        let way = Way {
            q: told.q,
            weights: plan.layer.weights.as_ref(),
            upright: plan.picture.upright,
            top: if plan.habits.no_top { 4095 } else { 2047 },
        };
        if told.how == How::Own {
            return self.made_alone(bits, told, way, own);
        }
        if told.these > 0 {
            others(bits, way, told.these, &mut own.blocks)?;
        }
        self.taken(told)?;
        let mut these = told.these;
        while these > 0 {
            let i = these.trailing_zeros() as usize;
            these &= these - 1;
            self.block::<true>(&mut own.blocks[i % 6], i, told.fields);
        }
        // What it leaves for those that need no other picture: nothing.
        if plan.picture.kind != Kind::Between {
            if let Some(above) = own.above.get_mut(column) {
                if above.own {
                    self.corner = above.corner();
                    *above = NO_KIN;
                } else {
                    self.corner = [1024; 3];
                }
            }
            self.left.own = false;
        }
        Ok(())
    }
    #[inline(never)]
    fn made_alone(&mut self, bits: &mut Bits, told: &Told, way: Way, own: &mut Own) -> Done {
        let Some(place) = own.above.get_mut(self.spot.column) else {
            return Err(Damaged);
        };
        let above = *place;
        let left = if self.left.own { self.left } else { NO_KIN };
        let mut made = [[NO_EDGE; 2]; 6];
        for i in 0..6 {
            // Those beside it and above it, and the one between them.
            let [one, two, three, four] = &left.edges;
            let (beside, inside) = match i {
                0 => (one, false),
                1 => (&made[0][1], true),
                2 => (two, false),
                3 => (&made[2][1], true),
                4 => (three, false),
                _ => (four, false),
            };
            let [one, two, three, four] = &above.edges;
            let (over, under) = match i {
                0 => (one, false),
                1 => (two, false),
                2 => (&made[0][0], true),
                3 => (&made[1][0], true),
                4 => (three, false),
                _ => (four, false),
            };
            let corner = match i {
                0 => self.corner[0],
                1 => above.edges[0].first,
                2 => left.edges[0].first,
                3 => made[0][0].first,
                4 => self.corner[1],
                _ => self.corner[2],
            };
            let near = Near {
                left: beside,
                above: over,
                corner,
                q: [
                    if inside { told.q } else { left.q },
                    if under { told.q } else { above.q },
                ],
            };
            let how = match (told.firsts, told.alike) {
                (Some(all), _) => First::Told(all[i]),
                (_, false) => First::Own,
                (_, true) => First::Alike,
            };
            let some = told.these >> i & 1 > 0;
            let block = &mut own.blocks[i];
            made[i] = own_block(bits, way, (i, how, some, told.foreseen), near, block)?;
            self.block::<false>(block, i, told.fields);
        }
        self.corner = above.corner();
        *place = Kin {
            own: true,
            q: told.q,
            edges: [made[2][0], made[3][0], made[4][0], made[5][0]],
        };
        self.left = Kin {
            own: true,
            q: told.q,
            edges: [made[1][1], made[3][1], made[4][1], made[5][1]],
        };
        Ok(())
    }
    /// Puts block `i` to its place, or adds it to what is there.
    #[inline(always)]
    fn block<const ADD: bool>(&mut self, block: &mut Block, i: usize, fields: bool) {
        let c = i.saturating_sub(3).min(2);
        let (first, stride) = (self.spot.first[c], self.strides[c]);
        let (at, stride) = match (i, fields) {
            (0..4, true) => (i / 2 * stride + i % 2 * 8, stride * 2),
            (0..4, false) => (i / 2 * 8 * stride + i % 2 * 8, stride),
            _ => (0, stride),
        };
        block.make::<ADD>(&mut self.now[c][first + at..], stride);
    }

    /// Writes what a macroblock is taken from to its place (7.6 and 7.8).
    #[inline(always)]
    fn taken(&mut self, told: &Told) -> Done {
        let mut blend = match self.plan.picture.down {
            true => Blend::PutDown,
            false => Blend::Put,
        };
        for side in 0..2 {
            if told.sides[side] {
                let from = self.plan.references[side].as_ref().ok_or(Damaged)?;
                self.side(told, from, side, blend);
                blend = Blend::Mean;
            }
        }
        Ok(())
    }
    #[inline(always)]
    fn side(&mut self, told: &Told, from: &Kept, side: usize, blend: Blend) {
        let motions = &told.motions[side];
        let quarters = self.plan.layer.quarters;
        match told.how {
            How::Own => {}
            How::Whole => {
                self.luma::<16, 17>((from, None), motions[0], [0; 2], 16, blend);
                let far = self.chroma_of(motions[0], false);
                self.chroma((from, None), far, 8, blend);
            }
            How::Four => {
                let mut sum = [0; 2];
                for (i, motion) in motions.iter().enumerate() {
                    let place = [i % 2 * 8, i / 2 * 8];
                    self.luma::<8, 9>((from, None), *motion, place, 8, blend);
                    for (sum, motion) in sum.iter_mut().zip(motion) {
                        *sum += i32::from(if quarters { motion / 2 } else { *motion });
                    }
                }
                // The mean of all four, to the nearest half; what lies about a quarter from one is one.
                const NEAREST: [u8; 16] = [0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2];
                let far = sum.map(|v| (v >> 4) * 2 + i32::from(NEAREST[v as usize & 15]));
                self.chroma((from, None), far, 8, blend);
            }
            How::Fields => {
                for field in 0..2 {
                    let place = Some((usize::from(told.from[side][field]), field));
                    let motion = motions[field];
                    if quarters {
                        self.luma::<8, 9>((from, place), motion, [0; 2], 8, blend);
                        self.luma::<8, 9>((from, place), motion, [8, 0], 8, blend);
                    } else {
                        self.luma::<16, 17>((from, place), motion, [0; 2], 8, blend);
                    }
                    let far = self.chroma_of(motion, true);
                    self.chroma((from, place), far, 4, blend);
                }
            }
            How::Warped => {
                let down = blend == Blend::PutDown;
                for c in 0..3 {
                    let size = if c == 0 { 16 } else { 8 };
                    let place = [self.spot.column * size, self.spot.row * size];
                    let out = &mut self.now[c][self.spot.first[c]..];
                    let (out, own) = ((out, self.strides[c]), &mut self.beyond[..]);
                    let warp = &self.plan.picture.warp;
                    match c {
                        0 => warp.taken::<16, _>((from, c), place, down, own, out),
                        _ => warp.taken::<8, _>((from, c), place, down, own, out),
                    }
                }
            }
        }
    }
    /// How far a piece of chroma goes, in halves of a sample, for luma that went so far.
    #[inline(always)]
    fn chroma_of(&self, motion: [i16; 2], fields: bool) -> [i32; 2] {
        let habits = &self.plan.habits;
        let [across, down] = motion.map(i32::from);
        // (Everything between two samples is half-way.)
        let half = |v: i32| v >> 1 | v & 1;
        if !self.plan.layer.quarters {
            let down = match fields && habits.chroma_down {
                true => down >> 1,
                false => half(down),
            };
            return [half(across), down];
        }
        if fields {
            return [half(across / 2), half(down >> 1)];
        }
        [across, down].map(|v| {
            half(match habits.chroma {
                0 => v / 2,
                1 => half(v),
                _ => (v >> 1) + i32::from([0, 0, 1, 1, 0, 0, 0, 1][v as usize & 7]),
            })
        })
    }
    /// A piece of luma, `W` samples wide and `high` lines high. `field`: of which field it is taken, and of
    /// which one it is; `place`: where it lies in the macroblock.
    #[inline(always)]
    fn luma<const W: usize, const L: usize>(
        &mut self,
        (from, field): (&Kept, Option<(usize, usize)>),
        motion: [i16; 2],
        place: [usize; 2],
        high: usize,
        blend: Blend,
    ) {
        let Spot {
            row, column, first, ..
        } = self.spot;
        let stride = self.strides[0];
        let (y, out, apart) = match field {
            None => (row * 16 + place[1], place[1] * stride, stride),
            Some((_, field)) => (row * 8 + place[1], field * stride, stride * 2),
        };
        let quarter = self.plan.layer.quarters;
        let bits = if quarter { 2 } else { 1 };
        let far = motion.map(|v| i32::from(v) >> bits);
        let part = motion.map(|v| v as u32 & ((1 << bits) - 1));
        let place_ = ((column * 16 + place[0]) as i32 + far[0], y as i32 + far[1]);
        let many = high + usize::from(part[1] > 0);
        let own = &mut self.beyond[..];
        let from = from.of_field::<L>(field.map(|field| field.0), 0, place_, many, own);
        let out = (&mut self.now[0][first[0] + out + place[0]..], apart);
        match quarter {
            true => quarters::<W, L>(from, part, out, blend),
            false => between::<W, L>(from, part.map(|v| v > 0), out, high, blend),
        }
    }
    /// Both pieces of chroma, eight samples wide.
    #[inline(always)]
    fn chroma(
        &mut self,
        (from, field): (&Kept, Option<(usize, usize)>),
        far: [i32; 2],
        high: usize,
        blend: Blend,
    ) {
        let Spot {
            row, column, first, ..
        } = self.spot;
        let part = far.map(|v| v & 1 > 0);
        let place = (
            (column * 8) as i32 + (far[0] >> 1),
            (row * high) as i32 + (far[1] >> 1),
        );
        let many = high + usize::from(part[1]);
        for c in 1..3 {
            let stride = self.strides[c];
            let (line, apart) = match field {
                None => (0, stride),
                Some((_, field)) => (field * stride, stride * 2),
            };
            let own = &mut self.beyond[..];
            let from = from.of_field::<9>(field.map(|field| field.0), c, place, many, own);
            let out = (&mut self.now[c][first[c] + line..], apart);
            between::<8, 9>(from, part, out, high, blend);
        }
    }
}
impl Kin {
    /// The first coefficients of the last of its blocks of luma, and of both of chroma.
    fn corner(&self) -> [i16; 3] {
        [1, 2, 3].map(|i| self.edges[i].first)
    }
}
