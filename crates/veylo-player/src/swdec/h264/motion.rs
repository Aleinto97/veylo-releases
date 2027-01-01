//! Where the parts of an inter macroblock come from (8.4.1), and the samples taken from there.

use super::super::rows::RowsMut;
use super::bits::{Damaged, Done};
use super::filter::Samples;
use super::frame::{field_of, Motion, Rows, NOBODY};
use super::inter::{chroma, luma, mix, weigh, Room, To, Weight};
use super::slice::{numbered, Lists, Reference, Slice, PLACES};
use crate::bitstream::h264_dpb::Part;

/// How a macroblock or a quarter of it is divided.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Shape {
    Whole,
    /// Two, one above the other.
    Rows,
    /// Two, side by side.
    Columns,
    Four,
}
/// A part of a macroblock, in blocks of 4 x 4: place and size.
type Blocks = (usize, usize, usize, usize);
impl Shape {
    /// The parts of a quarter.
    pub fn parts(self) -> &'static [Blocks] {
        match self {
            Self::Whole => &[(0, 0, 2, 2)],
            Self::Rows => &[(0, 0, 2, 1), (0, 1, 2, 1)],
            Self::Columns => &[(0, 0, 1, 2), (1, 0, 1, 2)],
            Self::Four => &[(0, 0, 1, 1), (1, 0, 1, 1), (0, 1, 1, 1), (1, 1, 1, 1)],
        }
    }
}

/// Beyond the slice or the picture, or not made yet.
const NOT_THERE: i8 = -2;
const WIDE: usize = 6;
/// The cell of a block: one column more to the left and to the right of the macroblock's own, and
/// one row above.
fn cell(bx: usize, by: usize) -> usize {
    (by + 1) * WIDE + bx + 1
}
/// Which of the sixteen blocks comes when.
const TURN: [u8; 16] = {
    let mut turn = [0; 16];
    let mut i = 0;
    while i < 16 {
        turn[PLACES[i].1 * 4 + PLACES[i].0] = i as u8;
        i += 1;
    }
    turn
};

/// The blocks of a part get one value: of `wide` (1, 2 or 4) by so many, from `first` on, the rows `apart`.
#[inline(always)]
pub(super) fn fill<T: Copy>(
    blocks: &mut [T],
    (first, apart): (usize, usize),
    (wide, high): (usize, usize),
    v: T,
) {
    let blocks = &mut blocks[first..];
    match wide {
        4 => RowsMut::<T, 4>::new(blocks, apart, high).for_each(|row| *row = [v; 4]),
        2 => RowsMut::<T, 2>::new(blocks, apart, high).for_each(|row| *row = [v; 2]),
        _ => RowsMut::<T, 1>::new(blocks, apart, high).for_each(|row| *row = [v; 1]),
    }
}

/// The cells of all of these, and of three more: what lies to the left of the line above each row of
/// blocks but the first, where that is another block than the one beside the row above (next to a
/// pair of the other kind).
const CELLS: usize = 5 * WIDE + 3;
const ASIDE: usize = 5 * WIDE;

/// What the blocks around a macroblock, and those of its own that are made, say of their motion, all
/// as if they had the kind of lines it has.
pub(super) struct Near {
    /// The entry of each list; -1 for none.
    refs: [[i8; CELLS]; 2],
    far: [[[i16; 2]; CELLS]; 2],
    /// How far from what was likely they were told to be, without the sign.
    told: [[[u8; 2]; CELLS]; 2],
    /// Told to be from an entry after the first one.
    later: [[bool; CELLS]; 2],
    /// The three cells aside count.
    aside: bool,
}
impl Default for Near {
    fn default() -> Self {
        Self {
            refs: [[NOT_THERE; CELLS]; 2],
            far: [[[0; 2]; CELLS]; 2],
            told: [[[0; 2]; CELLS]; 2],
            later: [[false; CELLS]; 2],
            aside: false,
        }
    }
}
impl Near {
    /// The context of an entry's first bin.
    pub fn later(&self, list: usize, bx: usize, by: usize) -> usize {
        let (later, at) = (&self.later[list], cell(bx, by));
        usize::from(later[at - 1]) + 2 * usize::from(later[at - WIDE])
    }
    /// Those of the block to the left and of the one above, together.
    pub fn told(&self, list: usize, bx: usize, by: usize) -> [u16; 2] {
        let (told, at) = (&self.told[list], cell(bx, by));
        [0, 1].map(|i| u16::from(told[at - 1][i]) + u16::from(told[at - WIDE][i]))
    }
    pub fn set_entry(&mut self, list: usize, (bx, by, wide, high): Blocks, entry: i8, later: bool) {
        let (at, size) = ((cell(bx, by), WIDE), (wide, high));
        if size == (4, 4) {
            // (No other part of the macroblock will look at this one.)
            self.refs[list][cell(0, 0)] = entry;
            return;
        }
        fill(&mut self.refs[list], at, size, entry);
        fill(&mut self.later[list], at, size, later);
        // (Others will say how far they are.)
        if entry < 0 {
            fill(&mut self.told[list], at, size, [0; 2]);
            fill(&mut self.far[list], at, size, [0; 2]);
        }
    }
    pub fn set_far(
        &mut self,
        list: usize,
        (bx, by, wide, high): Blocks,
        far: [i16; 2],
        told: [u8; 2],
    ) {
        let (at, size) = ((cell(bx, by), WIDE), (wide, high));
        if size != (4, 4) {
            fill(&mut self.far[list], at, size, far);
            fill(&mut self.told[list], at, size, told);
        }
    }

