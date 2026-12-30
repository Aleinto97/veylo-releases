//! Macroblocks of fields (10.3 and 10.4 of SMPTE ST 421): they are made like those of a picture of their
//! own, but from two fields, one of which has its lines between theirs.

use super::super::codes::{Bits, Damaged, Done};
use super::edges::Seen;
use super::header::{Kind, Taken};
use super::motion::{chosen, middle, step_from_one, step_from_two, together, turned, Far, Step};
use super::moves::Place;
use super::picture::{Maker, Square, Told};

/// How the motion of a neighbour that leads to one field becomes one that leads to the other, which is nearer
/// or farther: so many 256ths of it; short ones have another part than long ones. (Tables 113 to 115.)
#[derive(Clone, Copy)]
struct Zones {
    /// From one to the other that is linear.
    plain: i32,
    /// The way back: of short ones, and of others, and what is added to these.
    short: i32,
    long: i32,
    /// Where short ones end, across and down.
    ends: [i32; 2],
    more: [i32; 2],
}
/// By how far the frame is that it is made from.
type Table = [Zones; 4];
const fn zones(plain: i32, short: i32, long: i32, ends: [i32; 2], more: [i32; 2]) -> Zones {
    Zones {
        plain,
        short,
        long,
        ends,
        more,
    }
}
/// Of the first field of a frame.
const OF_FIRST: Table = [
    zones(128, 512, 219, [32, 8], [37, 10]),
    zones(192, 341, 236, [48, 12], [20, 5]),
    zones(213, 307, 242, [53, 13], [14, 4]),
    zones(224, 293, 245, [56, 14], [11, 3]),
];
/// Of the second one.
const OF_SECOND: Table = [
    zones(128, 512, 219, [32, 8], [37, 10]),
    zones(64, 1024, 204, [16, 4], [52, 13]),
    zones(43, 1536, 200, [11, 3], [56, 14]),
    zones(32, 2048, 198, [8, 2], [58, 15]),
];
/// Of the first one, for what comes from the frame after it: here the way from the same field to the other one
/// is the one in zones.
const BACKWARD: Table = [
    zones(171, 384, 230, [43, 11], [26, 7]),
    zones(205, 320, 239, [51, 13], [17, 4]),
    zones(219, 299, 244, [55, 14], [12, 3]),
    zones(228, 288, 246, [57, 14], [10, 3]),
];
/// A motion and where it leads.
#[derive(Clone, Copy, Default)]
struct To {
    far: Far,
    /// To the field that is not its own.
    other: bool,
}

