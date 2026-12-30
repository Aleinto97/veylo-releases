//! Macroblocks of pictures with both fields woven into one (10.7 and 10.8 of SMPTE ST 421): each is taken in
//! one piece, in four, or each of its fields by itself, in one piece or in two.

use super::super::codes::{Bits, Damaged, Done};
use super::edges::Seen;
use super::header::Kind;
use super::motion::{middle_of, of_chroma, parted, step_from_one, turned, Far};
use super::moves::Place;
use super::picture::{Maker, Square, Told};
use super::told::turned_round;

/// What a macroblock is, as its code says (table 160).
#[derive(Clone, Copy, PartialEq)]
enum How {
    /// It has one motion; whether that differs from the one foreseen.
    One(bool),
    Fields,
    Four,
    FourFields,
}
impl How {
    /// Its motions are those of fields.
    fn fields(self) -> bool {
        matches!(self, Self::Fields | Self::FourFields)
    }
}
/// Which of both sides a macroblock is taken from, or either field of it.
type Sides = [[bool; 2]; 2];

impl Maker<'_> {
    pub fn told_woven(&mut self, bits: &mut Bits, cut: bool) -> Done<Told> {
        let (picture, at, column) = (self.picture, self.spot.at, self.spot.column);
        let between = picture.kind == Kind::Between;
        let mut told = Told::nothing(self.usual());
        let skipped = picture.skipped.of(at, bits);
        let mut number = 3;
        if !skipped {
            bits.fill();
            let codes = match picture.taken == super::header::Taken::Mixed {
                true => &self.tables.kinds_woven_mixed,
                false => &self.tables.kinds_woven,
            };
            number = codes[picture.codes[2] & 3].read(bits)?;
        }
        if number == 14 {
            told.own = 63;
            told.split = bits.flag();
            if bits.flag() {
                told.these = self.blocks_of_fields(bits)?;
            }
            told.foreseen = bits.flag();
            told.scale = self.scale(bits)?;
            self.row[column] = Square {
                seen: Seen {
                    own: 63,
                    split: told.split,
                    ..Seen::default()
                },
                ..Square::default()
            };
            return Ok(told);
        }
        // What its coefficients are: of all lines, of either field by itself, or none.
        let (how, coded) = match number {
            0..=2 => (How::One(true), number),
            3 | 4 => (How::One(false), number - 3),
            5..=7 => (How::Fields, number - 5),
            8..=10 => (How::Four, number - 8),
            11..=13 => (How::FourFields, number - 11),
            _ => return Err(Damaged),
        };
        told.split = match coded {
            2 => how.fields(),
            coded => coded == 1,
        };
        let some = coded < 2 && !skipped;
        let mut sides: Sides = [[true, false]; 2];
        let mut direct = false;
        if between {
            direct = picture.special.of(at, bits);
            if !direct {
                sides = [self.sides(bits); 2];
                if how == How::Fields && sides[0] != [true; 2] && bits.flag() {
                    // (The lower field comes from the other side.)
                    sides[1].reverse();
                }
            } else {
                sides = [[true; 2]; 2];
            }
        }
        if some {
            told.these = self.blocks_of_fields(bits)?;
        }
        let both = sides[0] == [true; 2];
        // Which motions differ from those foreseen: the first one has the highest bit.
        let differ = match how {
            _ if direct || skipped => 0,
            How::One(_) if both => self.which_of_two(bits)? << 2,
            How::One(differs) => u8::from(differs) << 3,
            How::Fields if both => self.which_of_four(bits)?,
            How::Fields => {
                let which = self.which_of_two(bits)?;
                (which >> 1) << 3 | (which & 1) << 1
            }
            How::Four | How::FourFields => self.which_of_four(bits)?,
        };
        self.row[column] = Square {
            fields: how.fields(),
            seen: Seen {
                split: told.split,
                ..Seen::default()
            },
            ..Square::default()
        };
        if direct {
            self.foreseen_by_after(how);
        } else {
            self.motions(bits, how, (sides, differ), cut)?;
        }
        if told.these > 0 {
            told.scale = self.scale(bits)?;
            told.shape = self.shape(bits)?;
        }
        self.taken_woven(how, sides).ok_or(Damaged)?;
        Ok(told)
    }
    pub fn blocks_of_fields(&self, bits: &mut Bits) -> Done<u8> {
        bits.fill();
        let codes = &self.tables.blocks_of_fields[self.picture.codes[1] & 7];
        Ok(turned_round(codes.read(bits)?))
    }
    fn which_of_two(&self, bits: &mut Bits) -> Done<u8> {
        bits.fill();
        let codes = &self.tables.which_of_two[self.picture.codes[3] & 3];
        Ok(codes.read(bits)? as u8)
    }
    pub fn which_of_four(&self, bits: &mut Bits) -> Done<u8> {
        bits.fill();
        let codes = &self.tables.which_of_four[self.picture.codes[4] & 3];
        Ok(codes.read(bits)? as u8)
    }
    /// Which side a macroblock is taken from, or both: the nearer one has the shorter code.
    pub fn sides(&self, bits: &mut Bits) -> [bool; 2] {
        let near = usize::from(self.picture.front.place >= 128);
        if !bits.flag() {
            return [near == 0, near == 1];
        }
        if bits.flag() {
            return [true; 2];
        }
        [near == 1, near == 0]
    }

    /// Reads the motions of a macroblock, and works out those that are only of use to others.
    fn motions(
        &mut self,
        bits: &mut Bits,
        how: How,
        (sides, differ): (Sides, u8),
        cut: bool,
    ) -> Done {
        let both = sides[0] == [true; 2];
        let differs = |i: usize| differ >> (3 - i) & 1 > 0;
        match how {
            How::One(_) => {
                for (i, side) in (0..2).filter(|side| sides[0][*side]).enumerate() {
                    let far = self.motion_woven(bits, side, (0, false), differs(i), cut)?;
                    self.row[self.spot.column].far[side] = [far; 4];
                }
            }
            How::Fields => {
                for field in 0..2 {
                    for side in (0..2).filter(|side| sides[field][*side]) {
                        let i = field * 2 + if both { side } else { 0 };
                        let far =
                            self.motion_woven(bits, side, (field * 2, true), differs(i), cut)?;
                        let to = &mut self.row[self.spot.column].far[side];
                        (to[field * 2], to[field * 2 + 1]) = (far, far);
                    }
                }
            }
            How::Four | How::FourFields => {
                for i in 0..4 {
                    let far = self.motion_woven(bits, 0, (i, how.fields()), differs(i), cut)?;
                    self.row[self.spot.column].far[0][i] = far;
                }
            }
        }
        if self.picture.kind != Kind::Between || both {
            return Ok(());
        }
        if sides[0] != sides[1] {
            // What either field has goes for the other one, too.
            let far = &mut self.row[self.spot.column].far;
            for side in 0..2 {
                let field = usize::from(!sides[0][side]);
                far[side] = [far[side][field * 2]; 4];
            }
            return Ok(());
        }
        // The side it does not come from has what would have been foreseen there.
        let side = usize::from(sides[0][0]);
        let foreseen = [0, 2].map(|block| self.foreseen_woven(side, (block, true), cut));
        let [upper, lower] = foreseen;
        let lower = if how == How::Fields { lower } else { upper };
        self.row[self.spot.column].far[side] = [upper, upper, lower, lower];
        Ok(())
    }
    /// The motion of a block, or of one of a field.
    fn motion_woven(
        &mut self,
        bits: &mut Bits,
        side: usize,
        block: (usize, bool),
        differs: bool,
        cut: bool,
    ) -> Done<Far> {
        let picture = self.picture;
        let by = match differs {
            true => {
                let codes = &self.tables.motions_from_one[picture.codes[0] & 3];
                step_from_one(bits, codes, picture.reach, picture.farther)?
            }
            false => [0; 2],
        };
        let far = self.foreseen_woven(side, block, cut);
        Ok([0, 1].map(|i| turned(i32::from(far[i]) + i32::from(by[i]), picture.reach[i])))
    }
    /// What is foreseen of the motion of a block (10.7.3, 5): by those beside it, above it, and above it to the
    /// right (at the end of a row, to the left), or by blocks of its own macroblock.
    fn foreseen_woven(&self, side: usize, (block, field): (usize, bool), cut: bool) -> Far {
        let (column, last) = (self.spot.column, self.blocks[0] - 1);
        let (right, lower) = (block & 1, block >> 1);
        // A motion for a field looks for those of the same field, one for a frame for the mean of both.
        let mean = |far: &[Far; 4], right: usize| {
            [0, 1].map(|i| {
                let sum = i32::from(far[right][i]) + i32::from(far[right + 2][i]);
                ((sum + 1) >> 1) as i16
            })
        };
        let of = |square: &Square, right: usize, lower_of_frame: usize| {
            let far = &square.far[side];
            let one = match (square.fields, field) {
                (true, true) => far[right + lower * 2],
                (true, false) => mean(far, right),
                (false, _) => far[right + lower_of_frame * 2],
            };
            (square.seen.own == 0).then_some(one)
        };
        let beside = || {
            (column > 0)
                .then(|| of(&self.row[column - 1], 1, lower))
                .flatten()
        };
        let above = || (!cut).then(|| of(&self.above[column], right, 1)).flatten();
        let corner = || match column < last {
            _ if cut => None,
            true => of(&self.above[column + 1], 0, 1),
            false if column > 0 => of(&self.above[column - 1], 1, 1),
            false => None,
        };
        let own = |block: usize| Some(self.row[column].far[side][block]);
        let near = match (block, field) {
            (0, _) | (2, true) => [beside(), above(), corner()],
            (1, _) => [own(0), above(), corner()],
            (3, true) => [own(2), above(), corner()],
            (2, false) => [beside(), own(0), own(1)],
            _ => [own(2), own(0), own(1)],
        };
        let mut all = [[0; 2]; 3];
        let mut many = 0;
        for far in near.into_iter().flatten() {
            all[many] = far;
            many += 1;
        }
        if !field {
            return if many > 1 { middle_of(all) } else { all[0] };
        }
        // Those that lead to the same field, or to the other one, whichever are more: the first of them.
        let other = |far: &Far| far[1] & 4 > 0;
        let others = all[..many].iter().filter(|far| other(far)).count();
        if many == 3 && others % 3 == 0 {
            return middle_of(all);
        }
        let most = others > many - others;
        let first = all[..many].iter().find(|far| other(far) == most);
        first.copied().unwrap_or_default()
    }
    /// Motions that nobody tells: those of the same macroblock in the picture after this one, in parts.
    fn foreseen_by_after(&mut self, how: How) {
        let place = self.picture.front.place;
        let after = self
            .after
            .get(self.spot.column)
            .map_or([[0; 2]; 2], |moved| moved.far);
        let [upper, lower] = after.map(|far| parted(far, place, false));
        let lower = if how.fields() { lower } else { upper };
        let square = &mut self.row[self.spot.column];
        square.far = [0, 1].map(|side| [upper[side], upper[side], lower[side], lower[side]]);
    }

    /// Takes a macroblock from where its motions lead.
    fn taken_woven(&mut self, how: How, sides: Sides) -> Option<()> {
        let motions = self.row[self.spot.column].far;
        let first = [self.spot.column, self.spot.row].map(|v| v as i32);
        for field in 0..2 {
            let mut second = false;
            for side in (0..2).filter(|side| sides[field][*side]) {
                let far = motions[side].map(|far| far.map(i32::from));
                match how {
                    How::One(_) if field == 0 => {
                        let source = self.source(side, false)?;
                        let place = Place {
                            x: 0,
                            y: 0,
                            step: 1,
                            high: 16,
                            second,
                        };
                        let at = [0, 1].map(|i| first[i] * 64 + far[0][i]);
                        self.luma::<16, 19, 17>(&source, at, place);
                        let far = far[0].map(|v| of_chroma(v as i16));
                        let at = [0, 1].map(|i| first[i] * 32 + far[i]);
                        self.chroma::<8>(&source, at, Place { high: 8, ..place });
                    }
                    How::Four if field == 0 => {
                        let source = self.source(side, false)?;
                        for (i, far) in far.into_iter().enumerate() {
                            let [x, y] = [i % 2, i / 2];
                            let place = Place {
                                x: x * 8,
                                y: y * 8,
                                step: 1,
                                high: 8,
                                second,
                            };
                            let part = [x, y].map(|v| v as i32);
                            let at = [0, 1].map(|k| first[k] * 64 + part[k] * 32 + far[k]);
                            self.luma::<8, 11, 9>(&source, at, place);
                            let far = far.map(|v| of_chroma(v as i16));
                            let at = [0, 1].map(|k| first[k] * 32 + part[k] * 16 + far[k]);
                            let place = Place {
                                x: x * 4,
                                y: y * 4,
                                high: 4,
                                ..place
                            };
                            self.chroma::<4>(&source, at, place);
                        }
                    }
                    How::One(_) | How::Four => {}
                    How::Fields => self.field_of::<16>(side, far[field * 2], [0, field], second)?,
                    How::FourFields => {
                        for x in 0..2 {
                            self.field_of::<8>(side, far[field * 2 + x], [x, field], second)?;
                        }
                    }
                }
                second = true;
            }
        }
        Some(())
    }
    /// The lines of a field, `W` samples of luma to each, from those of a field: which one says the line the
    /// first of them comes from.
    fn field_of<const W: usize>(
        &mut self,
        side: usize,
        far: [i32; 2],
        [x, field]: [usize; 2],
        second: bool,
    ) -> Option<()> {
        // (Between two lines means here between two of the same field.)
        let of = |line: i32, far: i32| {
            let at = line * 4 + far;
            ((at >> 2 & 1) as usize, (at >> 3) * 4 + (at & 3))
        };
        let first = [self.spot.column, self.spot.row].map(|v| v as i32);
        let (from, y) = of(first[1] * 16 + field as i32, far[1]);
        let source = self.source_field(side, from)?;
        let at = [first[0] * 64 + x as i32 * 32 + far[0], y];
        let place = Place {
            x: x * 8,
            y: field,
            step: 2,
            high: 8,
            second,
        };
        match W {
            16 => self.luma::<16, 19, 17>(&source, at, place),
            _ => self.luma::<8, 11, 9>(&source, at, place),
        }
        // (Chroma has half as many lines, but as many of either field: it keeps to the same one.)
        const DOWN: [i32; 16] = [0, 0, 1, 2, 4, 4, 5, 6, 2, 2, 3, 8, 6, 6, 7, 12];
        let down = (far[1] >> 4) * 8 + DOWN[far[1] as usize & 15];
        let (from, y) = of(first[1] * 8 + field as i32, down);
        let source = self.source_field(side, from)?;
        let across = of_chroma(far[0] as i16);
        let at = [first[0] * 32 + x as i32 * 16 + across, y];
        let place = Place {
            x: x * 4,
            high: 4,
            ..place
        };
        match W {
            16 => self.chroma::<8>(&source, at, place),
            _ => self.chroma::<4>(&source, at, place),
        }
        Some(())
    }
}
