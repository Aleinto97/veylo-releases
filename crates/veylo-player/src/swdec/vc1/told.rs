//! What is told of the macroblocks of pictures whose lines are of one moment, and where these come from
//! (tables 29 and 30 of SMPTE ST 421, and 8.3.5 and 8.4.5).

use super::super::codes::{Bits, Damaged, Done};
use super::edges::Seen;
use super::header::{Kind, Lines, Taken};
use super::looks::Shape;
use super::motion::*;
use super::moves::Place;
use super::picture::{Maker, Own, Square, Told};
use super::Moved;

/// Which blocks have coefficients, from the numbers of a code: the first one has its highest bit.
pub(super) fn turned_round(coded: u16) -> u8 {
    (coded as u8).reverse_bits() >> 2
}
impl Maker<'_> {
    /// How a motion differs from the one foreseen, in a picture without fields.
    fn step(&self, bits: &mut Bits) -> Done<Step> {
        let picture = self.picture;
        let codes = &self.tables.motions[picture.codes[0] & 3];
        let half = matches!(picture.taken, Taken::Halves | Taken::Middles);
        step(bits, codes, picture.reach, half)
    }
    fn blocks_with(&self, bits: &mut Bits) -> Done<u8> {
        bits.fill();
        let codes = &self.tables.blocks[self.picture.codes[1] & 3];
        Ok(turned_round(codes.read(bits)?))
    }
    /// How the blocks of a macroblock with coefficients are transformed, if it says so itself.
    pub fn shape(&self, bits: &mut Bits) -> Done<Option<Shape>> {
        match self.picture.parts {
            Some(_) => Ok(None),
            None => self.way.shape(bits).map(Some),
        }
    }
    /// The neighbours of a macroblock, or of one of its blocks: above it, above and to the right, and beside
    /// it. `cut`: nothing above belongs to it.
    #[inline(always)]
    fn neighbours(&self, side: usize, block: Option<usize>, cut: bool) -> [Option<Far>; 3] {
        let column = self.spot.column;
        let last = self.blocks[0] - 1;
        // (Those that need no other picture have none, which counts like one that goes nowhere.)
        let of = |square: &Square, block: usize| Some(square.far[side][block]);
        let inside = |block: usize| of(&self.row[column], block);
        let above = |column: usize, block: usize| match cut {
            true => None,
            false => of(&self.above[column], block),
        };
        let left = |block: usize| match column {
            0 => None,
            column => of(&self.row[column - 1], block),
        };
        // (At the end of the row that on the left, which is not there if it has but one.)
        let corner = match (column < last, column) {
            (true, _) => above(column + 1, 2),
            (false, 0) => None,
            (false, _) => above(column - 1, 3),
        };
        match block {
            None => [above(column, 2), corner, left(1)],
            Some(0) => {
                let corner = match column {
                    0 => above(0, 3),
                    column => above(column - 1, 3),
                };
                [above(column, 2), corner, left(1)]
            }
            Some(1) => {
                let corner = match column < last {
                    true => above(column + 1, 2),
                    false => above(column, 2),
                };
                [above(column, 3), corner, inside(0)]
            }
            Some(2) => [inside(0), inside(1), left(3)],
            Some(_) => [inside(1), inside(0), inside(2)],
        }
    }
    /// The motion of the macroblock at hand, or of one of its blocks, in a picture made from the one before
    /// it: that foreseen, or that of a neighbour, if the stream says so, and how far it is from there.
    #[inline(always)]
    fn motion(&self, bits: &mut Bits, block: Option<usize>, cut: bool, by: Far) -> Far {
        let near = self.neighbours(0, block, cut);
        let far = self.in_reach(foreseen(near), block);
        self.gone(chosen(bits, far, [near[0], near[2]], 32), by)
    }
    /// So far that something of the picture is still there.
    #[inline(always)]
    fn in_reach(&self, far: Far, block: Option<usize>) -> Far {
        let (row, column) = (self.spot.row, self.spot.column);
        let to = self.blocks.map(|many| many * 64);
        match block {
            None => pulled_back(far, [column * 64, row * 64], 16, to),
            Some(i) => {
                let at = [column * 64 + i % 2 * 32, row * 64 + i / 2 * 32];
                pulled_back(far, at, 8, to)
            }
        }
    }
    #[inline(always)]
    fn gone(&self, far: Far, by: Far) -> Far {
        let reach = self.picture.reach;
        [0, 1].map(|i| turned(i32::from(far[i]) + i32::from(by[i]), reach[i]))
    }

    /// Of a picture made from the one before it.
    pub fn told_after(&mut self, bits: &mut Bits, cut: bool, own: &Own) -> Done<Told> {
        let (picture, at) = (self.picture, self.spot.at);
        let four = picture.taken == Taken::Mixed && picture.special.of(at, bits);
        let skipped = picture.skipped.of(at, bits);
        if four {
            return self.told_four(bits, cut, skipped, own);
        }
        let column = self.spot.column;
        let mut told = Told::nothing(self.usual());
        let step = match skipped {
            true => Step::default(),
            false => self.step(bits)?,
        };
        let mut square = Square::default();
        if step.own {
            told.own = 63;
            square.seen.own = 63;
            self.row[column] = square;
            if step.more {
                told.foreseen = bits.flag();
                told.these = self.blocks_with(bits)?;
                told.scale = self.scale(bits)?;
            } else {
                told.scale = self.scale(bits)?;
                told.foreseen = bits.flag();
            }
            return Ok(told);
        }
        let far = self.motion(bits, None, cut, step.far);
        square.far[0] = [far; 4];
        if step.more {
            told.these = self.blocks_with(bits)?;
            told.scale = self.scale(bits)?;
            told.shape = self.shape(bits)?;
        }
        let chroma = self.in_one(0, far.map(i32::from), false, false);
        square.seen = Seen {
            far: [far, far, far, far, chroma.ok_or(Damaged)?],
            ..Seen::default()
        };
        self.row[column] = square;
        Ok(told)
    }
    /// One whose blocks of luma have a motion each.
    fn told_four(&mut self, bits: &mut Bits, cut: bool, skipped: bool, own: &Own) -> Done<Told> {
        let column = self.spot.column;
        self.row[column] = Square::default();
        let coded = if skipped { 0 } else { self.blocks_with(bits)? };
        let mut told = Told::nothing(self.usual());
        told.these = coded & 0b11_0000;
        let mut go = [[0; 2]; 4];
        let mut many = 0;
        for i in 0..4 {
            let step = match coded >> i & 1 > 0 {
                true => self.step(bits)?,
                false => Step::default(),
            };
            if step.own {
                told.own |= 1 << i;
                self.row[column].seen.own |= 1 << i;
            } else {
                let far = self.motion(bits, Some(i), cut, step.far);
                let square = &mut self.row[column];
                (square.far[0][i], square.seen.far[i]) = (far, far);
                go[many] = far;
                many += 1;
            }
            told.these |= u8::from(step.more) << i;
        }
        if many < 2 {
            told.own |= 0b11_0000;
            self.row[column].seen.own |= 0b11_0000;
        }
        if !skipped && (told.own > 0 || told.these > 0) {
            told.scale = self.scale(bits)?;
            if told.own > 0 && self.has_neighbours(told.own, own) {
                told.foreseen = bits.flag();
            }
            if told.these & !told.own > 0 {
                told.shape = self.shape(bits)?;
            }
        }
        // Where they come from.
        let source = self.source(0, false).ok_or(Damaged)?;
        let first = [column, self.spot.row].map(|v| v as i32 * 64);
        for i in (0..4).filter(|i| told.own >> i & 1 == 0) {
            let [x, y] = [i % 2 * 8, i / 2 * 8];
            let far = self.row[column].far[0][i].map(i32::from);
            let at = [
                first[0] + x as i32 * 4 + far[0],
                first[1] + y as i32 * 4 + far[1],
            ];
            let place = Place {
                x,
                y,
                step: 1,
                high: 8,
                second: false,
            };
            self.luma::<8, 11, 9>(&source, self.near(at, 16), place);
        }
        if many > 1 {
            let far = together(&go[..many]).map(i32::from);
            let far = self.far_of_chroma(far);
            let at = self.near([0, 1].map(|i| first[i] / 2 + far[i]), 8);
            let place = Place {
                x: 0,
                y: 0,
                step: 1,
                high: 8,
                second: false,
            };
            self.chroma::<8>(&source, at, place);
            self.row[column].seen.far[4] = [0, 1].map(|i| (at[i] - first[i] / 2) as i16);
        }
        Ok(told)
    }

    /// How far the same macroblock of the picture after this one goes.
    fn then(&self) -> Far {
        (self.after.get(self.spot.column)).map_or([0; 2], |moved| moved.far[0])
    }
    /// Of a picture between two others.
    pub fn told_between(&mut self, bits: &mut Bits, cut: bool) -> Done<Told> {
        let (picture, at, column) = (self.picture, self.spot.at, self.spot.column);
        let direct = picture.special.of(at, bits);
        let skipped = picture.skipped.of(at, bits);
        let mut told = Told::nothing(self.usual());
        let mut step = Step {
            more: !skipped,
            ..Step::default()
        };
        if !direct && !skipped {
            step = self.step(bits)?;
        }
        if step.own {
            told.own = 63;
            self.row[column] = Square {
                seen: Seen {
                    own: 63,
                    ..Seen::default()
                },
                ..Square::default()
            };
            if step.more {
                told.foreseen = bits.flag();
                told.these = self.blocks_with(bits)?;
                told.scale = self.scale(bits)?;
            } else {
                told.scale = self.scale(bits)?;
                told.foreseen = bits.flag();
            }
            return Ok(told);
        }
        let half = picture.taken != Taken::Quarters;
        let place = picture.front.place;
        let parts = parted(self.then(), place, half).map(|far| self.in_reach(far, None));
        let mut far = parts;
        let mut sides = [true; 2];
        if !direct {
            // (The nearer one has the shorter code.)
            let near = usize::from(place >= 128);
            sides = match (bits.flag(), near) {
                (false, near) => [near == 0, near == 1],
                (true, _) if bits.flag() => [true; 2],
                (true, near) => [near == 1, near == 0],
            };
            let mut by = [[0; 2]; 2];
            if sides == [true; 2] {
                // First the one after it.
                by[1] = step.far;
                if step.more && !skipped {
                    let other = self.step(bits)?;
                    if other.own {
                        return Err(Damaged);
                    }
                    (by[0], step.more) = (other.far, other.more);
                }
            } else {
                by[usize::from(sides[1])] = step.far;
            }
            for side in 0..2 {
                if sides[side] {
                    let near = self.neighbours(side, None, cut);
                    far[side] = self.gone(self.in_reach_between(foreseen(near)), by[side]);
                }
            }
        }
        self.row[column] = Square {
            far: far.map(|far| [far; 4]),
            ..Square::default()
        };
        if step.more && !skipped {
            told.these = self.blocks_with(bits)?;
            told.scale = self.scale(bits)?;
            told.shape = self.shape(bits)?;
        }
        let mut second = false;
        for side in 0..2 {
            if sides[side] {
                self.in_one(side, far[side].map(i32::from), false, second)
                    .ok_or(Damaged)?;
                second = true;
            }
        }
        Ok(told)
    }
    /// In the main profile what is foreseen here is pulled back as if everything had half its size.
    fn in_reach_between(&self, far: Far) -> Far {
        if self.plan.advanced {
            return self.in_reach(far, None);
        }
        let at = [self.spot.column * 32, self.spot.row * 32];
        pulled_back(far, at, 8, self.blocks.map(|many| many * 32))
    }

    /// What is noted of the row at hand for pictures that lie before this one.
    pub fn noted(&self) -> Vec<Moved> {
        let row = self.spot.row;
        let lines = self.picture.front.lines;
        (self.row.iter().enumerate())
            .map(|(column, square)| {
                let own = square.seen.own;
                let [a, b, c, d] = square.far[0];
                if lines == Lines::Woven {
                    let far = if own > 0 { [[0; 2]; 2] } else { [a, c] };
                    return Moved { far, other: false };
                }
                if own & 15 == 15 || own & 15 > 0 && (own & 15).count_ones() > 2 {
                    return Moved::default();
                }
                let (far, other) =
                    match [b, c, d] == [a; 3] && own == 0 && matches!(square.other[0], 0 | 15) {
                        true => (a, square.other[0] > 0),
                        false => {
                            // Those that lead to the field more of them lead to. (Where there are none all do.)
                            let all = [a, b, c, d];
                            let others = square.other[0].count_ones() > 2;
                            let mut some = [[0; 2]; 4];
                            let mut many = 0;
                            for (i, far) in all.into_iter().enumerate() {
                                if own >> i & 1 == 0 && (square.other[0] >> i & 1 > 0) == others {
                                    some[many] = far;
                                    many += 1;
                                }
                            }
                            (together(&some[..many]), others)
                        }
                    };
                let far = match self.plan.advanced || self.picture.kind != Kind::After {
                    true => far,
                    // (Here as if everything had half its size.)
                    false => {
                        let at = [column, row].map(|v| v as i32 * 8);
                        [0, 1].map(|i| {
                            let to = at[i] + i32::from(far[i] >> 2);
                            let most = self.blocks[i] as i32 * 8;
                            (i32::from(far[i]) - (to - to.clamp(-8, most)) * 4) as i16
                        })
                    }
                };
                Moved {
                    far: [far, [0; 2]],
                    other,
                }
            })
            .collect()
    }
}
impl Told {
    pub fn nothing(scale: super::blocks::Scale) -> Self {
        Self {
            own: 0,
            these: 0,
            scale,
            foreseen: false,
            shape: None,
            split: false,
        }
    }
}
