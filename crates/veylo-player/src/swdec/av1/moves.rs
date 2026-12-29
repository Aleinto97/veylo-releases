//! Where blocks may have moved from: motions that others beside them have, or had in pictures before
//! (sections 7.9 and 7.10), of which a block takes one or begins with it.

use super::super::lanes::I16x8;
use super::read::{Block, Reading};
use super::sizes::{HIGH, WIDE};
use crate::bitstream::av1::{Av1FrameHeader, Av1SequenceHeader};

/// How far a block is moved, in eighths of a sample: down, and across.
pub(super) type Far = [i16; 2];

/// What is known of the motion of a block of 4 x 4, for those after it.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Moved {
    pub far: [Far; 2],
    /// From which of the seven pictures: 1 to 7; 0 from its own; -1: from no other.
    pub refs: [i8; 2],
    pub size: u8,
    /// One of a block that is taken from somewhere, or less.
    pub mode: u8,
    /// The filters between samples, for those that overlap it.
    pub between: [u8; 2],
}

/// The same in two numbers, as it is kept for every such block: so a processor writes many of them with
/// few steps.
#[derive(Clone, Copy, Default)]
pub(super) struct Cell([u64; 2]);
impl Cell {
    pub fn of(moved: &Moved) -> Self {
        let [[a, b], [c, d]] = moved.far.map(|far| far.map(|v| u64::from(v as u16)));
        let [one, other] = moved.refs.map(|v| u64::from(v as u8));
        let [down, across] = moved.between.map(u64::from);
        let (size, mode) = (u64::from(moved.size), u64::from(moved.mode));
        Self([
            a | b << 16 | c << 32 | d << 48,
            one | other << 8 | size << 16 | mode << 24 | down << 32 | across << 40,
        ])
    }
    #[inline(always)]
    pub fn get(self) -> Moved {
        let Self([far, rest]) = self;
        let byte = |i: u32| (rest >> (8 * i)) as u8;
        Moved {
            far: [
                [far as i16, (far >> 16) as i16],
                [(far >> 32) as i16, (far >> 48) as i16],
            ],
            refs: [byte(0) as i8, byte(1) as i8],
            size: byte(2),
            mode: byte(3),
            between: [byte(4), byte(5)],
        }
    }
}

/// The modes of a block that is taken from another picture: of one motion, and of two. Below them are
/// those of one made from its own.
pub(super) const NEAREST: u8 = 13;
pub(super) const NEAR: u8 = 14;
pub(super) const GLOBAL: u8 = 15;
pub(super) const ANEW: u8 = 16;
pub(super) const NEAREST_NEAREST: u8 = 17;
pub(super) const NEAR_NEAR: u8 = 18;
pub(super) const NEAREST_ANEW: u8 = 19;
pub(super) const ANEW_NEAREST: u8 = 20;
pub(super) const NEAR_ANEW: u8 = 21;
pub(super) const ANEW_NEAR: u8 = 22;
pub(super) const GLOBAL_GLOBAL: u8 = 23;
pub(super) const ANEW_ANEW: u8 = 24;
/// One that is copied from elsewhere in its picture (for [`Moved`] alone).
pub(super) const COPIED: u8 = 25;

/// How the whole picture moves against another one ([`Av1FrameHeader::gm_type`]).
pub(super) const TRANSLATION: u8 = 1;

/// How many pictures lie between two by their numbers, which begin anew every so often (5.9.3).
pub(super) fn between(sequence: &Av1SequenceHeader, a: u32, b: u32) -> i32 {
    if !sequence.enable_order_hint {
        return 0;
    }
    let diff = a as i32 - b as i32;
    let m = 1 << (sequence.order_hint_bits - 1);
    (diff & (m - 1)) - (diff & m)
}

/// What a motion that took so many steps is to be multiplied with for others (7.9.3).
pub(super) fn part(steps: i32, of: i32) -> i32 {
    const PARTS: [i32; 32] = [
        0, 16384, 8192, 5461, 4096, 3276, 2730, 2340, 2048, 1820, 1638, 1489, 1365, 1260, 1170,
        1092, 1024, 963, 910, 862, 819, 780, 744, 712, 682, 655, 630, 606, 585, 564, 546, 528,
    ];
    steps.clamp(-31, 31) * PARTS[of.clamp(0, 31) as usize]
}
/// That motion.
#[inline(always)]
pub(super) fn projected(far: Far, by: i32) -> Far {
    far.map(|v| rounded(i32::from(v) * by, 14).clamp(-(1 << 14) + 1, (1 << 14) - 1) as i16)
}
/// Divided by `2^by`, to the nearest number, halves away from zero.
#[inline(always)]
fn rounded(v: i32, by: u32) -> i32 {
    // (One less than zero is one more before it is rounded down.)
    (v + (1 << by >> 1) + (v >> 31)) >> by
}

