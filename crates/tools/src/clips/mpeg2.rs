//! The clips of the MPEG-2 tests (`swdec/mpeg2/tests.rs`).
//!
//! No free encoder writes pictures that are fields, nor motions from both fields for one block, nor most of what else
//! television has. So most of these are written here, macroblock by macroblock, each of a kind drawn by lot: what is
//! to be seen on them makes no sense, and every decoder has to agree on it all the same (but for how it rounds the
//! transform). The codes are the decoder's own.

use veylo_base::error::Result;

use super::bits::{codes, signed, table, Bits, Codes};
use super::dice::Dice;

struct Tables {
    steps: Codes,
    patterns: Codes,
    motions: Codes,
    /// What a macroblock can be in each kind of picture, in the order of the tables.
    kinds: [Vec<(i32, (u32, u32))>; 3],
    sizes: [Codes; 2],
    runs: [Codes; 2],
}
impl Tables {
    fn read(source: &str) -> Result<Self> {
        let codes = |name| codes(source, name);
        let kinds = |name| -> Result<Vec<_>> {
            let rows = table(source, name)?.into_iter();
            Ok(rows
                .map(|row| (row[2], (row[0] as u32, row[1] as u32)))
                .collect())
        };
        Ok(Self {
            steps: codes("STEPS")?,
            patterns: codes("PATTERNS")?,
            motions: codes("MOTIONS")?,
            kinds: [kinds("KINDS_I")?, kinds("KINDS_P")?, kinds("KINDS_B")?],
            sizes: [codes("SIZES_OF_LUMA")?, codes("SIZES_OF_CHROMA")?],
            runs: [codes("RUNS_0")?, codes("RUNS_1")?],
        })
    }
}

/// Which lines a picture has: those of one field, or all.
const UPPER: i32 = 1;
const FRAME: i32 = 3;
/// What kind it is (the number it goes by, less one).
const I: usize = 0;
const P: usize = 1;
const B: usize = 2;

#[derive(Clone, Copy, PartialEq)]
enum How {
    Whole,
    Halves,
    Both,
}
/// What the last macroblock was made from.
#[derive(Clone, Copy, PartialEq)]
enum Sides {
    Nothing,
    Own,
    Of(i32),
}

struct Stream<'t> {
    tables: &'t Tables,
    lot: Dice,
    out: Bits,
    wide: i32,
    high: i32,
    /// 1 for 4:2:0, 2 for 4:2:2, 3 for 4:4:4.
    chroma: i32,
    blocks: i32,
    kind: usize,
    lines: i32,
    reach: [[i32; 2]; 2],
    finer: i32,
    frames: bool,
    spare: bool,
    scaled: bool,
    codes: bool,
    /// A block may be made from both fields here.
    near: bool,
    /// The second field of a picture that needs no other.
    from_first: bool,
    before: [i32; 3],
    last: [[[i32; 2]; 2]; 2],
    sides: Sides,
    both: [i32; 2],
    off: Option<[i32; 2]>,
}
impl<'t> Stream<'t> {
    fn new(tables: &'t Tables, beginning: u32, (wide, high): (i32, i32), chroma: i32) -> Self {
        Self {
            tables,
            lot: Dice::new(beginning),
            out: Bits::default(),
            wide,
            high,
            chroma,
            blocks: [6, 8, 12][chroma as usize - 1],
            kind: I,
            lines: FRAME,
            reach: [[0; 2]; 2],
            finer: 0,
            frames: false,
            spare: false,
            scaled: false,
            codes: false,
            near: true,
            from_first: false,
            before: [0; 3],
            last: [[[0; 2]; 2]; 2],
            sides: Sides::Nothing,
            both: [0; 2],
            off: None,
        }
    }
    fn put(&mut self, many: u32, v: i32) {
        self.out.put(many, v.into());
    }
    fn start(&mut self, code: i32) {
        self.out.whole();
        self.put(24, 1);
        self.put(8, code);
    }
    fn lot_bit(&mut self, odds: f64) -> bool {
        let is = self.lot.yes(odds);
        self.out.flag(is);
        is
    }

