//! The filter over the edges of blocks (8.6 and 10.10 of SMPTE ST 421): of the two samples at an edge the
//! step between them becomes smaller, where it is not one of the film itself. Four at a time stand or fall
//! with the third of them.

use super::super::lanes::{turned, I16x8, U8x16};
use super::super::rows::{Rows, RowsMut};
use super::header::Parts;
use super::motion::Far;
use super::picture::Square;

/// The lines of a plane, or of one of its fields, that are at hand, and those before them.
pub(super) struct Lines<'a> {
    pub now: &'a mut [u8],
    pub before: &'a mut [u8],
    /// Where the first one begins, and how far it is to the next.
    pub first: usize,
    pub stride: usize,
}
impl Lines<'_> {
    /// `wide` samples of line `y` from `x` on: of those before if that is below zero.
    #[inline(always)]
    fn line(&mut self, x: usize, y: isize, wide: usize) -> &mut [u8] {
        let (of, y) = match usize::try_from(y) {
            Ok(y) => (&mut *self.now, y),
            Err(_) => {
                let many = self.before.len() / self.stride;
                (&mut *self.before, many.saturating_sub(y.unsigned_abs()))
            }
        };
        &mut of[self.first + y * self.stride + x..][..wide]
    }
    #[inline(always)]
    pub fn put(&mut self, x: usize, y: isize, line: [u8; 8]) {
        self.line(x, y, 8).copy_from_slice(&line);
    }
    /// Eight lines, each `step` below the last one, from line `y` on, if they lie in one band.
    fn eight(&mut self, y: isize, step: usize) -> Option<Eight<'_>> {
        let stride = self.stride * step;
        let above = y.min(0).unsigned_abs();
        let all = match above {
            0 => &mut self.now[self.first + y as usize * self.stride..],
            above if above <= step * 7 => return None,
            above => {
                let many = self.before.len() / self.stride;
                &mut self.before[self.first + many.saturating_sub(above) * self.stride..]
            }
        };
        Some(Eight { all, stride })
    }
    /// Has `with` see to the edge that has four of such lines on either side. (If they lie in two bands they
    /// come into one piece in `room`, and those two go back that `with` may change.)
    #[inline(always)]
    fn across(
        &mut self,
        (y, step): (isize, usize),
        wide: usize,
        room: &mut Vec<u8>,
        with: impl FnOnce(Eight),
    ) {
        if let Some(lines) = self.eight(y, step) {
            return with(lines);
        }
        room.clear();
        for i in 0..8 {
            room.extend_from_slice(self.line(0, y + i * step as isize, wide));
        }
        with(Eight {
            all: room,
            stride: wide,
        });
        for (i, line) in room.chunks_exact(wide).enumerate().skip(3).take(2) {
            let to = self.line(0, y + (i * step) as isize, wide);
            to.copy_from_slice(line);
        }
    }
}
/// Eight lines, four on either side of an edge, or those an edge goes down through: from the first sample of
/// the first one on, and how far it is from one to the next.
struct Eight<'a> {
    all: &'a mut [u8],
    stride: usize,
}