/// What a motion of the whole picture comes to in the middle of a block (7.10.2.1).
pub(super) fn global(header: &Av1FrameHeader, from: i8, block: &Block) -> Far {
    let Some(by) = usize::try_from(from).ok().filter(|from| *from > 0) else {
        return [0; 2];
    };
    let far = match header.gm_type[by] {
        0 => [0; 2],
        TRANSLATION => [0, 1].map(|i| (header.gm_params[by][i] >> 13) as i16),
        _ => {
            let of = &header.gm_params[by];
            let middle = |at: u16, long: u8| i32::from(at) * 4 + i32::from(long) * 2 - 1;
            let x = middle(block.column, WIDE[usize::from(block.size)]);
            let y = middle(block.row, HIGH[usize::from(block.size)]);
            let sum = |a: i32, b: i32, c: i32| {
                a.wrapping_mul(x)
                    .wrapping_add(b.wrapping_mul(y))
                    .wrapping_add(c)
            };
            let across = sum(of[2] - (1 << 16), of[3], of[0]);
            let down = sum(of[4], of[5] - (1 << 16), of[1]);
            [down, across].map(|v| match header.allow_high_precision_mv {
                true => rounded(v, 13) as i16,
                false => (rounded(v, 14) * 2) as i16,
            })
        }
    };
    coarser(header, far)
}
/// As fine as the picture has its motions (7.10.2.10).
#[inline(always)]
pub(super) fn coarser(header: &Av1FrameHeader, far: Far) -> Far {
    if header.force_integer_mv {
        return far.map(|v| {
            let whole = ((v.abs() + 3) >> 3) << 3;
            if v > 0 {
                whole
            } else {
                -whole
            }
        });
    }
    if header.allow_high_precision_mv {
        return far;
    }
    // (An odd one is one closer to nothing.)
    far.map(|v| v - (v & 1) * v.signum())
}

/// The motions a block may have, the likeliest first (7.10.2).
#[derive(Clone, Debug)]
pub(super) struct Candidates {
    pub far: [[Far; 2]; MOST],
    weight: [u16; MOST],
    pub many: usize,
    /// What the whole picture does.
    pub global: [Far; 2],
    /// What symbols go by: that the motion is new, that it is that of the whole picture, that it is
    /// the nearest, and that one further on is meant.
    pub new: usize,
    pub still: usize,
    pub near: usize,
    pub further: [u8; MOST],
}
const MOST: usize = 8;
/// What those right beside a block weigh more.
const BESIDE: u16 = 640;