    /// Makes blocks of the other kind of lines what they would be of this kind (`field`: lines of a
    /// field): that has half as many, and its pictures are counted by twos (8.4.1.3.2).
    #[cold]
    fn convert(&mut self, field: bool, lists: usize, blocks: &[(usize, usize)]) {
        for list in 0..lists {
            for (_, cell) in blocks {
                let entry = &mut self.refs[list][*cell];
                let far = &mut self.far[list][*cell][1];
                let told = &mut self.told[list][*cell][1];
                if *entry < 0 {
                    continue;
                }
                if field {
                    *entry *= 2;
                    *far /= 2;
                    *told /= 2;
                } else {
                    // (Either field of the first picture is the first one.)
                    self.later[list][*cell] &= *entry > 1;
                    *entry /= 2;
                    *far = far.wrapping_mul(2);
                    *told *= 2;
                }
            }
        }
    }

    /// The cells to the left, above, and above to the right of a part (or, where that is not there,
    /// above to the left).
    fn around(&self, list: usize, bx: usize, by: usize, wide: usize) -> [usize; 3] {
        let at = cell(bx, by);
        let there = if by == 0 {
            self.refs[list][at - WIDE + wide] != NOT_THERE
        } else {
            bx + wide < 4 && TURN[(by - 1) * 4 + bx + wide] < TURN[by * 4 + bx]
        };
        let corner = if there {
            at - WIDE + wide
        } else if self.aside && bx == 0 && by > 0 {
            ASIDE + by - 1
        } else {
            at - WIDE - 1
        };
        [at - 1, at - WIDE, corner]
    }
    /// The middle one of the three around, or the only one that is from the same picture.
    pub fn likely(&self, list: usize, bx: usize, by: usize, wide: usize) -> [i16; 2] {
        let entry = self.refs[list][cell(bx, by)];
        self.expected(list, self.around(list, bx, by, wide), entry)
    }
    fn expected(&self, list: usize, around: [usize; 3], entry: i8) -> [i16; 2] {
        let refs = around.map(|at| self.refs[list][at]);
        let far = around.map(|at| self.far[list][at]);
        let same = refs.iter().filter(|r| **r == entry).count();
        if same == 1 {
            return refs
                .iter()
                .position(|r| *r == entry)
                .map_or([0; 2], |i| far[i]);
        }
        if refs[1] == NOT_THERE && refs[2] == NOT_THERE && refs[0] != NOT_THERE {
            return far[0];
        }
        [0, 1].map(|i| {
            let [a, b, c] = far.map(|far| far[i]);
            a.max(b).min(a.min(b).max(c))
        })
    }
    /// Of the first or second half of a macroblock: each prefers the neighbour on its own side.
    pub fn of_half(&self, shape: Shape, i: usize, list: usize) -> [i16; 2] {
        let (bx, by, wide) = match (shape, i) {
            (Shape::Rows, 1) => (0, 2, 4),
            (Shape::Rows, _) => (0, 0, 4),
            (Shape::Columns, 1) => (2, 0, 2),
            (Shape::Columns, _) => (0, 0, 2),
            _ => return self.likely(list, 0, 0, 4),
        };
        let around = self.around(list, bx, by, wide);
        let first = match (shape, i) {
            (Shape::Rows, 0) => 1,
            (Shape::Columns, 1) => 2,
            _ => 0,
        };
        let entry = self.refs[list][cell(bx, by)];
        if self.refs[list][around[first]] == entry {
            self.far[list][around[first]]
        } else {
            self.expected(list, around, entry)
        }
    }
}

