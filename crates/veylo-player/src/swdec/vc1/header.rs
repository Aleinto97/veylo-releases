//! What a stream says of its pictures before their macroblocks come (sections 6, 7.1.1 and 9.1.1 and annex J
//! of SMPTE ST 421).

use super::super::codes::{Bits, Damaged, Done};
use super::planes::Plane;
use crate::bitstream::{color_space_from_matrix, transfer_from_characteristics, ColorSignal};
use crate::ChromaLocation;

/// The first byte of what follows a start code, in the advanced profile.
pub(super) const SLICE: u8 = 0x0B;
pub(super) const FIELD: u8 = 0x0C;
pub(super) const FRAME: u8 = 0x0D;
pub(super) const ENTRY: u8 = 0x0E;
pub(super) const SEQUENCE: u8 = 0x0F;

/// What holds for all pictures.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Sequence {
    /// It is the advanced profile, which has start codes. The others were made for files, which say how large
    /// a picture is, and have four bytes for all the rest.
    pub advanced: bool,
    /// The largest one there may be.
    pub size: [usize; 2],
    /// Pictures may have fields.
    pub fields: bool,
    /// Though they came as two fields, both are of one moment.
    of_one: bool,
    /// Pictures say how they are to be smoothed for show,
    after: bool,
    /// how often they are shown,
    again: bool,
    /// which one it is,
    counted: bool,
    /// and whether others may be made up between them.
    hinted: bool,
    /// How many buffers a stream is reckoned with.
    buffers: u32,
    /// Pictures may be of half the size,
    smaller: bool,
    /// may have markers between their lines of macroblocks,
    pub marked: bool,
    /// may have half the range,
    reduced: bool,
    /// and others may lie between them. (All of that only where it is not the advanced profile.)
    between: bool,
    /// How wide a sample is, and how high.
    sample: Option<(u32, u32)>,
    transfer: u8,
    matrix: u8,
}
/// What holds from here on.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Entry {
    pub size: [usize; 2],
    /// A part of each picture may be meant to be shown.
    parted: bool,
    /// Pictures say how far others are that they are made from.
    apart: bool,
    /// The edges of blocks are smoothed.
    pub smooth: bool,
    /// Chroma is never taken from quarters of a sample.
    pub fast: bool,
    /// Motions may be longer than usual.
    far: bool,
    /// Whether macroblocks may have other quantisers than their picture: 1: it says so, 2: those at the edges.
    steps: u32,
    /// Blocks may be transformed in parts.
    parts: bool,
    /// Blocks that need no other picture go over into each other.
    pub lapped: bool,
    quantiser: u32,
    /// So may their differences.
    farther: bool,
    /// All that is shown is brought to a larger range: of luma and of chroma.
    pub levels: [Option<u8>; 2],
}

/// What a picture is made from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    /// Nothing but itself.
    Own,
    /// One before it.
    After,
    /// One before and one after it.
    Between,
    /// Nothing but itself, and nothing is made from it.
    Alone,
    /// It is the last one again.
    Same,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Lines {
    /// They are of one moment.
    #[default]
    All,
    /// They are those of two fields.
    Woven,
    /// It is two pictures, each a field of its own.
    Fields,
}
/// How luma is taken from other pictures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Taken {
    /// From quarters of a sample.
    Quarters,
    /// Likewise, and a macroblock may have four motions.
    Mixed,
    /// From halves,
    Halves,
    /// or from the middle between two samples.
    Middles,
}
/// Which macroblocks have which quantiser.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Steps {
    /// All that of the picture.
    #[default]
    One,
    /// Those at some of its edges (left, above, right, below) another one.
    Edges([bool; 4], u8),
    /// Each says which of the two.
    Two(u8),
    /// Each says its own.
    Many,
}
/// How the parts of a block are transformed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Parts {
    /// In one piece.
    #[default]
    Whole,
    /// Two halves, one above the other.
    Halves,
    /// Two beside each other.
    Beside,
    Fours,
}
/// Which blocks go over into each other.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Lap {
    #[default]
    None,
    All,
    /// Those of some macroblocks.
    Some(Plane),
}

