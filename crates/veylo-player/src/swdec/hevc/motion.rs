//! Where the blocks of a picture are taken from (8.5.3.2): as a block beside them, or one of the
//! picture before, or somewhat further than that.

use std::sync::Arc;

use super::super::bands::Frame;
use super::picture::{Kind, Maker};
use super::tables::ORDER;

/// How a block moves: for each list how far, in quarters of a sample, and from which entry of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub(super) struct Motion {
    pub far: [[i16; 2]; 2],
    /// -1 for none.
    pub refs: [i8; 2],
    /// Which picture that is ([`Reference::seat`]).
    pub seats: [u8; 2],
}
/// Which picture a block is made from: none.
const NOBODY: u8 = u8::MAX;
impl Motion {
    /// Of one that needs no other picture.
    pub const NONE: Self = Self {
        far: [[0; 2]; 2],
        refs: [-1; 2],
        seats: [NOBODY; 2],
    };
    fn is_none(&self) -> bool {
        self.refs == [-1; 2]
    }
    /// Whether another one is so different that the edge between two such blocks shows.
    fn is_apart(&self, other: &Self) -> bool {
        let (p, q) = (self, other);
        if p == q {
            return false;
        }
        let far = |a: [i16; 2], b: [i16; 2]| {
            let by = |i: usize| (i32::from(a[i]) - i32::from(b[i])).abs() >= 4;
            by(0) | by(1)
        };
        let two = |m: &Motion| m.refs[0] >= 0 && m.refs[1] >= 0;
        match (two(p), two(q)) {
            (true, true) => {
                let straight =
                    p.seats == q.seats && !far(p.far[0], q.far[0]) && !far(p.far[1], q.far[1]);
                let crossed = p.seats[0] == q.seats[1]
                    && p.seats[1] == q.seats[0]
                    && !far(p.far[0], q.far[1])
                    && !far(p.far[1], q.far[0]);
                !straight && !crossed
            }
            (false, false) => {
                let [a, b] = [p, q].map(|m| usize::from(m.refs[0] < 0));
                p.seats[a] != q.seats[b] || far(p.far[a], q.far[b])
            }
            _ => true,
        }
    }
}

/// How the blocks of 4 x 4 of a row move, after those of the lowest line above it. Most blocks are
/// larger than that, so each of these names an entry of a list.
#[derive(Default)]
pub(super) struct Moves {
    /// The first entry is for those that do not move at all.
    pub cells: Vec<u16>,
    list: Vec<Motion>,
    /// The list of the row before, for its room.
    old: Vec<Motion>,
}
impl Moves {
    /// Nothing moves in any of so many blocks.
    pub fn clear(&mut self, blocks: usize) {
        self.cells.clear();
        self.cells.resize(blocks, 0);
        self.list.clear();
        self.list.push(Motion::NONE);
    }
    /// Adds a motion, and says which entry it is.
    pub fn add(&mut self, motion: Motion) -> u16 {
        // (Even a row 16384 samples wide has half as many blocks at most.)
        let Ok(entry) = u16::try_from(self.list.len()) else {
            return 0;
        };
        self.list.push(motion);
        entry
    }
    #[inline(always)]
    pub fn get(&self, block: usize) -> Option<&Motion> {
        let entry = usize::from(*self.cells.get(block)?);
        if entry == 0 {
            return None;
        }
        self.list.get(entry)
    }
    /// Whether two blocks move so differently that their edge shows.
    #[inline(always)]
    pub fn apart(&self, p: usize, q: usize) -> bool {
        let [p, q] = [p, q].map(|block| usize::from(self.cells[block]));
        p != q && self.list[p].is_apart(&self.list[q])
    }
    /// The next row begins: of this one, only the `wide` blocks from `from` on are still asked for.
    pub fn next_row(&mut self, from: usize, wide: usize) {
        std::mem::swap(&mut self.list, &mut self.old);
        self.list.clear();
        self.list.push(Motion::NONE);
        let (mut last, mut entry) = (0, 0);
        for i in 0..wide {
            let old = self.cells[from + i];
            if old != last {
                (last, entry) = (old, 0);
                if old != 0 {
                    entry = self.add(self.old[usize::from(old)]);
                }
            }
            self.cells[i] = entry;
        }
        self.cells[wide..].fill(0);
    }
}

/// What a picture notes of the block at every sixteenth sample, for the pictures made after it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Moved {
    far: [[i16; 2]; 2],
    /// How much later than the picture it is taken from this one is shown, for each list.
    later: [i8; 2],
    /// Whether it is taken from that list at all, and whether from a picture kept for long.
    from: [bool; 2],
    long: [bool; 2],
}
impl Moved {
    const NONE: Self = Self {
        far: [[0; 2]; 2],
        later: [0; 2],
        from: [false; 2],
        long: [false; 2],
    };
}
/// Those of a row of coding tree blocks; none where nothing moves.
pub(super) type Notes = Option<Box<[Moved]>>;