    /// Weights of their own, for a while.
    fn weights(&mut self) {
        for most in [60, 40] {
            if self.lot_bit(0.7) {
                for at in 0..64 {
                    let weight = if at == 0 && most == 60 {
                        8
                    } else {
                        self.lot.from(8, most)
                    };
                    self.put(8, weight);
                }
            }
        }
    }
    fn sequence(&mut self) {
        self.start(0xb3);
        self.put(12, self.wide * 16 - 6);
        self.put(12, self.high * 16 - 10);
        for (many, v) in [(4, 2), (4, 3), (18, 5000), (1, 1), (10, 112), (1, 0)] {
            self.put(many, v);
        }
        self.weights();
        self.start(0xb5);
        self.put(4, 1);
        self.put(8, if self.chroma == 1 { 0x48 } else { 0x85 });
        self.put(1, 0);
        self.put(2, self.chroma);
        for (many, v) in [(4, 0), (12, 0), (1, 1), (8, 0), (1, 0), (7, 0)] {
            self.put(many, v);
        }
    }
    /// (The first pictures of the others are made from what is before the group, too.)
    fn group(&mut self, is_first: bool) {
        self.start(0xb8);
        self.put(25, 1 << 12);
        self.out.flag(is_first);
        self.put(1, 0);
    }

    fn picture(&mut self, kind: usize, number: i32, lines: i32) {
        self.start(0);
        self.put(10, number);
        self.put(3, kind as i32 + 1);
        self.put(16, 0xffff);
        for _ in 0..kind {
            self.put(4, 7);
        }
        self.put(1, 0);
        (self.kind, self.lines) = (kind, lines);
        for side in 0..2 {
            self.reach[side] = match side < kind || side == 0 && kind == I {
                true => [self.lot.from(2, 3), self.lot.from(2, 3)],
                false => [15, 15],
            };
        }
        self.finer = self.lot.from(0, 3);
        let upper_first = lines == FRAME && self.lot.yes(0.5);
        self.frames = lines == FRAME && self.lot.yes(0.2);
        self.spare = self.lot.yes(0.5);
        self.scaled = self.lot.yes(0.5);
        self.codes = self.lot.yes(0.5);
        let order = self.lot.yes(0.5);
        self.start(0xb5);
        self.put(4, 8);
        for reach in self.reach.as_flattened().to_vec() {
            self.put(4, reach);
        }
        self.put(2, self.finer);
        self.put(2, lines);
        let (frames, spare, scaled, codes) = (self.frames, self.spare, self.scaled, self.codes);
        for is in [
            upper_first,
            frames,
            spare,
            scaled,
            codes,
            order,
            false,
            false,
            false,
            false,
        ] {
            self.out.flag(is);
        }
        if self.lot.yes(0.4) {
            self.start(0xb5);
            self.put(4, 3);
            self.weights();
            for _ in 0..2 {
                let own = self.chroma > 1 && self.lot.yes(0.5);
                self.out.flag(own);
                for at in 0..if own { 64 } else { 0 } {
                    let weight = if at == 0 { 8 } else { self.lot.from(8, 50) };
                    self.put(8, weight);
                }
            }
        }
        let rows = if lines == FRAME {
            self.high
        } else {
            self.high / 2
        };
        for row in 0..rows {
            let mut x = 0;
            while x < self.wide {
                let left = self.wide - x;
                let long = if self.lot.yes(0.4) {
                    self.lot.from(1, left)
                } else {
                    left
                };
                self.slice(row, x, x + long);
                x += long;
            }
        }
    }