/// A search under way.
struct Search<'a, 'b> {
    of: &'a Reading<'b>,
    b: &'a Block,
    both: bool,
    row: i32,
    column: i32,
    /// The size in blocks of 4 x 4.
    wide: i32,
    high: i32,
    /// The whole picture turns against the pictures it is taken from.
    turned: [bool; 2],
    found: Candidates,
    /// Some new motions are among them.
    anew: bool,
    matched: bool,
}
impl Search<'_, '_> {
    /// The row above, or one of those above that (7.10.2.2).
    fn above(&mut self, up: i32) {
        let (mut row, mut column) = (self.row - up, self.column);
        if up > 1 {
            row += self.row & 1;
            column += 1 - (self.column & 1);
        }
        let end = self.wide.min(self.of.columns as i32 - self.column).min(16);
        let Some(line) = self.of.line(row, column, end) else {
            return;
        };
        let least = if self.wide >= 16 {
            4
        } else {
            i32::from(up > 1) * 2
        };
        let mut i = 0;
        while let Some(other) = line.get(i) {
            let other = other.get();
            let long = self
                .wide
                .min(i32::from(WIDE[usize::from(other.size)]))
                .max(least);
            self.take(&other, long as u16 * 2);
            i += long as usize;
        }
    }
    /// The column to the left, or one further on (7.10.2.3).
    fn beside(&mut self, left: i32) {
        let (mut row, mut column) = (self.row, self.column - left);
        if left > 1 {
            row += 1 - (self.row & 1);
            column += self.column & 1;
        }
        let end = self.high.min(self.of.rows as i32 - self.row).min(16);
        let Some((all, apart, end)) = self.of.column(row, column, end) else {
            return;
        };
        let least = if self.high >= 16 {
            4
        } else {
            i32::from(left > 1) * 2
        };
        let mut i = 0;
        while i < end {
            let other = all[i * apart].get();
            let long = self
                .high
                .min(i32::from(HIGH[usize::from(other.size)]))
                .max(least);
            self.take(&other, long as u16 * 2);
            i += long as usize;
        }
    }
    /// One place alone (7.10.2.4).
    fn corner(&mut self, row: i32, column: i32) {
        if self.of.inside(row, column) && self.of.made(row, column) {
            self.take(&self.of.moved(row, column), 4);
        }
    }
    /// What a block has, if it is taken from the same pictures (7.10.2.7 to 7.10.2.9). (All motions of
    /// a picture are as fine as it has them: there is no need to make them so again.)
    #[inline(always)]
    fn take(&mut self, other: &Moved, weight: u16) {
        const ALL_ANEW: u32 = 1 << ANEW
            | 1 << ANEW_ANEW
            | 1 << NEAR_ANEW
            | 1 << ANEW_NEAR
            | 1 << NEAREST_ANEW
            | 1 << ANEW_NEAREST;
        if other.mode < NEAREST {
            return;
        }
        let anew = ALL_ANEW >> (other.mode & 31) & 1 != 0;
        if self.both {
            if other.refs != self.b.refs {
                return;
            }
            let mut far = other.far;
            if other.mode == GLOBAL_GLOBAL {
                for ((far, turned), global) in
                    far.iter_mut().zip(self.turned).zip(self.found.global)
                {
                    if turned {
                        *far = global;
                    }
                }
            }
            self.matched = true;
            self.anew |= anew;
            self.found.add(far, weight);
            return;
        }
        for i in 0..2 {
            if other.refs[i] != self.b.refs[0] {
                continue;
            }
            let mut far = other.far[i];
            if matches!(other.mode, GLOBAL | GLOBAL_GLOBAL) && self.turned[0] {
                let of = usize::from(other.size);
                if WIDE[of].min(HIGH[of]) >= 2 {
                    far = self.found.global[0];
                }
            }
            self.anew |= anew;
            self.matched = true;
            self.found.add([far, [0; 2]], weight);
        }
    }
    /// Those that blocks had in other pictures, where they would be now (7.10.2.5).
    fn before(&mut self) {
        let to = self.b.refs.map(|r| self.of.distances[r.max(0) as usize]);
        // Where the last one is among those found: many that lie beside each other are the same.
        let mut last = (([0; 2], 0), MOST);
        let step = |long: i32| if long >= 16 { 4 } else { 2 };
        let (step_down, step_across) = (step(self.high), step(self.wide));
        let mut down = 0;
        while down < self.high.min(16) {
            let mut across = 0;
            while across < self.wide.min(16) {
                self.one_before(down, across, to, &mut last);
                across += step_across;
            }
            down += step_down;
        }
        // And around it, within the same block of 64 x 64.
        if (2..16).contains(&self.high) && (2..16).contains(&self.wide) {
            let (wide, high) = (self.wide, self.high);
            for (down, across) in [(high, -2), (high, wide), (high - 2, wide)] {
                let (row, column) = ((self.row & 15) + down, (self.column & 15) + across);
                if (0..16).contains(&row) && (0..16).contains(&column) {
                    self.one_before(down, across, to, &mut last);
                }
            }
        }
    }
    /// (7.10.2.6.) `to`: how far the pictures are that this block is taken from.
    #[inline(always)]
    fn one_before(&mut self, down: i32, across: i32, to: [i32; 2], last: &mut ((Far, u8), usize)) {
        let (row, column) = ((self.row + down) | 1, (self.column + across) | 1);
        if !self.of.inside(row, column) {
            return;
        }
        let first = (down, across) == (0, 0);
        if first {
            self.found.still = 1;
        }
        let Some(there) = self.of.field.at(row as usize >> 1, column as usize >> 1) else {
            return;
        };
        if there == last.0 && last.1 < MOST {
            self.found.weight[last.1] += 2;
            return;
        }
        let (far, steps) = there;
        let header = &self.of.header;
        let one = |i: usize| coarser(header, projected(far, part(to[i], i32::from(steps))));
        let all = [one(0), if self.both { one(1) } else { [0; 2] }];
        if first {
            let many = 1 + usize::from(self.both);
            let mut all = all[..many].iter().zip(&self.found.global);
            let far = all.any(|(far, global)| (0..2).any(|k| (far[k] - global[k]).abs() >= 16));
            self.found.still = usize::from(far);
        }
        *last = (there, self.found.add(all, 2));
    }
    /// If there are fewer than two: others of the neighbours, from whatever picture, and that of the
    /// whole one (7.10.2.12, 7.10.2.13).
    fn more(&mut self) {
        let end = self.wide.min(self.of.columns as i32 - self.column).min(16);
        let end = end.min(self.high.min(self.of.rows as i32 - self.row).min(16));
        // Of either picture: those of the same, and those of others.
        let (mut same, mut others) = (
            [List::default(), List::default()],
            [List::default(), List::default()],
        );
        for above in [true, false] {
            let mut i = 0;
            while i < end && self.found.many < 2 {
                let (row, column) = match above {
                    true => (self.row - 1, self.column + i),
                    false => (self.row + i, self.column - 1),
                };
                if !self.of.inside(row, column) {
                    break;
                }
                let other = self.of.moved(row, column);
                for (from, far) in other.refs.into_iter().zip(other.far) {
                    if from <= 0 {
                        continue;
                    }
                    let behind = |r: i8| self.of.behind[r.max(0) as usize];
                    let turned = |to: i8| match behind(from) == behind(to) {
                        true => far,
                        false => far.map(|v| -v),
                    };
                    if !self.both {
                        self.found.add_new(turned(self.b.refs[0]));
                        continue;
                    }
                    for (i, to) in self.b.refs.into_iter().enumerate() {
                        if from == to && same[i].1 < 2 {
                            same[i].push(far);
                        } else {
                            others[i].push(turned(to));
                        }
                    }
                }
                let of = usize::from(other.size);
                i += i32::from(if above { WIDE[of] } else { HIGH[of] });
            }
        }
        let found = &mut self.found;
        if !self.both {
            for far in &mut found.far[found.many..2.max(found.many)] {
                far[0] = found.global[0];
            }
            return;
        }
        let mut two = [found.global; 2];
        for i in 0..2 {
            let all = same[i].all().iter().chain(others[i].all());
            for (two, far) in two.iter_mut().zip(all) {
                two[i] = *far;
            }
        }
        let first = found.many == 1 && two[0] == found.far[0];
        for two in if found.many == 1 {
            &two[usize::from(first)..][..1]
        } else {
            &two[..]
        } {
            found.far[found.many] = *two;
            found.weight[found.many] = 2;
            found.many += 1;
        }
    }
}
/// Two motions at most.
#[derive(Default)]
struct List([Far; 2], usize);
impl List {
    fn push(&mut self, far: Far) {
        if let Some(place) = self.0.get_mut(self.1) {
            *place = far;
            self.1 += 1;
        }
    }
    fn all(&self) -> &[Far] {
        &self.0[..self.1]
    }
}
impl Candidates {
    /// One more, or more weight for one that is there: says where it is, or [`MOST`]. (Of one picture
    /// the second motion is always nothing.)
    fn add(&mut self, far: [Far; 2], weight: u16) -> usize {
        for i in 0..self.many.min(MOST) {
            if self.far[i] == far {
                self.weight[i] += weight;
                return i;
            }
        }
        let i = self.many;
        if i < MOST {
            self.far[i] = far;
            self.weight[i] = weight;
            self.many += 1;
        }
        i
    }
    fn add_new(&mut self, far: Far) {
        if self.many < MOST && !self.far[..self.many].iter().any(|there| there[0] == far) {
            self.far[self.many] = [far, [0; 2]];
            self.weight[self.many] = 2;
            self.many += 1;
        }
    }
    /// The heaviest first, those of the same weight as they came (7.10.2.11).
    fn sort(&mut self, range: std::ops::Range<usize>) {
        let (from, mut end) = (range.start, range.end);
        while end > from {
            let mut last = from;
            for i in from + 1..end {
                if self.weight[i - 1] < self.weight[i] {
                    self.weight.swap(i - 1, i);
                    self.far.swap(i - 1, i);
                    last = i;
                }
            }
            end = last;
        }
    }
}