/// A picture others are made from.
pub(super) struct Reference<K: Kind> {
    pub frame: Arc<Frame<K::S, Notes>>,
    /// When it is shown, against the others.
    pub order: i32,
    /// Kept for long: how far away it is means nothing.
    pub long: bool,
    /// Its number among those the picture is made from.
    pub seat: u8,
}
pub(super) type Lists<K> = [Vec<Reference<K>>; 2];

/// A block, by its place and size in luma, and which one of its coding block it is.
#[derive(Clone, Copy, Debug)]
pub(super) struct Part {
    pub x: i32,
    pub y: i32,
    pub wide: i32,
    pub high: i32,
    pub number: usize,
}

/// How far apart two pictures are, as far as anybody asks.
fn apart(a: i32, b: i32) -> i32 {
    a.wrapping_sub(b).clamp(-128, 127)
}
/// A motion over `from` pictures drawn out, or in, to one over `to` of them.
fn scaled(far: [i16; 2], from: i32, to: i32) -> [i16; 2] {
    if from == 0 {
        return far;
    }
    let tx = (16384 + (from.abs() >> 1)) / from;
    let by = ((to * tx + 32) >> 6).clamp(-4096, 4095);
    far.map(|v| {
        let v = by * i32::from(v);
        let v = v.signum() * ((v.abs() + 127) >> 8);
        v.clamp(-32768, 32767) as i16
    })
}