    fn slice(&mut self, row: i32, first: i32, end: i32) {
        self.start(row + 1);
        self.quantiser();
        self.put(1, 0);
        self.forget();
        self.last = [[[0; 2]; 2]; 2];
        self.sides = Sides::Nothing;
        let (mut x, mut step) = (first, first + 1);
        while x < end {
            // Nothing is said of some: not of the first one and not of the last.
            let may = first < x && x < end - 1 && self.kind != I && !self.from_first;
            if may && self.sides != Sides::Own && self.lot.yes(0.2) && self.skips(x, row) {
                x += 1;
                step += 1;
                continue;
            }
            while step > 33 {
                self.out.code(self.tables.steps[&vec![0]]);
                step -= 33;
            }
            self.out.code(self.tables.steps[&vec![step]]);
            step = 1;
            self.macroblock(x, row);
            x += 1;
        }
    }
    fn forget(&mut self) {
        self.before = [128 << self.finer; 3];
    }
    fn skips(&mut self, x: i32, row: i32) -> bool {
        self.forget();
        if self.kind == P {
            self.last = [[[0; 2]; 2]; 2];
            return true;
        }
        // (By the last motions, which must not lead out of the picture from here.)
        let Sides::Of(sides) = self.sides else {
            return true;
        };
        let is_field = self.lines != FRAME;
        (0..2).all(|side| {
            sides >> side & 1 == 0 || self.inside(self.last[0][side], x, row * 16, 16, is_field)
        })
    }
    fn quantiser(&mut self) {
        let v = self.lot.from(1, if self.scaled { 12 } else { 6 });
        self.put(5, v);
    }

    fn inside(&self, far: [i32; 2], x: i32, y: i32, high: i32, is_field: bool) -> bool {
        let lines = self.high * 16 / if is_field { 2 } else { 1 };
        (0..=(self.wide - 1) * 32).contains(&(x * 32 + far[0]))
            && (0..=(lines - high) * 2).contains(&(y * 2 + far[1]))
    }
    /// A motion that stays in the picture, and within its reach; `half` of it, for the lines of a field.
    fn far(
        &mut self,
        x: i32,
        y: i32,
        high: i32,
        is_field: bool,
        side: usize,
        half: bool,
    ) -> [i32; 2] {
        let mut reach = self.reach[side].map(|reach| 16 << (reach - 1));
        if half {
            reach[1] /= 2;
        }
        loop {
            let most = self.lot.any(&[3, 12, 60]);
            let far = reach.map(|reach| self.lot.from(-most, most).clamp(-reach, reach - 1));
            if self.inside(far, x, y, high, is_field) {
                return far;
            }
        }
    }
    /// Writes one, as what it is more than the last one.
    fn motion(&mut self, far: [i32; 2], which: usize, side: usize, down: bool) {
        for way in 0..2 {
            let more = self.reach[side][way] - 1;
            let mut last = self.last[which][side][way];
            if down && way == 1 {
                last >>= 1;
            }
            let half = 16 << more;
            let v = (far[way] - last + half).rem_euclid(2 * half) - half;
            let size = if v == 0 {
                0
            } else {
                ((v.abs() - 1) >> more) + 1
            };
            self.out
                .code(self.tables.motions[&vec![if v >= 0 { size } else { -size }]]);
            if v != 0 && more != 0 {
                self.put(more as u32, (v.abs() - 1) & ((1 << more) - 1));
            }
            self.last[which][side][way] = if down && way == 1 {
                far[way] * 2
            } else {
                far[way]
            };
            if let Some(off) = self.off {
                self.out
                    .code([(2, 3), (1, 0), (2, 2)][(off[way] + 1) as usize]);
            }
        }
    }
    /// Which field something is taken from. (Of the frame before there is none for the second field of the first.)
    fn field(&mut self) {
        let field = if self.from_first {
            2 - self.lines
        } else {
            self.lot.any(&[0, 1])
        };
        self.put(1, field);
    }
    fn motions(&mut self, how: How, x: i32, row: i32, side: usize) {
        let is_frame = self.lines == FRAME;
        self.off = None;
        match how {
            How::Both => {
                // (All that come of it stay in the picture, too: so it lies well inside.)
                self.off = Some([self.lot.any(&[-1, 0, 1]), self.lot.any(&[-1, 0, 1])]);
                self.motion(self.both, 0, side, is_frame);
            }
            How::Halves => {
                for which in 0..2 {
                    self.field();
                    let y = if is_frame {
                        row * 8
                    } else {
                        row * 16 + which as i32 * 8
                    };
                    let far = self.far(x, y, 8, true, side, is_frame);
                    self.motion(far, which, side, is_frame);
                }
                return;
            }
            How::Whole => {
                if !is_frame {
                    self.field();
                }
                let far = self.far(x, row * 16, 16, !is_frame, side, false);
                self.motion(far, 0, side, false);
            }
        }
        self.last[1][side] = self.last[0][side];
    }