/// Which lines the model of a direct macroblock has, against its own.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Lines {
    Same,
    /// Those of a frame, where it has those of a field.
    OfFrame,
    /// Those of a field, where it has those of a frame.
    OfField,
}
/// What a direct macroblock goes by: how one of the next picture moves, or two of them.
struct Model<'r> {
    by: Lines,
    /// For the upper two of its quarters, and for the lower two.
    motion: [&'r Motion; 2],
    /// Their row of blocks there, where it is not their own.
    rows: Option<[usize; 2]>,
}
impl<'r> Model<'r> {
    /// The block that tells the motion of one of a quarter: where the stream wants it so, the one in
    /// the corner of the macroblock tells that of all four.
    fn of(&self, quarter: usize, block: usize, inference: bool) -> (&'r Motion, usize) {
        let block = match self.rows {
            Some(rows) => rows[quarter / 2] * 4 + quarter % 2 * 3,
            None if inference => [0, 3, 12, 15][quarter],
            None => block,
        };
        (self.motion[quarter / 2], block)
    }
    /// That block hardly moves, against the first picture of its list.
    fn rests(&self, quarter: usize, block: usize, inference: bool) -> bool {
        let (other, block) = self.of(quarter, block, inference);
        let at = block / 8 * 2 + block % 4 / 2;
        let of = usize::from(other.refs[0][at] < 0);
        let far = other.far[of][block];
        other.refs[of][at] == 0 && far.iter().all(|v| (-1..=1).contains(v))
    }
}

impl<S: Samples, const FILM: bool> Slice<'_, '_, S, FILM> {
    /// Looks at the macroblocks around the one at hand.
    pub fn find_near(&mut self) {
        let around = self.around;
        let row = |theirs: usize| theirs * 4 + 3;
        if around.other_kind.is_none() {
            // Which of its cells the blocks of a neighbour are.
            let blocks = [(3, 6), (7, 12), (11, 18), (15, 24)];
            self.look(around.left, around.beside[0].0, &blocks);
        } else {
            for (cell, (at, theirs)) in [6, 12, 18, 24].into_iter().zip(around.beside) {
                self.look(true, at, &[(row(theirs), cell)]);
            }
        }
        self.look_up(around.up, around.above);
        self.look(around.up_right, around.across, &[(12, 5)]);
        let (at, theirs) = around.corner;
        self.look(around.up_left, at, &[(row(theirs), 0)]);
        self.near.aside = around.other_kind.is_some();
        if let Some(upper) = around.other_kind {
            let columns = self.maker.size.columns;
            let lower = self.y - self.maker.row;
            for row in 1..4 {
                // Beside the last line of the row above: of a half that is one of the lower field.
                let line = 4 * row - 1;
                let (at, line) = if self.field {
                    (upper + line / 8 * columns, line * 2 % 16)
                } else {
                    (upper + columns, (line + 16 * lower) / 2)
                };
                self.look(true, at, &[(line / 4 * 4 + 3, ASIDE + row - 1)]);
            }
        }
    }
    /// Puts blocks of a macroblock into their cells.
    #[inline(always)]
    fn look<const N: usize>(&mut self, there: bool, at: usize, blocks: &[(usize, usize); N]) {
        let lists = if self.is_b() { 2 } else { 1 };
        // (How far it was told to be only the arithmetic way asks for.)
        let told = self.arithmetic();
        let near = &mut self.near;
        let found = match there {
            true => self.maker.motion_of(at).zip(self.maker.mbs.get(at)),
            false => None,
        };
        let Some((motion, mb)) = found else {
            for list in 0..lists {
                for (_, cell) in blocks {
                    near.refs[list][*cell] = NOT_THERE;
                    near.far[list][*cell] = [0; 2];
                    near.told[list][*cell] = [0; 2];
                    near.later[list][*cell] = false;
                }
            }
            return;
        };
        for list in 0..lists {
            for (block, cell) in blocks {
                let block = block & 15;
                let quarter = block / 8 * 2 + block % 4 / 2;
                let entry = motion.refs[list][quarter];
                near.refs[list][*cell] = entry;
                near.far[list][*cell] = motion.far[list][block];
                if told {
                    near.told[list][*cell] = mb.told[list][block];
                    near.later[list][*cell] = entry > 0 && mb.direct >> quarter & 1 == 0;
                }
            }
        }
        if mb.field != self.field {
            near.convert(self.field, lists, blocks);
        }
    }
    /// The same for the lowest blocks of the one above.
    #[inline(always)]
    fn look_up(&mut self, there: bool, at: usize) {
        /// The four cells above the macroblock's own.
        fn above<T>(cells: &mut [T; CELLS]) -> &mut [T; 4] {
            cells[1..].first_chunk_mut().expect("a row")
        }
        let lists = if self.is_b() { 2 } else { 1 };
        let told = self.arithmetic();
        let near = &mut self.near;
        let found = match there {
            true => self.maker.motion_of(at).zip(self.maker.mbs.get(at)),
            false => None,
        };
        for list in 0..lists {
            let (refs, far) = (above(&mut near.refs[list]), above(&mut near.far[list]));
            let Some((motion, mb)) = found else {
                (*refs, *far) = ([NOT_THERE; 4], [[0; 2]; 4]);
                *above(&mut near.told[list]) = [[0; 2]; 4];
                *above(&mut near.later[list]) = [false; 4];
                continue;
            };
            let [.., a, b] = motion.refs[list];
            *refs = [a, a, b, b];
            *far = *motion.far[list].last_chunk().expect("a row");
            if told {
                *above(&mut near.told[list]) = *mb.told[list].last_chunk().expect("a row");
                let (a, b) = (a > 0 && mb.direct & 4 == 0, b > 0 && mb.direct & 8 == 0);
                *above(&mut near.later[list]) = [a, a, b, b];
            }
        }
        if found.is_some_and(|(_, mb)| mb.field != self.field) {
            near.convert(self.field, lists, &[(12, 1), (13, 2), (14, 3), (15, 4)]);
        }
    }

