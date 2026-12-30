//! A picture under way: macroblocks are read and made one after the other, and four rows of them at a time
//! are handed over.

use std::sync::atomic::{AtomicBool, Ordering};

use super::super::bands::{Band, Frame, Shape, Shelf};
use super::super::codes::{Bits, Damaged, Done};
use super::super::cosine::Block;
use super::header::{name, trajectory, width, Habits, Kind, Layer, Picture};
use super::made::{Kin, NO_KIN};
use super::motion::Motions;
use super::told::{Moved, Told};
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

/// What one thread needs for a picture, kept for the next one.
#[derive(Default)]
pub(super) struct Own {
    pub blocks: [Block; 6],
    /// Of the row above, macroblock by macroblock.
    pub above: Vec<Kin>,
    pub motions: Motions,
    /// What was told of the macroblocks of a packet, where all of that comes first.
    pub told: Vec<Told>,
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

pub(super) struct Maker<'a> {
    pub plan: &'a Plan,
    pub frame: &'a Frame<u8, Vec<Moved>>,
    pub shelf: &'a Shelf<u8>,
    pub stop: &'a AtomicBool,
    pub now: Band<u8>,
    /// Which band that is.
    pub band: usize,
    /// How far it is from one line to the next.
    pub strides: [usize; 3],
    /// Columns and rows of macroblocks.
    pub blocks: [usize; 2],
    pub spot: Spot,
    /// The quantiser of the last macroblock.
    pub q: u8,
    /// What the last macroblock left, and the first coefficients of the one above it: of its last block of
    /// luma, and of chroma.
    pub left: Kin,
    pub corner: [i16; 3],
    /// The last motions to either side, of both fields, in a picture between two others.
    pub last: [[[i16; 2]; 2]; 2],
    /// What is noted of this row in the picture after it.
    pub after: &'a [Moved],
    /// What is noted of this row.
    pub notes: Vec<Moved>,
    /// (For what lies beyond the edges of another picture.)
    pub beyond: Box<[u8; 32 * 32]>,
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
}