impl Maker<'_> {
    pub fn told_field(&mut self, bits: &mut Bits, cut: bool) -> Done<Told> {
        let (picture, at, column) = (self.picture, self.spot.at, self.spot.column);
        let mut told = Told::nothing(self.usual());
        bits.fill();
        let codes = match picture.taken == Taken::Mixed {
            true => &self.tables.kinds_mixed,
            false => &self.tables.kinds,
        };
        let number = codes[picture.codes[2] & 7].read(bits)?;
        if number < 2 {
            told.own = 63;
            told.scale = self.scale(bits)?;
            told.foreseen = bits.flag();
            if number == 1 {
                told.these = self.blocks_of_fields(bits)?;
            }
            self.row[column] = Square {
                seen: Seen {
                    own: 63,
                    ..Seen::default()
                },
                ..Square::default()
            };
            return Ok(told);
        }
        let four = number > 5;
        let some = matches!(number, 4 | 5 | 7);
        // Which side it is taken from, or both; and whether nobody says how far.
        let (mut sides, mut direct, mut again) = ([true, false], false, false);
        if picture.kind == Kind::Between && !picture.special.of(at, bits) {
            sides = [false, true];
            if !four && bits.flag() {
                sides = [true; 2];
                direct = !bits.flag();
                again = !direct && bits.flag();
            }
        }
        self.row[column] = Square::default();
        if direct {
            self.foreseen_by_after_field();
        } else if four {
            let side = usize::from(sides[1]);
            let which = self.which_of_four(bits)?;
            for i in 0..4 {
                let to = self.motion_field(bits, side, Some(i), which >> (3 - i) & 1 > 0, cut)?;
                let square = &mut self.row[column];
                square.far[side][i] = to.far;
                square.other[side] |= u8::from(to.other) << i;
            }
        } else {
            let mut differs = matches!(number, 3 | 5);
            for side in (0..2).filter(|side| sides[*side]) {
                let to = self.motion_field(bits, side, None, differs, cut)?;
                self.all_of(side, to);
                differs = again;
            }
        }
        if picture.kind == Kind::Between && sides != [true; 2] {
            // The side it does not come from has what would have been foreseen there.
            let side = usize::from(sides[0]);
            let to = self.foreseen_field(side, None, cut).0;
            self.all_of(side, to);
        }
        if some {
            told.these = self.blocks_of_fields(bits)?;
            told.scale = self.scale(bits)?;
            told.shape = self.shape(bits)?;
        }
        match four {
            true => self.four_of_field(usize::from(sides[1])).ok_or(Damaged)?,
            false => {
                let mut second = false;
                for side in (0..2).filter(|side| sides[*side]) {
                    let square = self.row[column];
                    let (far, other) = (square.far[side][0], square.other[side] > 0);
                    let quarters = far.map(|v| i32::from(v) << u32::from(picture.in_halves()));
                    let chroma = self.in_one(side, quarters, other, second);
                    let seen = &mut self.row[column].seen;
                    seen.far = [far, far, far, far, chroma.ok_or(Damaged)?];
                    seen.other = if other { 31 } else { 0 };
                    second = true;
                }
            }
        }
        Ok(told)
    }
    fn all_of(&mut self, side: usize, to: To) {
        let square = &mut self.row[self.spot.column];
        square.far[side] = [to.far; 4];
        square.other[side] = if to.other { 15 } else { 0 };
    }

    /// The motion of a macroblock, or of one of its blocks.
    fn motion_field(
        &mut self,
        bits: &mut Bits,
        side: usize,
        block: Option<usize>,
        differs: bool,
        cut: bool,
    ) -> Done<To> {
        let picture = self.picture;
        let mut step = Step::default();
        if differs {
            step = match picture.both {
                true => {
                    let codes = &self.tables.motions_from_two[picture.codes[0] & 7];
                    step_from_two(bits, codes, picture.reach, picture.farther)?
                }
                false => {
                    let codes = &self.tables.motions_from_one[picture.codes[0] & 3];
                    let far = step_from_one(bits, codes, picture.reach, picture.farther)?;
                    Step {
                        far,
                        ..Step::default()
                    }
                }
            };
        }
        let (usual, least, [a, c]) = self.foreseen_field(side, block, cut);
        let which = usize::from(step.other);
        let mut to = [usual, least][which];
        if picture.kind == Kind::After {
            let near = [a, c].map(|near| near.map(|near| near[which]));
            let most = if picture.in_halves() { 16 } else { 32 };
            to.far = chosen(bits, to.far, near, most);
        }
        Ok(self.gone_from(to, step.far))
    }
    /// From one that is foreseen on: what goes too far begins again at the other end.
    fn gone_from(&self, to: To, by: Far) -> To {
        let picture = self.picture;
        let [across, down] = picture.reach;
        // (Of two fields each has half of the range. From the lower field to the upper one it lies a line
        // farther down.)
        let down = down - u32::from(picture.both);
        let less = i32::from(to.other && self.field == Some(1));
        let sum = |i: usize| i32::from(to.far[i]) + i32::from(by[i]);
        To {
            far: [
                turned(sum(0), across),
                turned(sum(1) - less, down) + less as i16,
            ],
            other: to.other,
        }
    }

    /// The table of one side of the picture, and whether it is the one for what comes after its first field.
    fn zones(&self, side: usize) -> (Zones, bool) {
        let picture = self.picture;
        let distance = match (picture.kind, &self.references[1]) {
            (Kind::Between, Some(after)) => {
                let before = (picture.front.place * after.distance) >> 8;
                if side == 0 {
                    before
                } else {
                    (after.distance - before - 1).max(0)
                }
            }
            _ => picture.front.distance,
        };
        let backward = side == 1 && !picture.second;
        // (Seen from the second field, what comes after it lies as what came before lies for the first one.)
        let table = match (side, picture.second) {
            (1, false) => &BACKWARD,
            (0, true) => &OF_SECOND,
            _ => &OF_FIRST,
        };
        (table[distance.clamp(0, 3) as usize], backward)
    }
    /// What is foreseen of a motion: that which leads to the field that more of its neighbours lead to, and
    /// that to the other one; and for each the motions of those above it and beside it, where there are both
    /// (10.3.5.4.3).
    #[allow(clippy::type_complexity)]
    fn foreseen_field(
        &self,
        side: usize,
        block: Option<usize>,
        cut: bool,
    ) -> (To, To, [Option<[Far; 2]>; 2]) {
        let picture = self.picture;
        let column = self.spot.column;
        let last = self.blocks[0] - 1;
        // Each with whether it leads to the other field; those that need no other picture are none, but they
        // are there.
        type Near = Option<Option<To>>;
        let of = |square: &Square, block: usize| -> Near {
            Some((square.seen.own == 0).then(|| To {
                far: square.far[side][block],
                other: square.other[side] >> block & 1 > 0,
            }))
        };
        let above = |column: usize, block: usize| match cut {
            true => None,
            false => of(&self.above[column], block),
        };
        let left = |block: usize| match column {
            0 => None,
            column => of(&self.row[column - 1], block),
        };
        let inside = |block: usize| of(&self.row[column], block);
        let [a, b, c] = match block {
            None | Some(0) => {
                let corner = match block {
                    None if column < last => above(column + 1, 2),
                    None if column > 0 => above(column - 1, 2),
                    None => None,
                    Some(_) if column > 0 => above(column - 1, 3),
                    Some(_) => above(column, 3),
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
        };
        let (zones, backward) = self.zones(side);
        let own = self.field.unwrap_or(0);
        // A motion as it would lead to its own field, and to the other one.
        let ways = |to: To| -> [Far; 2] {
            if !picture.both {
                return [to.far; 2];
            }
            // (One way is linear, the other one in zones: which is which depends on what lies nearer.)
            let linear = |far: Far| far.map(|v| ((i32::from(v) * zones.plain) >> 8) as i16);
            let zoned = |far: Far| self.zoned(far, &zones, own == 1 && backward);
            match (to.other, backward) {
                (false, false) => [to.far, linear(to.far)],
                (true, false) => [zoned(to.far), to.far],
                (false, true) => [to.far, zoned(to.far)],
                (true, true) => [linear(to.far), to.far],
            }
        };
        let near = match (a, c) {
            (Some(a), c) => [a, b.flatten(), c.flatten()],
            (None, Some(c)) => [None, None, c],
            (None, None) => [None; 3],
        };
        let all = near.map(|near| near.map(ways));
        let many = all.iter().flatten().count();
        let far = |which: usize| -> Far {
            let of = |i: usize| all[i].map_or([0; 2], |ways| ways[which]);
            match many {
                0 | 1 => all
                    .iter()
                    .flatten()
                    .next()
                    .map_or([0; 2], |ways| ways[which]),
                _ => [0, 1].map(|i| middle(of(0)[i], of(1)[i], of(2)[i])),
            }
        };
        let others = near.iter().flatten().filter(|to| to.other).count();
        // (Where it is all the same, the other field, which is nearer.)
        let most = match picture.both {
            true => many - others <= others,
            false => !picture.older,
        };
        let to = |other: bool| To {
            far: far(usize::from(other)),
            other,
        };
        let both = |near: Near| {
            let ways = near.flatten().map(ways)?;
            Some([ways[usize::from(most)], ways[usize::from(!most)]])
        };
        (to(most), to(!most), [both(a), both(c)])
    }
    /// The way that is not linear. `up`: it leads from the lower field to the upper one.
    fn zoned(&self, far: Far, zones: &Zones, up: bool) -> Far {
        let reach = self.picture.reach.map(|bits| 1 << (bits - 1));
        let of = |i: usize| -> i32 {
            let v = i32::from(far[i]);
            match v.abs() {
                far if far > [255, 63][i] => v,
                far if far < zones.ends[i] => (v * zones.short) >> 8,
                _ => ((v * zones.long) >> 8) + zones.more[i] * v.signum(),
            }
        };
        // (That lies a line farther down.)
        let (half, more) = (reach[1] / 2, i32::from(up));
        [
            of(0).clamp(-reach[0], reach[0] - 1) as i16,
            of(1).clamp(more - half, half - 1 + more) as i16,
        ]
    }
    /// Motions that nobody tells: that of the same macroblock of the same field in the picture after this one,
    /// in parts (figure 126).
    fn foreseen_by_after_field(&mut self) {
        let after = self
            .after
            .get(self.spot.column)
            .copied()
            .unwrap_or_default();
        let theirs = match (&self.references[1], self.field) {
            (Some(after), Some(field)) => after.halves[field],
            _ => false,
        };
        let (ours, place) = (self.picture.in_halves(), self.picture.front.place);
        for (side, by) in [place, place - 256].into_iter().enumerate() {
            let far = after.far[0].map(|v| {
                let v = (i32::from(v) << u32::from(theirs)) * by;
                (if ours { (v + 255) >> 9 } else { (v + 128) >> 8 }) as i16
            });
            self.all_of(
                side,
                To {
                    far,
                    other: after.other,
                },
            );
        }
    }
    /// Takes the four blocks of luma from where their motions lead, and chroma from where most of them do.
    fn four_of_field(&mut self, side: usize) -> Option<()> {
        let column = self.spot.column;
        let square = self.row[column];
        let (far, others) = (square.far[side], square.other[side]);
        let first = [column, self.spot.row].map(|v| v as i32 * 64);
        for (i, far) in far.into_iter().enumerate() {
            let other = others >> i & 1 > 0;
            let source = self.source(side, other)?;
            let [x, y] = [i % 2 * 8, i / 2 * 8];
            let down = i32::from(far[1]) + self.between_fields(other);
            let at = [
                first[0] + x as i32 * 4 + i32::from(far[0]),
                first[1] + y as i32 * 4 + down,
            ];
            let place = Place {
                x,
                y,
                step: 1,
                high: 8,
                second: false,
            };
            self.luma::<8, 11, 9>(&source, at, place);
        }
        // (Two and two: those to its own field.)
        let other = others.count_ones() > 2;
        let mut some = [[0; 2]; 4];
        let mut many = 0;
        for (i, far) in far.into_iter().enumerate() {
            if (others >> i & 1 > 0) == other {
                some[many] = far;
                many += 1;
            }
        }
        let chroma = self.far_of_chroma(together(&some[..many]).map(i32::from));
        let source = self.source(side, other)?;
        let down = self.between_fields(other);
        let at = [first[0] / 2 + chroma[0], first[1] / 2 + chroma[1] + down];
        let place = Place {
            x: 0,
            y: 0,
            step: 1,
            high: 8,
            second: false,
        };
        self.chroma::<8>(&source, at, place);
        let seen = &mut self.row[column].seen;
        let chroma = [chroma[0], chroma[1] + down].map(|v| v as i16);
        seen.far = [far[0], far[1], far[2], far[3], chroma];
        seen.other = others | u8::from(other) << 4;
        Some(())
    }
}