/// Whether two samples are far enough apart that the step between them could become smaller.
#[inline(always)]
fn apart(one: u8, other: u8) -> bool {
    one.abs_diff(other) > 1
}
/// Whether two of these are, one from each line, where `these` are all ones: all ones there.
#[inline(always)]
fn any_apart(one: &[u8], other: &[u8], these: [u8; 16]) -> U8x16 {
    match (one.first_chunk(), other.first_chunk()) {
        (Some(one), Some(other)) => {
            let near = U8x16::of(*one)
                .apart(U8x16::of(*other))
                .up_to(U8x16::all(1));
            U8x16::of(these).and_not(near)
        }
        // (At the end of the lines.)
        _ => U8x16::of(these),
    }
}
/// The edge between the fourth and the fifth of these lines, `wide` samples of it; `which` says of each eight
/// what is to be looked at.
#[inline(always)]
fn level(lines: Eight, wide: usize, q: I16x8, which: impl Fn(usize) -> Which) {
    const THIRD: [u8; 16] = [0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0, 255, 0];
    let Eight { all, stride } = lines;
    for x in (0..wide).step_by(16) {
        // (Of most there is nothing to do: the third of each four says whether there is.)
        let (d, e) = (&all[3 * stride + x..], &all[4 * stride + x..]);
        if !any_apart(d, e, THIRD).any() {
            continue;
        }
        for x in [x, x + 8] {
            if x >= wide {
                break;
            }
            let (d, e) = (&all[3 * stride + x..][..8], &all[4 * stride + x..][..8]);
            let steps = Which::of(apart(d[2], e[2]), apart(d[6], e[6]));
            if steps == Which::NONE {
                continue;
            }
            let which = steps.and(which(x / 8));
            if which == Which::NONE {
                continue;
            }
            let mut lines = Rows::<u8, 8>::new(&all[x..], stride, 8);
            let v = std::array::from_fn(|_| I16x8::of_bytes(*lines.next().expect("eight")));
            if let Some([above, below]) = smoothed(&v, q, which) {
                all[3 * stride + x..][..8].copy_from_slice(&above.bytes());
                all[4 * stride + x..][..8].copy_from_slice(&below.bytes());
            }
        }
    }
}
/// The edges that go down through these lines: before sample `first`, and each `every` further on, 4 or 8.
/// `MIXED`: four lines of either field lie between each other.
#[inline(always)]
fn upright<const MIXED: bool>(
    lines: &mut Eight,
    wide: usize,
    [first, every]: [usize; 2],
    q: I16x8,
    which: impl Fn(usize) -> Which,
) {
    let half = if every == 4 { 255 } else { 0 };
    let mut these = [0; 16];
    [these[3], these[7], these[11], these[15]] = [255, half, 255, half];
    let Eight { all, stride } = lines;
    let stride = *stride;
    let thirds = if MIXED { [4, 5] } else { [2, 6] }.map(|i| i * stride);
    let mixed = |v: [I16x8; 8]| match (MIXED, v) {
        (true, [a, e, b, f, c, g, d, h]) => [a, b, c, d, e, f, g, h],
        (false, v) => v,
    };
    for x in (first..wide).step_by(16) {
        // (The third and the seventh line say whether there is anything to do.)
        let [one, other] =
            thirds.map(|line| any_apart(&all[line + x - 4..], &all[line + x - 3..], these));
        if !one.max_8(other).any() {
            continue;
        }
        for x in (x..x + 16).step_by(every) {
            if x >= wide {
                break;
            }
            let [one, other] = thirds.map(|line| {
                let two = &all[line + x - 1..][..2];
                apart(two[0], two[1])
            });
            let steps = Which::of(one, other);
            if steps == Which::NONE {
                continue;
            }
            let which = steps.and(which(x));
            if which == Which::NONE {
                continue;
            }
            let mut lines = Rows::<u8, 8>::new(&all[x - 4..], stride, 8);
            let v = std::array::from_fn(|_| I16x8::of_bytes(*lines.next().expect("eight")));
            if let Some([left, right]) = smoothed(&turned(mixed(v)), q, which) {
                // (Two bytes for each line.)
                let mut both = left.add(right.up::<8>()).get();
                if MIXED {
                    let [a, b, c, d, e, f, g, h] = both;
                    both = [a, e, b, f, c, g, d, h];
                }
                let lines = RowsMut::<u8, 2>::new(&mut all[x - 1..], stride, 8);
                for (line, v) in lines.zip(both) {
                    *line = v.to_le_bytes();
                }
            }
        }
    }
}