/// What a frame says that holds for both of its fields.
#[derive(Clone, Copy, Debug)]
pub(super) struct Front {
    pub lines: Lines,
    /// Of the frame, or of its fields.
    pub kinds: [Kind; 2],
    /// The field that comes first: that of the upper line (0), or the other one.
    pub first: usize,
    /// What lies in the middle between two numbers is rounded down.
    pub down: bool,
    /// It has half the range.
    pub reduced: bool,
    /// How many frames lie between it and the one it is made from.
    pub distance: i32,
    /// Where it lies between its two others, in parts of 256.
    pub place: i32,
    /// (Said by three bits; main profile: with one that says it needs none of them.)
    alone: bool,
}
#[derive(Clone, Debug)]
pub(super) struct Picture {
    pub front: Front,
    pub kind: Kind,
    /// Samples to a line, and lines, of the whole frame; and how many macroblocks there are to either side,
    /// of a field in the field.
    pub size: [usize; 2],
    pub blocks: [usize; 2],
    /// It is the second field of its frame.
    pub second: bool,
    pub q: u8,
    /// Half a step more, for macroblocks that have the quantiser of the picture.
    pub half: bool,
    /// Coefficients are as far from each other around nothing as elsewhere.
    pub even: bool,
    /// (It is a small one: some codes are others then.)
    pub fine: bool,
    pub steps: Steps,
    /// How often its size is halved, across and down.
    pub halved: [bool; 2],
    /// Which macroblocks nothing is said of but how they move;
    pub skipped: Plane,
    /// which have four motions, or are made from both others without saying how, or from the one before it;
    pub special: Plane,
    /// which have coefficients that differ from those of their neighbours;
    pub foreseen: Plane,
    /// and which have those of each field by itself.
    pub fields: Plane,
    pub lap: Lap,
    /// How long motions may be: in bits.
    pub reach: [u32; 2],
    pub farther: [bool; 2],
    pub taken: Taken,
    /// How others are made darker or brighter before it is made from them: the upper field, and the other.
    pub light: [Option<[u8; 2]>; 2],
    /// The parts all of its blocks have. (None: macroblocks say it.)
    pub parts: Option<Parts>,
    /// Which codes it has for motions, for what has coefficients, for what macroblocks are, and for which of
    /// two motions and which of four differ.
    pub codes: [usize; 5],
    /// Those for coefficients of chroma and of what is taken from others, and of luma.
    pub sets: [usize; 2],
    pub firsts: usize,
    /// Of a field: it is made from both of the last ones; if not, from the last one (or that before it).
    pub both: bool,
    pub older: bool,
}
impl Picture {
    /// Macroblocks may differ in their quantisers.
    pub fn varies(&self) -> bool {
        self.steps != Steps::One
    }
    /// Motions are told in halves of a sample.
    pub fn in_halves(&self) -> bool {
        matches!(self.taken, Taken::Halves | Taken::Middles)
    }
}