impl<K: Kind> Maker<'_, K> {
    /// How the block at a place of luma moves, if it is made already (at `now` in the coding tree
    /// block at hand) and moves at all.
    fn moves_at(&self, x: i32, y: i32, now: u8) -> Option<&Motion> {
        if !self.made(x, y, now) {
            return None;
        }
        self.motion_at(x, y)
    }
    fn motion_at(&self, x: i32, y: i32) -> Option<&Motion> {
        let row = ((y - self.y0) >> 2) + 1;
        let at = row as usize * self.w4 + (x >> 2) as usize;
        self.own.moves.get(at)
    }
    /// The same for a neighbour of a part of the coding block at hand, which may be another part of
    /// it (6.4.2).
    fn beside(&self, part: &Part, x: i32, y: i32, now: u8) -> Option<&Motion> {
        let cu = &self.cu;
        let size = 1 << cu.log2;
        let own = x >= cu.x && y >= cu.y && x < cu.x + size && y < cu.y + size;
        if !own {
            return self.moves_at(x, y, now);
        }
        let quarters = part.wide * 2 == size && part.high * 2 == size;
        if quarters && part.number == 1 && cu.y + part.high <= y && cu.x + part.wide > x {
            return None;
        }
        self.motion_at(x, y)
    }
    fn now(&self, x: i32, y: i32) -> u8 {
        ORDER[(y - self.y0) as usize >> 2 & 15][(x - self.x0) as usize >> 2 & 15]
    }

    /// As the `which`th of the blocks around it (8.5.3.2.2).
    pub fn merged(&self, part: &Part, which: usize) -> Motion {
        let cu = &self.cu;
        let level = self.pps.log2_parallel_merge_level_minus2 + 2;
        let mut p = *part;
        // The parts of a small one all go by the same list.
        let together = level > 2 && cu.log2 == 3;
        if together {
            p = Part {
                x: cu.x,
                y: cu.y,
                wide: 8,
                high: 8,
                number: 0,
            };
        }
        let mut found = self.nth_neighbour(&p, which, level, together);
        // Too small a block is taken from one picture only.
        if part.wide + part.high == 12 && found.refs[0] >= 0 && found.refs[1] >= 0 {
            found.refs[1] = -1;
            found.far[1] = [0; 2];
            found.seats[1] = NOBODY;
        }
        found
    }
    fn nth_neighbour(&self, p: &Part, which: usize, level: u32, together: bool) -> Motion {
        let now = self.now(p.x, p.y);
        let (right, below) = (p.x + p.wide, p.y + p.high);
        let shape = if together { (1, 1) } else { self.cu.parts };
        // One that is worked out at the same time cannot be asked.
        let ask = |x: i32, y: i32| {
            if p.x >> level == x >> level && p.y >> level == y >> level {
                return None;
            }
            self.beside(p, x, y, now)
        };
        let mut list = [Motion::NONE; 5];
        let mut count = 0;
        macro_rules! add {
            ($it:expr) => {
                list[count] = $it;
                if count == which {
                    return list[count];
                }
                count += 1;
            };
        }
        // (The second of two halves would be the first one's like, and both one block.)
        let left = match shape {
            (2, _) if p.number == 1 && shape.1 == 1 => None,
            _ => ask(p.x - 1, below - 1),
        };
        if let Some(m) = left {
            add!(*m);
        }
        let up = match shape {
            (1, 2) if p.number == 1 => None,
            _ => ask(right - 1, p.y - 1),
        };
        if let Some(m) = up.filter(|m| Some(*m) != left) {
            add!(*m);
        }
        if let Some(m) = ask(right, p.y - 1).filter(|m| Some(*m) != up) {
            add!(*m);
        }
        if let Some(m) = ask(p.x - 1, below).filter(|m| Some(*m) != left) {
            add!(*m);
        }
        if count < 4 {
            let corner = ask(p.x - 1, p.y - 1);
            if let Some(m) = corner.filter(|m| Some(*m) != left && Some(*m) != up) {
                add!(*m);
            }
        }
        let slice = self.slice();
        let header = &slice.header;
        let most = 5 - header.five_minus_max_num_merge_cand as usize;
        let both = header.slice_type.is_b();
        if count < most && header.slice_temporal_mvp_enabled_flag {
            let mut m = Motion::NONE;
            for list in 0..1 + usize::from(both) {
                if let Some(far) = self.earlier(p, list, 0) {
                    m.far[list] = far;
                    m.refs[list] = 0;
                    m.seats[list] = slice.lists[list][0].seat;
                }
            }
            if !m.is_none() {
                add!(m);
            }
        }
        if both && count > 1 && count < most {
            const PAIRS: [(usize, usize); 12] = [
                (0, 1),
                (1, 0),
                (0, 2),
                (2, 0),
                (1, 2),
                (2, 1),
                (0, 3),
                (3, 0),
                (1, 3),
                (3, 1),
                (2, 3),
                (3, 2),
            ];
            let some = count;
            for (one, two) in &PAIRS[..some * (some - 1)] {
                let (one, two) = (list[*one], list[*two]);
                if one.refs[0] < 0 || two.refs[1] < 0 {
                    continue;
                }
                let order = |list: usize, entry: i8| slice.lists[list][entry as usize].order;
                let same = order(0, one.refs[0]) == order(1, two.refs[1]);
                if same && one.far[0] == two.far[1] {
                    continue;
                }
                add!(Motion {
                    far: [one.far[0], two.far[1]],
                    refs: [one.refs[0], two.refs[1]],
                    seats: [one.seats[0], two.seats[1]],
                });
                if count == most {
                    break;
                }
            }
        }
        // And if that is not enough, they stand still.
        let entries = match both {
            true => slice.lists[0].len().min(slice.lists[1].len()),
            false => slice.lists[0].len(),
        };
        let entry = which.saturating_sub(count);
        let entry = if entry < entries { entry } else { 0 };
        let mut still = Motion::NONE;
        for list in 0..1 + usize::from(both) {
            still.refs[list] = entry as i8;
            still.seats[list] = slice.lists[list][entry].seat;
        }
        still
    }

    /// How the block moves that was there in an earlier picture, drawn out to the entry of the list
    /// (8.5.3.2.8).
    fn earlier(&self, p: &Part, list: usize, entry: usize) -> Option<[i16; 2]> {
        let (right, below) = (p.x + p.wide, p.y + p.high);
        let inside = below < self.high && right < self.wide;
        if inside && p.y >> self.ctb == below >> self.ctb {
            if let Some(far) = self.earlier_at(right, below, list, entry) {
                return Some(far);
            }
        }
        let (x, y) = (p.x + (p.wide >> 1), p.y + (p.high >> 1));
        self.earlier_at(x, y, list, entry)
    }
    fn earlier_at(&self, x: i32, y: i32, list: usize, entry: usize) -> Option<[i16; 2]> {
        let slice = self.slice();
        let header = &slice.header;
        let from = usize::from(!header.collocated_from_l0_flag);
        let picture = slice.lists[from].get(header.collocated_ref_idx as usize)?;
        let row = (y >> self.ctb) as usize;
        let notes = picture.frame.note(row).as_ref()?;
        let line = (y - ((row as i32) << self.ctb)) >> 4;
        let moved = notes.get(line as usize * self.w16 + (x >> 4) as usize)?;
        let which = match moved.from {
            [false, false] => return None,
            [true, false] => 0,
            [false, true] => 1,
            [true, true] if slice.nothing_later => list,
            [true, true] => usize::from(header.collocated_from_l0_flag),
        };
        let to = &slice.lists[list][entry];
        if to.long != moved.long[which] {
            return None;
        }
        let far = moved.far[which];
        let (from, to_far) = (i32::from(moved.later[which]), apart(self.order, to.order));
        if to.long || from == to_far {
            return Some(far);
        }
        Some(scaled(far, from, to_far))
    }

    /// How far a block is likely to be moved from the entry of a list: the first or the second guess
    /// (8.5.3.2.6).
    pub fn likely(&self, p: &Part, list: usize, entry: usize, second: bool) -> [i16; 2] {
        let slice = self.slice();
        let lists = &slice.lists;
        let to = &lists[list][entry];
        let now = self.now(p.x, p.y);
        let (right, below) = (p.x + p.wide, p.y + p.high);
        // Taken from the same picture, whichever list it is in.
        let same = |m: &Motion| {
            [list, 1 - list].into_iter().find_map(|l| {
                let entry = usize::try_from(m.refs[l]).ok()?;
                (lists[l].get(entry)?.order == to.order).then_some(m.far[l])
            })
        };
        // Or from another one, and drawn out to this.
        let other = |m: &Motion| {
            [list, 1 - list].into_iter().find_map(|l| {
                let from = lists[l].get(usize::try_from(m.refs[l]).ok()?)?;
                if from.long != to.long {
                    return None;
                }
                let far = m.far[l];
                if from.long || from.order == to.order {
                    return Some(far);
                }
                let (from, to) = (apart(self.order, from.order), apart(self.order, to.order));
                Some(scaled(far, from, to))
            })
        };
        let left = [
            self.beside(p, p.x - 1, below, now),
            self.beside(p, p.x - 1, below - 1, now),
        ];
        let some_left = left.iter().any(Option::is_some);
        let left = left.into_iter().flatten();
        let mut a = left
            .clone()
            .find_map(same)
            .or_else(|| left.clone().find_map(other));
        let up = [
            self.beside(p, right, p.y - 1, now),
            self.beside(p, right - 1, p.y - 1, now),
            self.beside(p, p.x - 1, p.y - 1, now),
        ];
        let up = up.into_iter().flatten();
        let mut b = up.clone().find_map(same);
        if !some_left {
            if b.is_some() {
                a = b;
            }
            b = up.clone().find_map(other);
        }
        let mut guesses = [a, b.filter(|b| Some(*b) != a)].into_iter().flatten();
        let want = usize::from(second);
        if let Some(guess) = guesses.clone().nth(want) {
            return guess;
        }
        if !slice.header.slice_temporal_mvp_enabled_flag {
            return [0; 2];
        }
        // (With one guess from beside it, the earlier picture has the second one.)
        let some = guesses.by_ref().count();
        let earlier = self.earlier(p, list, entry);
        match (want - some, earlier) {
            (0, Some(far)) => far,
            _ => [0; 2],
        }
    }

    /// Notes how the blocks of the row at hand move, for the pictures made after this one.
    pub fn note_motion(&self) -> Notes {
        if self.all_still {
            return None;
        }
        let lines = (1usize << self.ctb).div_ceil(16);
        let mut notes = vec![Moved::NONE; lines * self.w16].into_boxed_slice();
        for (i, note) in notes.iter_mut().enumerate() {
            let (x, line) = (i % self.w16, i / self.w16);
            let Some(m) = self.own.moves.get((line * 4 + 1) * self.w4 + x * 4) else {
                continue;
            };
            let ctb = self.columns * self.row + (x << 4 >> self.ctb);
            let Some(slice) = self.slice_of(ctb) else {
                continue;
            };
            for list in 0..2 {
                let Ok(entry) = usize::try_from(m.refs[list]) else {
                    continue;
                };
                if let Some(from) = slice.lists[list].get(entry) {
                    note.from[list] = true;
                    note.far[list] = m.far[list];
                    note.long[list] = from.long;
                    note.later[list] = apart(self.order, from.order) as i8;
                }
            }
        }
        Some(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_motion_is_drawn_out_as_the_pictures_lie_apart() {
        assert_eq!(scaled([8, -8], 2, 4), [16, -16]);
        assert_eq!(scaled([8, -8], 4, 2), [4, -4]);
        assert_eq!(scaled([100, 7], -1, 1), [-100, -7]);
        assert_eq!(scaled([32767, -32768], 1, 8), [32767, -32768]);
        // As far apart as can be told: as it was.
        assert_eq!(scaled([1234, -77], 127, 127), [1234, -77]);
        assert_eq!(scaled([1234, -77], -128, -128), [1234, -77]);
    }
}