/// Which of the two fours of an edge are looked at.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Which(u8);
impl Which {
    const NONE: Self = Self(0);
    const BOTH: Self = Self(3);
    fn of(first: bool, second: bool) -> Self {
        Self(u8::from(first) | u8::from(second) << 1)
    }
    #[inline(always)]
    fn and(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
    #[inline(always)]
    fn lanes(self) -> I16x8 {
        let [a, b] = [1, 2].map(|bit| if self.0 & bit > 0 { -1 } else { 0 });
        I16x8::of([a, a, a, a, b, b, b, b])
    }
}
/// Of eight lines across an edge, four before it and four behind it, the two in the middle as they are then.
/// (None: nothing changes.)
#[inline(always)]
fn smoothed(v: &[I16x8; 8], q: I16x8, which: Which) -> Option<[I16x8; 2]> {
    let half = |[a, b, c, d]: [I16x8; 4]| {
        // Twice the outer two less five times the inner two, in eighths.
        let (outer, inner) = (a.sub(d), b.sub(c));
        let five = inner.up::<2>().add(inner);
        outer.add(outer).sub(five).add(I16x8::all(4)).down::<3>()
    };
    let [a, b, c, d, e, f, g, h] = *v;
    let step = half([c, d, e, f]);
    let far = step.abs();
    let none = I16x8::all(0);
    let on = far.less(q).and(which.lanes());
    let near = half([a, b, c, d]).abs().min(half([e, f, g, h]).abs());
    let apart = d.sub(e);
    let most = apart.abs().down::<1>();
    let on = on.and(near.less(far)).and(none.less(most));
    // (The third of each four in the first place of it.)
    let on = on.and(on.slide::<6>(on).first_of_four());
    if !on.any() {
        return None;
    }
    let by = far.sub(near);
    let by = by.up::<2>().add(by).down::<3>().min(most);
    // The two come nearer to each other, if that is what the step between them calls for.
    let below = apart.less(none);
    let other = step.less(none);
    let on = on.and(below.sub(other).abs().and(I16x8::all(1)).neg());
    let by = by.and(on);
    // (Less where the first is the larger one, more where it is the smaller.)
    let by = by.sub(by.and(below).up::<1>());
    Some([d.sub(by), e.add(by)])
}

/// What is known of a macroblock when its edges are smoothed.
#[derive(Clone, Copy, Default)]
pub(super) struct Seen {
    /// Which blocks need no other picture.
    pub own: u8,
    /// Which quarters of each have coefficients.
    pub some: [u8; 6],
    pub parts: [Parts; 6],
    /// How far each block of luma goes, and those of chroma; and which of these lead to the other field.
    pub far: [Far; 5],
    pub other: u8,
    /// Every other line of luma is another block's.
    pub split: bool,
}
impl Seen {
    fn chroma(i: usize) -> usize {
        i.min(4)
    }
    /// Whether nothing is to be seen between two blocks but for the coefficients they have.
    #[inline(always)]
    fn alike(&self, i: usize, other: &Self, k: usize) -> bool {
        let (one, two) = (Self::chroma(i), Self::chroma(k));
        (self.own >> i | other.own >> k) & 1 == 0
            && self.far[one] == other.far[two]
            && (self.other >> one ^ other.other >> two) & 1 == 0
    }
    /// The edge between block `i` and the one above it.
    #[inline(always)]
    fn above(&self, i: usize, other: &Self, k: usize) -> Which {
        if !self.alike(i, other, k) {
            return Which::BOTH;
        }
        Which((self.some[i] | other.some[k] >> 2) & 3)
    }
    /// And the one before it.
    #[inline(always)]
    fn before(&self, i: usize, other: &Self, k: usize) -> Which {
        if !self.alike(i, other, k) {
            return Which::BOTH;
        }
        let some = self.some[i] | other.some[k] >> 1;
        Which::of(some & 1 > 0, some & 4 > 0)
    }
    /// Between the halves of a block, one above the other, or beside each other.
    #[inline(always)]
    fn within(&self, i: usize) -> [Which; 2] {
        let some = self.some[i];
        match self.parts[i] {
            Parts::Whole => [Which::NONE; 2],
            parts => {
                let level = Which((some | some >> 2) & 3);
                let some = some | some >> 1;
                let upright = Which::of(some & 1 > 0, some & 4 > 0);
                [
                    if parts == Parts::Beside {
                        Which::NONE
                    } else {
                        level
                    },
                    if parts == Parts::Halves {
                        Which::NONE
                    } else {
                        upright
                    },
                ]
            }
        }
    }
    fn split_level(&self, i: usize) -> bool {
        matches!(self.parts[i], Parts::Halves | Parts::Fours)
    }
    fn split_upright(&self, i: usize) -> bool {
        matches!(self.parts[i], Parts::Beside | Parts::Fours)
    }
}

/// Which edges a picture has.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Edges {
    /// Those of all blocks of 8 x 8.
    All,
    /// Those as well that are within blocks, where these have coefficients.
    Inner,
    /// Those between blocks that differ, too.
    Unlike,
    /// Those of both fields by themselves.
    Woven,
}
/// The edges of a row of macroblocks, `row`; the one below it is made but for its own edges, or there is
/// none, nor any edge to it.
pub(super) struct Smooth<'a> {
    pub edges: Edges,
    pub q: u8,
    pub row: &'a [Square],
    pub below: Option<&'a [Square]>,
    /// Nothing above it belongs to it.
    pub first: bool,
}
/// What a row leaves for the next one, and room for lines that lie apart.
#[derive(Default)]
pub(super) struct Kept {
    /// The last four lines of the row above, of each plane, as they were before the edges between its columns
    /// came: where a picture has both fields, those between its lines come first for all of it.
    lines: [Vec<u8>; 3],
    room: Vec<u8>,
}
impl Smooth<'_> {
    /// `y`: which row of the band at hand that is. (Below zero: of the one before.)
    pub fn row(&self, planes: &mut [Lines; 3], y: isize, kept: &mut Kept) {
        let q = I16x8::all(i16::from(self.q));
        for (c, plane) in planes.iter_mut().enumerate() {
            let size = Self::size(c);
            let y = y * size as isize * 8;
            if self.edges == Edges::Woven {
                self.woven(plane, c, y, q, kept);
                self.woven_upright(plane, c, y, q);
                continue;
            }
            self.level(plane, c, y, q, &mut kept.room);
            for i in 0..size {
                self.upright(plane, c, i, y + i as isize * 8, q);
            }
        }
    }
    /// How many blocks of a plane a macroblock has beside each other, and so one above the other.
    #[inline(always)]
    fn size(c: usize) -> usize {
        if c == 0 {
            2
        } else {
            1
        }
    }
    /// Of the block `x` in a row of them: what is seen of its macroblock, and its place in it.
    #[inline(always)]
    fn seen(row: &[Square], size: usize, x: usize) -> (&Seen, usize) {
        match size {
            1 => (&row[x].seen, 0),
            _ => (&row[x / 2].seen, x % 2),
        }
    }
    /// The number of a block in its macroblock.
    #[inline(always)]
    fn block(c: usize, x: usize, y: usize) -> usize {
        match c {
            0 => y * 2 + x,
            c => 3 + c,
        }
    }
    fn level(&self, plane: &mut Lines, c: usize, y: isize, q: I16x8, room: &mut Vec<u8>) {
        let size = Self::size(c);
        let wide = self.row.len() * size * 8;
        let end = y + size as isize * 8;
        let unlike = self.edges == Edges::Unlike;
        // All those of whole blocks come before those within them: first the one above the lower blocks, and
        // that below the row.
        if c == 0 {
            plane.across((y + 4, 1), wide, room, |lines| {
                level(lines, wide, q, |x| {
                    let (seen, x) = Self::seen(self.row, size, x);
                    match unlike {
                        true => seen.above(x + 2, seen, x),
                        false => Which::BOTH,
                    }
                });
            });
        }
        if let Some(below) = self.below {
            plane.across((end - 4, 1), wide, room, |lines| {
                level(lines, wide, q, |x| {
                    let (seen, _) = Self::seen(below, size, x);
                    let (above, x) = Self::seen(self.row, size, x);
                    match unlike {
                        true => {
                            let last = Self::block(c, x, size - 1);
                            seen.above(Self::block(c, x, 0), above, last)
                        }
                        false => Which::BOTH,
                    }
                });
            });
        }
        if self.edges == Edges::All {
            return;
        }
        for k in 0..size {
            plane.across((y + k as isize * 8, 1), wide, room, |lines| {
                level(lines, wide, q, |x| {
                    let (seen, x) = Self::seen(self.row, size, x);
                    seen.within(Self::block(c, x, k))[0]
                });
            });
        }
    }
    /// Those between columns, of eight lines from `y` on: the first ones of the row, or (`down`) the others.
    fn upright(&self, plane: &mut Lines, c: usize, down: usize, y: isize, q: I16x8) {
        let size = Self::size(c);
        let wide = self.row.len() * size * 8;
        let mut lines = plane.eight(y, 1).expect("a row lies in one band");
        let unlike = self.edges == Edges::Unlike;
        upright::<false>(&mut lines, wide, [8, 8], q, |x| {
            if !unlike {
                return Which::BOTH;
            }
            let (left, before) = Self::seen(self.row, size, x / 8 - 1);
            let (seen, x) = Self::seen(self.row, size, x / 8);
            let last = Self::block(c, before, down);
            seen.before(Self::block(c, x, down), left, last)
        });
        if self.edges == Edges::All {
            return;
        }
        upright::<false>(&mut lines, wide, [4, 8], q, |x| {
            let (seen, x) = Self::seen(self.row, size, x / 8);
            seen.within(Self::block(c, x, down))[1]
        });
    }

    /// Of a picture with both fields woven into one: lines of one field are never mixed with those of the
    /// other (figures 153 to 156).
    fn woven(&self, plane: &mut Lines, c: usize, y: isize, q: I16x8, kept: &mut Kept) {
        let (size, below) = (Self::size(c), self.below.is_some());
        let wide = self.row.len() * size * 8;
        let (kept, room) = (&mut kept.lines[c], &mut kept.room);
        kept.resize(wide * 4, 0);
        let on = |on: bool| if on { Which::BOTH } else { Which::NONE };
        // The first edge, two lines down into the row, goes back to the row above; that of chroma goes on
        // into the row below as well.
        let near = |seen: &Seen, x: usize| match c {
            0 => !seen.split && seen.split_level(x),
            _ => seen.split_level(3 + c),
        };
        let any = |square: &Square| (0..size).any(|x| near(&square.seen, x));
        let any_near = !self.first && (c == 0 || below) && self.row.iter().any(any);
        for field in 0..2 {
            let y = y + field;
            if any_near {
                room.clear();
                for i in [0, 2] {
                    let above = (i + field as usize) * wide;
                    room.extend_from_slice(&kept[above..][..wide]);
                }
                for i in 0..6 {
                    room.extend_from_slice(plane.line(0, y + i * 2, wide));
                }
                let lines = Eight {
                    all: room,
                    stride: wide,
                };
                level(lines, wide, q, |x| {
                    let (seen, x) = Self::seen(self.row, size, x);
                    on(near(seen, x))
                });
                for i in [1, 2] {
                    let made = &room[(i as usize + 2) * wide..][..wide];
                    plane.line(0, y + i * 2, wide).copy_from_slice(made);
                }
            }
            if c == 0 {
                plane.across((y, 2), wide, room, |lines| {
                    level(lines, wide, q, |x| {
                        let (seen, x) = Self::seen(self.row, size, x);
                        on(!seen.split || seen.split_level(field as usize * 2 + x))
                    });
                });
            }
            if c == 0 && below {
                plane.across((y + 4, 2), wide, room, |lines| {
                    level(lines, wide, q, |x| {
                        let (seen, x) = Self::seen(self.row, size, x);
                        on(!seen.split && seen.split_level(2 + x))
                    });
                });
            }
            if below {
                let last = (y + size as isize * 8 - 8, 2);
                plane.across(last, wide, room, |lines| {
                    level(lines, wide, q, |_| Which::BOTH);
                });
            }
        }
        for (i, kept) in kept.chunks_exact_mut(wide).enumerate() {
            let y = y + (size * 8 + i) as isize - 4;
            kept.copy_from_slice(plane.line(0, y, wide));
        }
    }
    fn woven_upright(&self, plane: &mut Lines, c: usize, y: isize, q: I16x8) {
        let wide = self.row.len() * Self::size(c) * 8;
        let on = |x: usize, one: bool, other: bool| match x % 8 {
            0 => Which::BOTH,
            _ => Which::of(one, other),
        };
        const ONE: &str = "a row lies in one band";
        if c > 0 {
            let mut lines = plane.eight(y, 1).expect(ONE);
            upright::<true>(&mut lines, wide, [4, 4], q, |x| {
                let split = self.row[x / 8].seen.split_upright(3 + c);
                on(x, split, split)
            });
            return;
        }
        for field in 0..2 {
            let mut lines = plane.eight(y + field, 2).expect(ONE);
            upright::<false>(&mut lines, wide, [4, 4], q, |x| {
                let (seen, i) = Self::seen(self.row, 2, x / 8);
                // (Which block has the first four of these lines, and which the others.)
                let blocks = match seen.split {
                    true => [field as usize * 2 + i; 2],
                    false => [i, 2 + i],
                };
                let [one, other] = blocks.map(|block| seen.split_upright(block));
                on(x, one, other)
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Figures 82 and 83, a sample after the other.
    fn right(p: [i32; 8], q: i32, third: bool) -> ([i32; 2], bool) {
        let [p1, p2, p3, mut p4, mut p5, p6, p7, p8] = p;
        let half = |a: i32, b: i32, c: i32, d: i32| (2 * (a - d) - 5 * (b - c) + 4) >> 3;
        let a0 = half(p3, p4, p5, p6);
        let mut others = false;
        if a0.abs() < q {
            let a3 = half(p1, p2, p3, p4).abs().min(half(p5, p6, p7, p8).abs());
            if a3 < a0.abs() {
                let mut d = 5 * (a0.signum() * a3 - a0) / 8;
                let clip = (p4 - p5) / 2;
                others = !third || clip != 0;
                d = if clip > 0 {
                    d.clamp(0, clip)
                } else {
                    d.clamp(clip, 0)
                };
                (p4, p5) = (p4 - d, p5 + d);
            }
        }
        ([p4, p5], others)
    }
    #[test]
    fn edges_are_smoothed_as_the_standard_says() {
        let mut rng = Rng(4);
        let mut changed = 0;
        for round in 0..20_000 {
            let base = rng.below(256) as i32;
            let step = rng.below(40) as i32 - 20;
            let rough = [2, 6, 30, 255][round % 4];
            let v: [[i32; 8]; 8] = std::array::from_fn(|i| {
                std::array::from_fn(|_| {
                    let noise = rng.below(rough) as i32 - rough as i32 / 2;
                    (base + noise + if i > 3 { step } else { 0 }).clamp(0, 255)
                })
            });
            let q = 1 + rng.below(31) as i32;
            let which = Which(rng.below(4) as u8);
            let lanes = v.map(|v| I16x8::of(v.map(|v| v as i16)));
            let made = smoothed(&lanes, I16x8::all(q as i16), which);
            let made = made.unwrap_or([lanes[3], lanes[4]]).map(|v| v.get());
            for four in 0..2 {
                let of = |k: usize| std::array::from_fn(|i| v[i][four * 4 + k]);
                let on = which.0 >> four & 1 > 0 && right(of(2), q, true).1;
                for k in 0..4 {
                    let p: [i32; 8] = of(k);
                    let want = if on {
                        right(p, q, false).0
                    } else {
                        [p[3], p[4]]
                    };
                    changed += u32::from(want != [p[3], p[4]]);
                    let got = [0, 1].map(|i| i32::from(made[i][four * 4 + k]));
                    assert_eq!(got, want, "{p:?} {q}");
                }
            }
        }
        assert!(changed > 10_000);
    }
}