#[derive(Default)]
pub(super) struct Headers {
    pub sequence: Option<Sequence>,
    pub entry: Option<Entry>,
    /// How often the size of the last picture is halved that others may be made from, across and down.
    pub halved: [bool; 2],
}
impl Headers {
    /// Of a file with the simple or the main profile: how large its pictures are, and its four bytes.
    pub fn of_file(size: [usize; 2], bytes: &[u8]) -> Done<Self> {
        let mut bits = Bits::new(bytes);
        let bits = &mut bits;
        let profile = bits.read(4);
        bits.read(3 + 5);
        if bits.lost() || bytes.len() < 4 || !matches!(profile, 0 | 4) {
            return Err(Damaged);
        }
        let smooth = bits.flag();
        let old = bits.flag();
        let smaller = bits.flag();
        let new = bits.flag();
        if old || !new {
            // (Made before the standard was; so are those whose last bit is not set.)
            return Err(Damaged);
        }
        let entry = Entry {
            size,
            smooth,
            fast: bits.flag(),
            far: bits.flag(),
            steps: bits.read(2),
            parts: bits.flag(),
            ..Entry::default()
        };
        bits.read(1);
        let entry = Entry {
            lapped: bits.flag(),
            ..entry
        };
        let sequence = Sequence {
            size,
            smaller,
            marked: bits.flag(),
            reduced: bits.flag(),
            between: bits.read(3) > 0,
            transfer: 2,
            matrix: 2,
            ..Sequence::default()
        };
        let entry = Entry {
            quantiser: bits.read(2),
            ..entry
        };
        let hinted = bits.flag();
        if !bits.flag() {
            return Err(Damaged);
        }
        Ok(Self {
            sequence: Some(Sequence { hinted, ..sequence }),
            entry: Some(entry),
            halved: [false; 2],
        })
    }
    /// A unit of the advanced profile, if it is one that has headers.
    pub fn read(&mut self, unit: &[u8]) -> Done {
        let Some((code, data)) = unit.split_first() else {
            return Ok(());
        };
        match *code {
            SEQUENCE => {
                self.sequence = Some(Self::sequence(&mut Bits::new(data))?);
                self.entry = None;
            }
            ENTRY => {
                if let Some(sequence) = &self.sequence {
                    self.entry = Some(Self::entry(&mut Bits::new(data), sequence)?);
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn sequence(bits: &mut Bits) -> Done<Sequence> {
        let (profile, _level, chroma) = (bits.read(2), bits.read(3), bits.read(2));
        if profile != 3 || chroma != 1 {
            return Err(Damaged);
        }
        bits.read(3 + 5);
        let mut it = Sequence {
            advanced: true,
            after: bits.flag(),
            size: [0; 2].map(|_: usize| bits.read(12) as usize * 2 + 2),
            again: bits.flag(),
            fields: bits.flag(),
            counted: bits.flag(),
            hinted: bits.flag(),
            transfer: 1,
            matrix: 6,
            ..Sequence::default()
        };
        bits.read(1);
        it.of_one = bits.flag();
        if bits.flag() {
            bits.read(14 + 14);
            if bits.flag() {
                it.sample = match bits.read(4) as usize {
                    15 => Some((bits.read(8) + 1, bits.read(8) + 1)),
                    shape => SAMPLES.get(shape.wrapping_sub(1)).copied(),
                };
            }
            if bits.flag() {
                // (How many pictures there are in a second.)
                let long = if bits.flag() { 16 } else { 8 + 4 };
                bits.read(long);
            }
            if bits.flag() {
                bits.read(8);
                (it.transfer, it.matrix) = (bits.read(8) as u8, bits.read(8) as u8);
            }
        }
        if bits.flag() {
            it.buffers = bits.read(5);
            bits.read(4 + 4);
            for _ in 0..it.buffers {
                bits.read(32);
            }
        }
        match bits.lost() {
            true => Err(Damaged),
            false => Ok(it),
        }
    }
    fn entry(bits: &mut Bits, sequence: &Sequence) -> Done<Entry> {
        // (Whether what is shown before the next picture can be made, which is seen by itself.)
        bits.read(2);
        let mut it = Entry {
            size: sequence.size,
            parted: bits.flag(),
            apart: bits.flag(),
            smooth: bits.flag(),
            fast: bits.flag(),
            far: bits.flag(),
            steps: bits.read(2),
            parts: bits.flag(),
            lapped: bits.flag(),
            quantiser: bits.read(2),
            ..Entry::default()
        };
        for _ in 0..sequence.buffers {
            bits.read(8);
        }
        if bits.flag() {
            it.size = [0; 2].map(|_: usize| bits.read(12) as usize * 2 + 2);
        }
        it.farther = it.far && bits.flag();
        for levels in &mut it.levels {
            *levels = bits.flag().then(|| bits.read(3) as u8);
        }
        match bits.lost() {
            true => Err(Damaged),
            false => Ok(it),
        }
    }
    pub fn signal(&self) -> ColorSignal {
        let it = self.sequence.unwrap_or_default();
        ColorSignal {
            color_space: color_space_from_matrix(it.matrix),
            transfer: transfer_from_characteristics(it.transfer),
            sar: it.sample,
            chroma_location: Some(ChromaLocation::Left),
            ..Default::default()
        }
    }
    /// How large a picture is, and how many macroblocks it has to either side. (Where there may be fields
    /// each of them has whole ones.)
    fn size(&self, halved: [bool; 2], lines: Lines) -> [[usize; 2]; 2] {
        let whole = self.entry.map_or([0; 2], |entry| entry.size);
        let size = [0, 1].map(|i| {
            if halved[i] {
                whole[i].div_ceil(2)
            } else {
                whole[i]
            }
        });
        let rows = match lines {
            Lines::Fields => size[1].div_ceil(32),
            _ => size[1].div_ceil(16),
        };
        [size, [size[0].div_ceil(16), rows]]
    }
    /// The last picture once more.
    pub fn same(&self) -> Done<Picture> {
        let front = Front {
            lines: Lines::All,
            kinds: [Kind::Same; 2],
            first: 0,
            down: false,
            reduced: false,
            distance: 0,
            place: 128,
            alone: false,
        };
        self.rest(&mut Bits::new(&[]), front, false)
    }

    /// The header of a frame, or of its first field; it ends where the macroblocks begin.
    pub fn picture(&self, bits: &mut Bits) -> Done<Picture> {
        let front = self.front(bits)?;
        self.rest(bits, front, false)
    }
    /// What a frame says first (tables 16 to 23 and 82 to 86).
    pub fn front(&self, bits: &mut Bits) -> Done<Front> {
        let (Some(sequence), Some(entry)) = (&self.sequence, &self.entry) else {
            return Err(Damaged);
        };
        let mut it = Front {
            lines: Lines::All,
            kinds: [Kind::Own; 2],
            first: 0,
            down: false,
            reduced: false,
            distance: 0,
            place: 128,
            alone: false,
        };
        if !sequence.advanced {
            bits.read(u32::from(sequence.hinted) + 2);
            it.reduced = sequence.reduced && bits.flag();
            let kind = match bits.flag() {
                true => Kind::After,
                false if !sequence.between || bits.flag() => Kind::Own,
                false => Kind::Between,
            };
            it.kinds = [kind; 2];
            if kind == Kind::Between {
                (it.place, it.alone) = place(bits)?;
                if it.alone {
                    it.kinds = [Kind::Alone; 2];
                }
            }
            return Ok(it);
        }
        if sequence.fields {
            it.lines = [Lines::All, Lines::Woven, Lines::Fields][ones(bits, 2)];
        }
        let fields = it.lines == Lines::Fields;
        if fields {
            it.kinds = match bits.read(3) {
                0 => [Kind::Own, Kind::Own],
                1 => [Kind::Own, Kind::After],
                2 => [Kind::After, Kind::Own],
                3 => [Kind::After, Kind::After],
                4 => [Kind::Between, Kind::Between],
                5 => [Kind::Between, Kind::Alone],
                6 => [Kind::Alone, Kind::Between],
                _ => [Kind::Alone, Kind::Alone],
            };
        } else {
            let kinds = [
                Kind::After,
                Kind::Between,
                Kind::Own,
                Kind::Alone,
                Kind::Same,
            ];
            it.kinds = [kinds[ones(bits, 4)]; 2];
        }
        let same = it.kinds[0] == Kind::Same;
        if sequence.counted && !same {
            bits.read(8);
        }
        // Whether parts of it are meant for show, and for how many times it is shown.
        let two = sequence.fields && !sequence.of_one;
        let mut times = if two { 2 } else { 1 };
        if sequence.again {
            if two {
                it.first = usize::from(!bits.flag());
                times += bits.read(1);
            } else {
                times += bits.read(2);
            }
        }
        if entry.parted && bits.flag() {
            for _ in 0..times {
                bits.read(18);
                bits.read(18);
                bits.read(14 + 14);
            }
        }
        if same {
            return Ok(it);
        }
        it.down = bits.flag();
        if sequence.fields {
            bits.read(1);
        }
        let between = matches!(it.kinds[0], Kind::Between | Kind::Alone);
        if fields {
            if between {
                it.place = place_only(bits)?;
            } else if entry.apart {
                it.distance = match bits.read(2) {
                    3 => 3 + ones(bits, 13) as i32,
                    distance => distance as i32,
                };
            }
        } else if sequence.hinted && it.lines == Lines::All {
            bits.read(1);
        }
        Ok(it)
    }
    /// All the rest; of a field what it says itself.
    pub fn rest(&self, bits: &mut Bits, front: Front, second: bool) -> Done<Picture> {
        let (Some(sequence), Some(entry)) = (&self.sequence, &self.entry) else {
            return Err(Damaged);
        };
        let (lines, kind) = (front.lines, front.kinds[usize::from(second)]);
        let [size, blocks] = self.size(self.halved, lines);
        let mut it = Picture {
            front,
            kind,
            size,
            blocks,
            second,
            q: 1,
            half: false,
            even: false,
            fine: false,
            steps: Steps::One,
            halved: self.halved,
            skipped: Plane::None,
            special: Plane::None,
            foreseen: Plane::None,
            fields: Plane::None,
            lap: Lap::None,
            reach: [0; 2],
            farther: [false; 2],
            taken: Taken::Quarters,
            light: [None; 2],
            parts: Some(Parts::Whole),
            codes: [0; 5],
            sets: [0; 2],
            firsts: 0,
            both: false,
            older: false,
        };
        if kind == Kind::Same {
            return Ok(it);
        }
        let own = matches!(kind, Kind::Own | Kind::Alone);
        let (advanced, woven) = (sequence.advanced, lines == Lines::Woven);
        if own && !advanced {
            bits.read(7);
        }
        // (Of a frame between two others it is said here where, or a little later.)
        let between = advanced && kind == Kind::Between;
        if between && lines == Lines::All {
            it.front.place = place_only(bits)?;
        }
        self.quantiser(bits, &mut it)?;
        if sequence.after {
            bits.read(2);
        }
        if between && woven {
            it.front.place = place_only(bits)?;
        }
        if lines == Lines::Fields && kind == Kind::After {
            it.both = bits.flag();
            it.older = !it.both && bits.flag();
        }
        if entry.far && !(own && advanced) {
            let reach = ones(bits, 3);
            it.reach = [[9, 8], [10, 9], [12, 10], [13, 11]][reach];
        } else {
            it.reach = [9, 8];
        }
        if entry.farther && !own && lines != Lines::All {
            let farther = ones(bits, 3);
            it.farther = [farther & 1 > 0, farther & 2 > 0];
        }
        if sequence.smaller && matches!(kind, Kind::Own | Kind::After) {
            it.halved = [0; 2].map(|_| bits.flag());
            it.halved.reverse();
            [it.size, it.blocks] = self.size(it.halved, lines);
        }
        let blocks = it.blocks;
        if own {
            if advanced {
                if woven {
                    it.fields = Plane::read(bits, blocks)?;
                }
                it.foreseen = Plane::read(bits, blocks)?;
                if entry.lapped && it.q <= 8 {
                    it.lap = match ones(bits, 2) {
                        0 => Lap::None,
                        1 => Lap::All,
                        _ => Lap::Some(Plane::read(bits, blocks)?),
                    };
                }
            } else {
                it.foreseen = Plane::Apart;
            }
            if entry.lapped && it.q > 8 {
                it.lap = Lap::All;
            }
            it.sets = [ones(bits, 2), ones(bits, 2)];
            it.firsts = bits.read(1) as usize;
            if advanced {
                self.steps(bits, &mut it)?;
            }
            return Self::whole(bits, it);
        }
        if entry.lapped && it.q > 8 && kind == Kind::After {
            it.lap = Lap::All;
        }
        match lines {
            Lines::All => self.frame(bits, &mut it, blocks)?,
            Lines::Woven => self.woven(bits, &mut it, blocks)?,
            Lines::Fields => self.field(bits, &mut it, blocks)?,
        }
        self.steps(bits, &mut it)?;
        if entry.parts {
            it.parts = bits.flag().then(|| {
                let parts = [Parts::Whole, Parts::Halves, Parts::Beside, Parts::Fours];
                parts[bits.read(2) as usize]
            });
        }
        it.sets = [ones(bits, 2); 2];
        it.firsts = bits.read(1) as usize;
        Self::whole(bits, it)
    }
    fn whole(bits: &Bits, it: Picture) -> Done<Picture> {
        match bits.lost() {
            true => Err(Damaged),
            false => Ok(it),
        }
    }
    /// 7.1.1.6 to 7.1.1.8.
    fn quantiser(&self, bits: &mut Bits, it: &mut Picture) -> Done {
        let kind = self.entry.map_or(0, |entry| entry.quantiser);
        let number = bits.read(5) as u8;
        if number == 0 {
            return Err(Damaged);
        }
        it.fine = number <= 8;
        it.half = it.fine && bits.flag();
        (it.q, it.even) = match (kind, number) {
            (0, 1..=8) => (number, true),
            (0, 9..=28) => (number - 3, false),
            (0, 29 | 30) => (number * 2 - 31, false),
            (0, _) => (31, false),
            (1, _) => (number, bits.flag()),
            (kind, _) => (number, kind == 3),
        };
        Ok(())
    }
    /// 7.1.1.31.
    fn steps(&self, bits: &mut Bits, it: &mut Picture) -> Done {
        let steps = self.entry.map_or(0, |entry| entry.steps);
        let q = it.q;
        let other = |bits: &mut Bits| match bits.read(3) as u8 {
            7 => bits.read(5) as u8,
            more => q + more + 1,
        };
        it.steps = match steps {
            0 => Steps::One,
            1 if !bits.flag() => Steps::One,
            1 => match bits.read(2) {
                0 => Steps::Edges([true; 4], other(bits)),
                1 => {
                    let first = bits.read(2) as usize;
                    let these = std::array::from_fn(|i| i == first || i == (first + 1) % 4);
                    Steps::Edges(these, other(bits))
                }
                2 => {
                    let one = bits.read(2) as usize;
                    Steps::Edges(std::array::from_fn(|i| i == one), other(bits))
                }
                _ => match bits.flag() {
                    true => Steps::Two(other(bits)),
                    false => Steps::Many,
                },
            },
            _ => Steps::Edges([true; 4], other(bits)),
        };
        match it.steps {
            Steps::Edges(_, q) | Steps::Two(q) if !(1..=31).contains(&q) => Err(Damaged),
            _ => Ok(()),
        }
    }
    /// How luma is taken from others. (None: they are made darker or brighter before.)
    fn taken(bits: &mut Bits, q: u8, light: bool) -> Option<Taken> {
        let these = match q > 12 {
            true => [Taken::Middles, Taken::Quarters, Taken::Halves, Taken::Mixed],
            false => [Taken::Quarters, Taken::Mixed, Taken::Halves, Taken::Middles],
        };
        let mut zeros = 0;
        while zeros < 3 && !bits.flag() {
            zeros += 1;
        }
        (zeros < 3 || !light || !bits.flag()).then(|| these[zeros])
    }
    fn light(bits: &mut Bits) -> Option<[u8; 2]> {
        Some([0; 2].map(|_| bits.read(6) as u8))
    }
    /// Of a picture whose lines are of one moment (tables 19 to 22).
    fn frame(&self, bits: &mut Bits, it: &mut Picture, blocks: [usize; 2]) -> Done {
        if it.kind == Kind::Between {
            it.taken = match bits.flag() {
                true => Taken::Quarters,
                false => Taken::Middles,
            };
            it.special = Plane::read(bits, blocks)?;
        } else {
            it.taken = match Self::taken(bits, it.q, true) {
                Some(taken) => taken,
                None => {
                    let taken = Self::taken(bits, it.q, false);
                    it.light = [Self::light(bits); 2];
                    taken.unwrap_or(Taken::Quarters)
                }
            };
            if it.taken == Taken::Mixed {
                it.special = Plane::read(bits, blocks)?;
            }
        }
        it.skipped = Plane::read(bits, blocks)?;
        it.codes[0] = bits.read(2) as usize;
        it.codes[1] = bits.read(2) as usize;
        Ok(())
    }
    /// Of one with two fields woven into one (tables 83 and 84).
    fn woven(&self, bits: &mut Bits, it: &mut Picture, blocks: [usize; 2]) -> Done {
        let after = it.kind == Kind::After;
        let four = after && bits.flag();
        if bits.flag() {
            if !after {
                return Err(Damaged);
            }
            it.light = [Self::light(bits); 2];
        }
        it.taken = if four { Taken::Mixed } else { Taken::Quarters };
        if !after {
            it.special = Plane::read(bits, blocks)?;
        }
        it.skipped = Plane::read(bits, blocks)?;
        it.codes[2] = bits.read(2) as usize;
        it.codes[0] = bits.read(2) as usize;
        it.codes[1] = bits.read(3) as usize;
        it.codes[3] = bits.read(2) as usize;
        if four || !after {
            it.codes[4] = bits.read(2) as usize;
        }
        Ok(())
    }
    /// Of a field (tables 88 and 89).
    fn field(&self, bits: &mut Bits, it: &mut Picture, blocks: [usize; 2]) -> Done {
        let after = it.kind == Kind::After;
        it.taken = match Self::taken(bits, it.q, after) {
            Some(taken) => taken,
            None => {
                let taken = Self::taken(bits, it.q, false);
                let which = match bits.flag() {
                    true => [true; 2],
                    false => {
                        let lower = bits.flag();
                        [!lower, lower]
                    }
                };
                for (light, this) in it.light.iter_mut().zip(which) {
                    if this {
                        *light = Self::light(bits);
                    }
                }
                taken.unwrap_or(Taken::Quarters)
            }
        };
        if !after {
            it.special = Plane::read(bits, blocks)?;
            it.both = true;
        }
        it.codes[2] = bits.read(3) as usize;
        it.codes[0] = bits.read(if it.both { 3 } else { 2 }) as usize;
        it.codes[1] = bits.read(3) as usize;
        if it.taken == Taken::Mixed {
            it.codes[4] = bits.read(2) as usize;
        }
        Ok(())
    }
}
/// How many ones come before the first zero, up to so many.
fn ones(bits: &mut Bits, most: usize) -> usize {
    (0..most).take_while(|_| bits.flag()).count()
}
/// Where a picture lies between two others, in parts of 256 of the way (table 40, and figure 70); and whether
/// it is one that needs neither.
fn place(bits: &mut Bits) -> Done<(i32, bool)> {
    const SHORT: [(i32, i32); 7] = [(1, 2), (1, 3), (2, 3), (1, 4), (3, 4), (1, 5), (2, 5)];
    const LONG: [(i32, i32); 14] = [
        (3, 5),
        (4, 5),
        (1, 6),
        (5, 6),
        (1, 7),
        (2, 7),
        (3, 7),
        (4, 7),
        (5, 7),
        (6, 7),
        (1, 8),
        (3, 8),
        (5, 8),
        (7, 8),
    ];
    let (part, whole) = match bits.read(3) as usize {
        7 => match bits.read(4) as usize {
            15 => return Ok((128, true)),
            long => *LONG.get(long).ok_or(Damaged)?,
        },
        short => SHORT[short],
    };
    let one = [256, 128, 85, 64, 51, 43, 37, 32][whole as usize - 1];
    Ok((part * one, false))
}
/// The same where no picture says that it needs neither.
fn place_only(bits: &mut Bits) -> Done<i32> {
    match place(bits)? {
        (place, false) => Ok(place),
        _ => Err(Damaged),
    }
}
/// How wide a sample is, and how high (table 7).
const SAMPLES: [(u32, u32); 13] = [
    (1, 1),
    (12, 11),
    (10, 11),
    (16, 11),
    (40, 33),
    (24, 11),
    (20, 11),
    (32, 11),
    (80, 33),
    (18, 11),
    (15, 11),
    (64, 33),
    (160, 99),
];