/// The motions block `b` may have, whose pictures are known.
pub(super) fn candidates(of: &Reading, b: &Block) -> Candidates {
    let both = b.refs[1] > 0;
    let header = &of.header;
    let first = |i: usize| match i == 0 || both {
        true => global(header, b.refs[i], b),
        false => [0; 2],
    };
    let turned = b
        .refs
        .map(|r| header.gm_type[r.max(0) as usize & 7] > TRANSLATION);
    let mut search = Search {
        of,
        b,
        both,
        turned,
        row: i32::from(b.row),
        column: i32::from(b.column),
        wide: i32::from(WIDE[usize::from(b.size)]),
        high: i32::from(HIGH[usize::from(b.size)]),
        found: Candidates {
            far: [[[0; 2]; 2]; MOST],
            weight: [0; MOST],
            many: 0,
            global: [first(0), first(1)],
            new: 0,
            still: 0,
            near: 0,
            further: [0; MOST],
        },
        anew: false,
        matched: false,
    };
    let s = &mut search;
    let (row, column, wide, high) = (s.row, s.column, s.wide, s.high);
    s.above(1);
    let mut above = std::mem::take(&mut s.matched);
    s.beside(1);
    let mut beside = std::mem::take(&mut s.matched);
    if wide.max(high) <= 16 {
        s.corner(row - 1, column + wide);
    }
    above |= s.matched;
    let close = usize::from(above) + usize::from(beside);
    let (nearest, anew) = (s.found.many, s.anew);
    for weight in &mut s.found.weight[..nearest] {
        *weight += BESIDE;
    }
    if header.use_ref_frame_mvs {
        s.before();
    }
    s.matched = false;
    s.corner(row - 1, column - 1);
    above |= std::mem::take(&mut s.matched);
    s.above(3);
    above |= std::mem::take(&mut s.matched);
    s.beside(3);
    beside |= std::mem::take(&mut s.matched);
    if high > 1 {
        s.above(5);
    }
    above |= std::mem::take(&mut s.matched);
    if wide > 1 {
        s.beside(5);
    }
    beside |= s.matched;
    let all = usize::from(above) + usize::from(beside);
    let many = s.found.many;
    s.found.sort(0..nearest);
    s.found.sort(nearest..many);
    if many < 2 {
        s.more();
    }

    // What symbols go by (7.10.2.14).
    let mut found = search.found;
    let many = found.many;
    for i in 0..many {
        let (own, next) = (found.weight[i], found.weight[(i + 1).min(MOST - 1)]);
        found.further[i] = match (i + 1 < many, own >= BESIDE, next < BESIDE) {
            (false, ..) | (true, true, false) => 0,
            (true, true, true) => 1,
            _ => 2,
        };
    }
    // No motion leads far out of the picture, of those that were found: what stands in for others may.
    // (All of them at once, and then these again as they were.)
    let others = [found.far[0], found.far[1]];
    let limits = |at: i32, long: i32, all: usize| {
        let border = 128 + long * 32;
        let short = |v: i32| v.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16;
        [
            short(-at * 32 - border),
            short((all as i32 - long - at) * 32 + border),
        ]
    };
    let (down, across) = (limits(row, high, of.rows), limits(column, wide, of.columns));
    let turns = |a: i16, b: i16| I16x8::of([a, b, a, b, a, b, a, b]);
    let (least, most) = (turns(down[0], across[0]), turns(down[1], across[1]));
    for two in found.far.as_chunks_mut::<2>().0 {
        let [[[a, b], [c, d]], [[e, f], [g, h]]] = *two;
        let [a, b, c, d, e, f, g, h] = I16x8::of([a, b, c, d, e, f, g, h])
            .max(least)
            .min(most)
            .get();
        *two = [[[a, b], [c, d]], [[e, f], [g, h]]];
    }
    let stand_ins = many.min(2)..2;
    found.far[stand_ins.clone()].copy_from_slice(&others[stand_ins]);
    (found.new, found.near) = match close {
        0 => (all.min(1), all),
        1 => (3 - usize::from(anew), 2 + all),
        _ => (5 - usize::from(anew), 5),
    };
    found
}