    fn macroblock(&mut self, x: i32, row: i32) {
        let is_frame = self.lines == FRAME;
        // As the kinds have it: a quantiser, motions forward and backward, a pattern, by itself.
        let all = &self.tables.kinds[self.kind];
        let mut kinds = Vec::new();
        for (kind, code) in all {
            if self.kind == I || kind & 16 == 0 || self.lot.yes(0.3) {
                kinds.push((*kind, *code));
            }
        }
        // (The second field of a picture that needs no other is made from the first one alone.)
        let (kind, code) = loop {
            let (kind, code) = self.lot.any(&kinds);
            if !self.from_first || kind & 0b10110 != 0 {
                break (kind, code);
            }
        };
        let (new, sides) = (kind & 1 == 1, kind >> 1 & 3);
        let (pattern, own) = (kind >> 3 & 1 == 1, kind >> 4 & 1 == 1);
        self.out.code(code);
        let mut how = How::Whole;
        if sides != 0 && !(is_frame && self.frames) {
            let mut hows = vec![How::Whole, How::Halves];
            if self.kind == P && self.near && !self.from_first && self.well_inside(x, row) {
                hows.push(How::Both);
            }
            how = self.lot.any(&hows);
            let one_or_two = |first: bool| if first { 1 } else { 2 };
            let told = match how {
                How::Both => 3,
                How::Halves => one_or_two(is_frame),
                How::Whole => one_or_two(!is_frame),
            };
            self.put(2, told);
        }
        if is_frame && !self.frames && (own || pattern) {
            let of_fields = self.lot.any(&[0, 1]);
            self.put(1, of_fields);
        }
        if new {
            self.quantiser();
        }
        for side in 0..2 {
            if sides >> side & 1 == 1 {
                self.motions(how, x, row, side);
            } else if own && self.spare && side == 0 {
                self.motions(How::Whole, x, row, 0);
            }
        }
        if own && self.spare {
            self.put(1, 1);
        } else if own || sides == 0 {
            self.last = [[[0; 2]; 2]; 2];
        }
        self.sides = if own { Sides::Own } else { Sides::Of(sides) };
        let mut these = (1 << self.blocks) - 1;
        if pattern {
            these = self.lot.from(1, these);
            let more = self.blocks - 6;
            self.out.code(self.tables.patterns[&vec![these >> more]]);
            self.put(more as u32, these & ((1 << more) - 1));
        } else if !own {
            these = 0;
        }
        if !own {
            self.forget();
        }
        for at in 0..self.blocks {
            if these >> (self.blocks - 1 - at) & 1 == 1 {
                self.block(if at < 4 { 0 } else { 1 + at as usize % 2 }, own);
            }
        }
    }
    fn well_inside(&mut self, x: i32, row: i32) -> bool {
        let high = if self.lines == FRAME { 8 } else { 16 };
        let (y, lines) = (row * high, self.high * 8);
        self.both = [self.lot.from(-6, 6), self.lot.from(-4, 4)];
        let fits = |far: i32| (0..=2 * (lines - high)).contains(&(2 * y + far));
        0 < x && x < self.wide - 1 && fits(-10) && fits(10)
    }