    /// The number of the picture an entry stands for.
    pub fn number(&self, list: usize, entry: i8) -> u32 {
        let entry = usize::try_from(entry).ok();
        let reference = entry.and_then(|i| self.lists()[list].get(i));
        reference.map_or(NOBODY, Reference::number)
    }

    /// A macroblock of a P slice that says nothing: as its neighbours move, unless one of them does
    /// not (8.4.1.1).
    pub fn go_as_skipped(&mut self) {
        let part = (0, 0, 4, 4);
        self.near.set_entry(0, part, 0, false);
        self.moves.refs[0] = [0; 4];
        self.moves.pictures[0] = [self.number(0, 0); 4];
        let [left, up, _] = self.near.around(0, 0, 0, 4);
        let still = |at: usize| {
            let entry = self.near.refs[0][at];
            entry == NOT_THERE || entry == 0 && self.near.far[0][at] == [0; 2]
        };
        let far = if still(left) || still(up) {
            [0; 2]
        } else {
            self.near.likely(0, 0, 0, 4)
        };
        self.set_far(0, part, far, [0; 2]);
    }

    /// The quarters whose bits are set go as the neighbours do, or as the picture after this one
    /// does (8.4.1.2).
    pub fn go_direct(&mut self, quarters: u8) -> Done {
        let after = self.lists()[1].first().ok_or(Damaged)?;
        let model = self.find_model(after)?;
        if self.job.header.direct_spatial_mv_pred_flag {
            self.go_as_near(quarters, &model, after.long);
            Ok(())
        } else {
            self.go_as_after(quarters, &model, after)
        }
    }
    /// The macroblock of the next picture that lies where the one at hand does (8.4.1.2.1).
    fn find_model<'r>(&self, after: &'r Reference<S>) -> Done<Model<'r>> {
        let frame = &after.frame;
        let of = |field: usize, row: usize| frame.motion(field, row).get(self.x).ok_or(Damaged);
        let same = |motion| Model {
            by: Lines::Same,
            motion: [motion; 2],
            rows: None,
        };
        let fields = frame.rows == Rows::Fields;
        if self.part != Part::Whole {
            // Which row of its field this is, and of which field its model is, if they are apart.
            let row = self.line / 16;
            let field = field_of(if self.field { self.part } else { after.part });
            if fields {
                return Ok(same(of(field, row)?));
            }
            let halves = [of(0, 2 * row)?, of(0, 2 * row + 1)?];
            if halves[0].field {
                return Ok(same(halves[field_of(self.part)]));
            }
            return Ok(Model {
                by: Lines::OfFrame,
                motion: halves,
                rows: Some([0, 2]),
            });
        }
        // Of two fields, the one that is shown nearer to this picture.
        let now = self.order();
        let [top, bottom] = after.orders.map(|order| order.abs_diff(now));
        let nearer = usize::from(top >= bottom);
        let (pair, half) = (self.y / 2, self.y % 2);
        let motion = if fields {
            of(nearer, pair)?
        } else {
            let own = of(0, self.y)?;
            if !own.field {
                return Ok(same(own));
            }
            of(0, 2 * pair + nearer)?
        };
        Ok(Model {
            by: Lines::OfField,
            motion: [motion; 2],
            rows: Some([2 * half, 2 * half + 1]),
        })
    }
    /// When the macroblock at hand is shown.
    fn order(&self) -> i32 {
        let [top, bottom] = self.maker.orders;
        self.part.order(top, bottom)
    }

    fn go_as_near(&mut self, quarters: u8, model: &Model, long: bool) {
        let mut entries = [-1i8; 2];
        let mut far = [[0i16; 2]; 2];
        for list in 0..2 {
            let around = self.near.around(list, 0, 0, 4);
            // The lowest of those that are any.
            let refs = around.map(|at| self.near.refs[list][at]);
            entries[list] = refs.into_iter().filter(|r| *r >= 0).min().unwrap_or(-1);
            if entries[list] >= 0 {
                far[list] = self.near.expected(list, around, entries[list]);
            }
        }
        let still = entries == [-1; 2];
        if still {
            entries = [0; 2];
        }
        let numbers = [0, 1].map(|list| self.number(list, entries[list]));
        // Where that picture hardly moves, neither does this one, if it is made from the first one of a list.
        let may_rest = !still && !long && entries.contains(&0) && far != [[0; 2]; 2];
        let parts: &[Blocks] = match quarters {
            15 if !may_rest => &[(0, 0, 4, 4)],
            _ => &[(0, 0, 2, 2), (2, 0, 2, 2), (0, 2, 2, 2), (2, 2, 2, 2)],
        };
        for (quarter, part) in parts.iter().enumerate() {
            if quarters >> quarter & 1 == 0 {
                continue;
            }
            for list in 0..2 {
                self.near.set_entry(list, *part, entries[list], false);
                let (at, size) = ((part.1 + part.0 / 2, 2), (part.2 / 2, part.3 / 2));
                fill(&mut self.moves.refs[list], at, size, entries[list]);
                fill(&mut self.moves.pictures[list], at, size, numbers[list]);
            }
            let inference = self.maker.inference;
            let set = |slice: &mut Self, part: Blocks| {
                let rests = may_rest && model.rests(quarter, part.1 * 4 + part.0, inference);
                for list in 0..2 {
                    let rests = rests && entries[list] == 0;
                    let far = if rests { [0; 2] } else { far[list] };
                    slice.set_far(list, part, far, [0; 2]);
                }
            };
            // (Often one block tells it for all four of a quarter.)
            if !may_rest || model.rows.is_some() || inference {
                set(self, *part);
                continue;
            }
            for (bx, by, ..) in Shape::Four.parts() {
                set(self, (part.0 + bx, part.1 + by, 1, 1));
            }
        }
        self.now.one = parts.len() == 1;
    }

    fn go_as_after(&mut self, quarters: u8, model: &Model, after: &Reference<S>) -> Done {
        let lists = self.lists();
        for quarter in (0..4).filter(|q| quarters >> q & 1 == 1) {
            let (qx, qy) = (quarter % 2 * 2, quarter / 2 * 2);
            let (other, corner) = model.of(quarter, qy * 4 + qx, self.maker.inference);
            let at = corner / 8 * 2 + corner % 4 / 2;
            let of = usize::from(other.refs[0][at] < 0);
            let intra = other.refs[of][at] < 0;
            // The entry that stands for the picture the other one was made from; for the frame that
            // field is of, or of that frame for the field whose lines these are.
            let from = other.pictures[of][at];
            let wanted = match model.by {
                Lines::Same => from,
                Lines::OfField => numbered(from >> 2, Part::Whole),
                Lines::OfFrame => numbered(from >> 2, self.part),
            };
            let entry = lists[0]
                .iter()
                .position(|r| !intra && r.number() == wanted)
                .unwrap_or(0);
            let before = lists[0].get(entry).ok_or(Damaged)?;
            let steps = if before.long {
                None
            } else {
                steps(self.order(), before.order(), after.order())
            };
            for (list, entry) in [entry as i8, 0].into_iter().enumerate() {
                self.near.set_entry(list, (qx, qy, 2, 2), entry, false);
                self.moves.refs[list][quarter] = entry;
                self.moves.pictures[list][quarter] = self.number(list, entry);
            }
            for (px, py, ..) in Shape::Four.parts() {
                let (bx, by) = (qx + px, qy + py);
                let (other, block) = model.of(quarter, by * 4 + bx, self.maker.inference);
                let mut whole = if intra { [0; 2] } else { other.far[of][block] };
                match model.by {
                    Lines::Same => {}
                    Lines::OfFrame => whole[1] /= 2,
                    Lines::OfField => whole[1] = whole[1].wrapping_mul(2),
                }
                let first = match steps {
                    Some(steps) => whole.map(|v| ((steps * i32::from(v) + 128) >> 8) as i16),
                    None => whole,
                };
                let second = [0, 1].map(|i| match steps {
                    Some(_) => first[i].wrapping_sub(whole[i]),
                    None => 0,
                });
                self.set_far(0, (bx, by, 1, 1), first, [0; 2]);
                self.set_far(1, (bx, by, 1, 1), second, [0; 2]);
            }
        }
        Ok(())
    }

    // -- samples ---------------------------------------------------------------------------------

    /// What each pair of entries of the lists is weighed with, where nearness says it (8.4.3).
    pub fn weigh(&self) -> Vec<Vec<Weight>> {
        if !self.is_b() || self.job.pps.weighted_bipred_idc != 2 {
            return Vec::new();
        }
        let [top, bottom] = self.maker.orders;
        let of = |(set, lists): (usize, &Lists<S>)| {
            // (The lists of a pair's macroblocks: in halves, and of the upper and the lower field.)
            let part = [self.part, Part::Top, Part::Bottom][set];
            let now = part.order(top, bottom);
            let weight = |one: &Reference<S>, two: &Reference<S>| {
                let near = if one.long || two.long {
                    None
                } else {
                    steps(now, one.order(), two.order())
                };
                let second = near
                    .map(|v| v >> 2)
                    .filter(|v| (-64..=128).contains(v))
                    .unwrap_or(32);
                Weight {
                    by: [64 - second, second],
                    offset: [0; 2],
                    shift: 5,
                }
            };
            let pairs = lists[0]
                .iter()
                .flat_map(|one| lists[1].iter().map(move |two| (one, two)));
            pairs.map(|(one, two)| weight(one, two)).collect()
        };
        self.job.lists.iter().enumerate().map(of).collect()
    }

    /// The samples of a quarter or less, or of all of them where they move as one.
    pub fn take_quarters(&mut self, shapes: &[Shape; 4]) {
        let m = &self.moves;
        let one = |list: usize| {
            m.refs[list] == [m.refs[list][0]; 4] && m.far[list] == [m.far[list][0]; 16]
        };
        if self.now.one || one(0) && one(1) {
            self.now.one = true;
            return self.take(0, 0, 4, 4);
        }
        for (quarter, shape) in shapes.iter().enumerate() {
            let (qx, qy) = (quarter % 2 * 2, quarter / 2 * 2);
            let at = qy * 4 + qx;
            let same = |list: usize| {
                let far = &self.moves.far[list];
                far[at] == far[at + 1] && far[at] == far[at + 4] && far[at] == far[at + 5]
            };
            let shape = if same(0) && same(1) {
                Shape::Whole
            } else {
                self.now.small = true;
                *shape
            };
            for (px, py, wide, high) in shape.parts() {
                self.take(qx + px, qy + py, *wide, *high);
            }
        }
    }

    /// The samples of a part, `wide` x `high` blocks from (`bx`, `by`) on.
    pub fn take(&mut self, bx: usize, by: usize, wide: usize, high: usize) {
        let part = (bx, by, wide, high);
        let quarter = by / 2 * 2 + bx / 2;
        let refs = [self.moves.refs[0][quarter], self.moves.refs[1][quarter]];
        let lists = self.lists();
        let of = |list: usize| {
            let from = lists[list].get(usize::try_from(refs[list]).ok()?)?;
            Some((from, self.moves.far[list][by * 4 + bx].map(i32::from)))
        };
        let from = [of(0), of(1)];
        let ahead = cfg!(target_arch = "x86_64") && !S::SMALL && FILM;
        if ahead && (bx, by) == (0, 0) && self.part == Part::Whole {
            for (from, far) in from.into_iter().flatten() {
                let at = [self.x * 16, self.line].map(|v| v as i32);
                let at = [at[0] + (far[0] >> 2), at[1] + (far[1] >> 2)];
                from.frame.fetch(self.x, at);
            }
        }
        let mut room = self.room.take().unwrap_or_else(|| Box::new(Room::new()));
        let weighed = self.is_weighed(refs);
        match from {
            [Some(one), Some(two)] if weighed => {
                self.take_from(one, part, &mut room, Some(false));
                self.take_from(two, part, &mut room, None);
            }
            [one, two] => {
                let mut there = false;
                for from in [one, two].into_iter().flatten() {
                    self.take_from(from, part, &mut room, Some(there));
                    there = true;
                }
            }
        }
        if weighed {
            self.weigh_part(refs, part, &room);
        }
        self.room = Some(room);
    }
    /// The same from one picture, so many quarters of a sample away. `second`: it goes to its place, where there is
    /// another one already (what is left is the mean) or none; or it is kept by itself for now (`None`).
    #[inline(always)]
    fn take_from(
        &mut self,
        (from, far): (&Reference<S>, [i32; 2]),
        part: Blocks,
        room: &mut Room<S>,
        second: Option<bool>,
    ) {
        let (bx, by, wide, high) = part;
        let Room { work, apart } = room;
        let (full, planes) = (self.full(), self.maker.size.planes);
        let (x, line, first, step) = (self.x, self.line, self.first, self.step);
        let ([wide_c, high_c], top) = (self.side(1), self.maker.top);
        let (mut outs, step, second, kept) = match second {
            Some(second) => {
                let planes = self.maker.band.planes.each_mut();
                (planes.map(|plane| &mut plane[..]), step, second, false)
            }
            None => (
                apart.each_mut().map(|plane| &mut plane[..]),
                [16; 3],
                false,
                true,
            ),
        };
        let mut to = |c: usize, [nx, ny]: [usize; 2]| {
            let at = first[c] + by * ny * step[c] + bx * nx;
            &mut std::mem::take(&mut outs[c])[if kept { 0 } else { at }..]
        };
        // Luma, and planes that are made like it.
        for c in 0..if full { planes } else { 1 } {
            let place = [x * 16 + bx * 4, line + by * 4].map(|v| v as i32 * 4);
            let at = (place[0] + far[0], place[1] + far[1]);
            let to = To::new([to(c, [4; 2])], step[c], second, top[usize::from(c > 0)]);
            luma(from, c, at, (wide * 4, high * 4), to, work);
        }
        if full || planes == 1 {
            return;
        }
        let (nx, ny) = (wide_c / 4, high_c / 4);
        let place = [x * wide_c + bx * nx, line * high_c / 16 + by * ny].map(|v| v as i32 * 8);
        // The chroma of one field lies elsewhere than that of the other (table 8-10). And where it has as many
        // lines as luma, quarters of them are two eighths.
        let down = match (high_c, from.part, self.part) {
            (16, ..) => far[1] * 2,
            (_, Part::Top, Part::Bottom) => far[1] + 2,
            (_, Part::Bottom, Part::Top) => far[1] - 2,
            _ => far[1],
        };
        let at = (place[0] + far[0], place[1] + down);
        let to = To::new([to(1, [nx, ny]), to(2, [nx, ny])], step[1], second, top[1]);
        chroma(from, at, (wide * nx, high * ny), to, work);
    }

    /// Whether any plane of a part made of these entries of the lists is weighed otherwise than all are.
    #[inline(always)]
    fn is_weighed(&self, refs: [i8; 2]) -> bool {
        // (Most entries weigh as much as any: only a few pictures of a list are fainter than others.)
        let odd = |list: usize| {
            let entry = refs[list].max(0) as u32 >> u32::from(self.field);
            refs[list] >= 0 && self.odd[list] >> (entry & 31) & 1 == 1
        };
        let near = refs[0] >= 0 && refs[1] >= 0 && !self.weights.is_empty();
        near || odd(0) || odd(1)
    }
    /// Which entries of either list have a weight of their own in any plane: a bit for each.
    pub fn odd_weights(&self) -> [u32; 2] {
        let Some(table) = &self.job.header.pred_weight_table else {
            return [0; 2];
        };
        let (luma, chroma) = (
            1 << table.luma_log2_weight_denom,
            1 << table.chroma_log2_weight_denom,
        );
        [0, 1].map(|list| {
            let of_luma = table.luma_weight[list].iter().zip(&table.luma_offset[list]);
            let luma = of_luma.map(|(by, offset)| i32::from(*by) != luma || *offset != 0);
            let of_chroma = table.chroma_weight[list]
                .iter()
                .zip(&table.chroma_offset[list]);
            let chroma = of_chroma.map(|(by, offset)| {
                by.iter().any(|by| i32::from(*by) != chroma) || *offset != [0; 2]
            });
            let odd = luma.zip(chroma).take(32).enumerate();
            odd.fold(0, |all, (i, (luma, chroma))| {
                all | u32::from(luma || chroma) << i
            })
        })
    }
    /// Weighs a part where it stands; or two, the second of which was kept by itself.
    #[inline(never)]
    fn weigh_part(&mut self, refs: [i8; 2], (bx, by, wide, high): Blocks, room: &Room<S>) {
        for c in 0..self.maker.size.planes {
            let [nx, ny] = self.side(c).map(|side| side / 4);
            let (size, top) = ((wide * nx, high * ny), self.maker.top[usize::from(c > 0)]);
            let (stride, weight) = (self.step[c], self.weight(refs, c));
            let out = &mut self.maker.band.planes[c][self.first[c] + by * ny * stride + bx * nx..];
            match weight {
                Weighed::Both(weight) => mix(out, stride, &room.apart[c], size, &weight, top),
                Weighed::One(weight) => weigh(out, stride, size, weight, top),
                Weighed::No => {}
            }
        }
    }
    /// The weights of a part made of these entries of the lists, in plane `c`: as the slice says it, or as near as
    /// each is.
    fn weight(&self, refs: [i8; 2], c: usize) -> Weighed {
        let table = self.job.header.pred_weight_table.as_ref();
        let deeper = self.maker.depth[usize::from(c > 0)] - 8;
        let said = |list: usize| -> Option<(i32, i32, u32)> {
            // (Both fields of a picture have one weight in a pair.)
            let entry = usize::try_from(refs[list]).ok()?;
            let (table, i) = (table?, entry >> u32::from(self.field));
            let (by, offset, shift) = if c == 0 {
                let (by, offset) = (&table.luma_weight[list], &table.luma_offset[list]);
                (*by.get(i)?, *offset.get(i)?, table.luma_log2_weight_denom)
            } else {
                let (by, offset) = (&table.chroma_weight[list], &table.chroma_offset[list]);
                let (by, offset) = (by.get(i)?[c - 1], offset.get(i)?[c - 1]);
                (by, offset, table.chroma_log2_weight_denom)
            };
            Some((i32::from(by), i32::from(offset) << deeper, shift))
        };
        if refs[0] < 0 || refs[1] < 0 {
            let one = said(usize::from(refs[0] < 0));
            return one.map_or(Weighed::No, Weighed::One);
        }
        let both = match (said(0), said(1)) {
            (Some(a), Some(b)) => Some(Weight {
                by: [a.0, b.0],
                offset: [a.1, b.1],
                shift: a.2,
            }),
            _ => {
                let pair = refs[0] as usize * self.lists()[1].len() + refs[1] as usize;
                let weights = self.weights.get(self.set);
                weights.and_then(|weights| weights.get(pair)).copied()
            }
        };
        // (Alike: that is their mean.)
        Weighed::Both(both.unwrap_or(Weight {
            by: [1; 2],
            offset: [0; 2],
            shift: 0,
        }))
    }
}

/// How what is taken from other pictures counts in one plane.
#[derive(Clone, Copy)]
enum Weighed {
    /// As it is, and two blocks alike.
    No,
    /// The one there is.
    One((i32, i32, u32)),
    Both(Weight),
}
/// How far the picture `now` lies between two others, in 256ths (8.4.1.2.3); none for two of the
/// same time.
fn steps(now: i32, before: i32, after: i32) -> Option<i32> {
    let near = |a: i32, b: i32| a.saturating_sub(b).clamp(-128, 127);
    let (part, all) = (near(now, before), near(after, before));
    if all == 0 {
        return None;
    }
    let each = (16_384 + (all / 2).abs()) / all;
    Some(((part * each + 32) >> 6).clamp(-1024, 1023))
}