    fn block(&mut self, plane: usize, own: bool) {
        let runs = &self.tables.runs[usize::from(self.codes && own)];
        let mut at = 0;
        if own {
            let top = (256 << self.finer) - 1;
            let new = self.before[plane] + self.lot.from(-24, 24) * (1 << self.finer);
            let new = new.clamp(0, top);
            let (long, v) = signed(new - self.before[plane]);
            self.before[plane] = new;
            self.out
                .code(self.tables.sizes[usize::from(plane > 0)][&vec![long as i32]]);
            self.out.put(long, v);
            at = 1;
        }
        let many = self.lot.any(if own {
            &[0, 1, 2, 3, 6, 12][..]
        } else {
            &[1, 2, 3, 6]
        });
        for which in 0..many {
            let zeros = self.lot.any(&[0, 0, 0, 1, 1, 2, 3, 5, 9, 20]);
            if at + zeros > 63 {
                break;
            }
            let far = self.lot.any(&[1, 1, 1, 2, 3, 5, 9]);
            let v = far * self.lot.any(&[-1, 1]);
            let code = runs.get(&vec![zeros, far]);
            if at == 0 && which == 0 && (zeros, far) == (0, 1) {
                self.put(2, 2 | i32::from(v < 0));
            } else if let Some(code) = code.filter(|_| self.lot.yes(0.95)) {
                self.out.code(*code);
                self.out.flag(v < 0);
            } else {
                self.out.code(runs[&vec![65, 0]]);
                self.put(6, zeros);
                self.put(12, v & 4095);
            }
            at += zeros + 1;
        }
        self.out.code(runs[&vec![64, 0]]);
    }

    /// `pictures`: such as `I1P2`, a kind and which lines: a field after the other, or `P3`, a whole frame.
    fn film(mut self, pictures: &[(&str, i32)]) -> Vec<u8> {
        for (at, (kinds, number)) in pictures.iter().enumerate() {
            if kinds.starts_with('I') {
                self.sequence();
                self.group(at == 0);
            }
            let letters: Vec<char> = kinds.chars().collect();
            for (field, one) in letters.chunks(2).enumerate() {
                let kind = "IPB".find(one[0]).unwrap_or(I);
                let lines = one[1].to_digit(10).map_or(UPPER, |lines| lines as i32);
                // (There must be none in between where a block is made from both fields.)
                let next = pictures.get(at + 1);
                self.near = field == 1 || next.is_none_or(|(kinds, _)| !kinds.starts_with('B'));
                self.from_first = field == 1 && kinds.starts_with('I');
                self.picture(kind, *number, lines);
            }
        }
        debug_assert!(self.kind <= B);
        self.start(0xb7);
        self.out.bytes()
    }
}

const WHOLE: &[(&str, i32)] = &[
    ("I3", 0),
    ("P3", 1),
    ("P3", 2),
    ("P3", 5),
    ("B3", 3),
    ("B3", 4),
    ("P3", 8),
    ("B3", 6),
    ("B3", 7),
];
/// (Pictures of two fields among them, either one first.)
const MIXED: &[(&str, i32)] = &[
    ("I1P2", 0),
    ("P2P1", 1),
    ("P1P2", 2),
    ("P3", 5),
    ("B1B2", 3),
    ("B2B1", 4),
    ("I2I1", 8),
    ("B3", 6),
    ("B1B2", 7),
    ("P1P2", 9),
    ("P3", 10),
];
/// The streams that are written here, by name.
pub fn streams(source: &str) -> Result<Vec<(&'static str, Vec<u8>)>> {
    let tables = Tables::read(source)?;
    let film = |beginning, size, chroma, pictures| {
        Stream::new(&tables, beginning, size, chroma).film(pictures)
    };
    Ok(vec![
        ("frames", film(1, (5, 6), 1, WHOLE)),
        ("fields", film(2, (5, 8), 1, MIXED)),
        ("half", film(3, (4, 6), 2, MIXED)),
        ("full", film(4, (4, 4), 3, MIXED)),
    ])
}
