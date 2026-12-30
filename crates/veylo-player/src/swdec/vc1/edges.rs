//! The filter over the edges of blocks (8.6 and 10.10 of SMPTE ST 421): of the two samples at an edge the
//! step between them becomes smaller, where it is not one of the film itself. Four at a time stand or fall
//! with the third of them.

use super::super::lanes::{turned, I16x8};
use super::super::rows::Rows;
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
    /// Where a sample lies: among those before if `y` is below zero.
    #[inline(always)]
    fn place(&self, x: usize, y: isize) -> (bool, usize) {
        match usize::try_from(y) {
            Ok(y) => (false, self.first + y * self.stride + x),
            Err(_) => {
                let many = self.before.len() / self.stride;
                let y = many.saturating_sub(y.unsigned_abs());
                (true, self.first + y * self.stride + x)
            }
        }
    }
    #[inline(always)]
    fn eight(&self, x: usize, y: isize) -> [u8; 8] {
        let (before, at) = self.place(x, y);
        let from = if before { &*self.before } else { &*self.now };
        *from[at..].first_chunk().expect("eight at least")
    }
    #[inline(always)]
    pub fn put<const N: usize>(&mut self, x: usize, y: isize, line: [u8; N]) {
        let (before, at) = self.place(x, y);
        let to = if before {
            &mut *self.before
        } else {
            &mut *self.now
        };
        *to[at..].first_chunk_mut().expect("as many") = line;
    }
    /// The edge above line `y`, eight samples of it, between lines that lie `step` apart.
    #[inline(always)]
    fn level(&mut self, x: usize, y: isize, step: isize, q: I16x8, which: Which) {
        let first = y - 4 * step;
        let v = match usize::try_from(first) {
            Ok(first) => {
                let from = &self.now[self.first + first * self.stride + x..];
                let mut lines = Rows::<u8, 8>::new(from, self.stride * step as usize, 8);
                std::array::from_fn(|_| I16x8::of_bytes(*lines.next().expect("eight")))
            }
            Err(_) => {
                std::array::from_fn(|i| I16x8::of_bytes(self.eight(x, first + i as isize * step)))
            }
        };
        if let Some([above, below]) = smoothed(&v, q, which) {
            self.put(x, y - step, above.bytes());
            self.put(x, y, below.bytes());
        }
    }
    /// The edge above line `y`, the fifth or the sixth one of its row, between lines of the same field: the
    /// first two of these are those kept of the row above.
    fn level_near(&mut self, x: usize, y: isize, q: I16x8, kept: &[u8]) {
        let field = y as usize & 1;
        let wide = kept.len() / 4;
        let v = std::array::from_fn(|i| {
            I16x8::of_bytes(match i {
                0 | 1 => *kept[(i * 2 + field) * wide + x..]
                    .first_chunk()
                    .expect("eight"),
                _ => self.eight(x, y - 8 + i as isize * 2),
            })
        });
        if let Some([above, below]) = smoothed(&v, q, Which::BOTH) {
            self.put(x, y - 2, above.bytes());
            self.put(x, y, below.bytes());
        }
    }
    /// The edge before sample `x` of eight lines.
    #[inline(always)]
    fn upright(&mut self, x: usize, lines: [isize; 8], q: I16x8, which: Which) {
        let v = turned(lines.map(|y| I16x8::of_bytes(self.eight(x - 4, y))));
        if let Some([left, right]) = smoothed(&v, q, which) {
            let (left, right) = (left.bytes(), right.bytes());
            for (i, y) in lines.into_iter().enumerate() {
                self.put(x - 1, y, [left[i], right[i]]);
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
/// The last four lines of the row above, of each plane, as they were before the edges between its columns
/// came: where a picture has both fields, those between its lines come first for all of it.
pub(super) type Kept = [Vec<u8>; 3];
const PLAIN: [isize; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
impl Smooth<'_> {
    /// `y`: which row of the band at hand that is. (Below zero: of the one before.)
    pub fn row(&self, planes: &mut [Lines; 3], y: isize, kept: &mut Kept) {
        let q = I16x8::all(i16::from(self.q));
        if self.edges == Edges::Woven {
            self.woven(planes, y, q, kept);
            self.woven_upright(planes, y, q);
            return;
        }
        for (c, plane) in planes.iter_mut().enumerate() {
            let size = if c == 0 { 2 } else { 1 };
            self.level(plane, c, y * size * 8, q);
            for i in 0..size {
                self.upright(plane, c, i as usize, (y * size + i) * 8, q);
            }
        }
    }
    /// The number of a block in its macroblock.
    fn block(c: usize, x: usize, y: usize) -> usize {
        match c {
            0 => y * 2 + x,
            c => 3 + c,
        }
    }
    fn level(&self, plane: &mut Lines, c: usize, y: isize, q: I16x8) {
        let size = if c == 0 { 2 } else { 1 };
        // All those of whole blocks come before those within them: first the one above the lower blocks, and
        // that below the row.
        for (i, Square { seen, .. }) in self.row.iter().enumerate() {
            for x in 0..size {
                let at = (i * size + x) * 8;
                if c == 0 {
                    let which = match self.edges {
                        Edges::Unlike => seen.above(x + 2, seen, x),
                        _ => Which::BOTH,
                    };
                    if which != Which::NONE {
                        plane.level(at, y + 8, 1, q, which);
                    }
                }
                if let Some(below) = self.below {
                    let which = match self.edges {
                        Edges::Unlike => {
                            let last = Self::block(c, x, size - 1);
                            below[i].seen.above(Self::block(c, x, 0), seen, last)
                        }
                        _ => Which::BOTH,
                    };
                    if which != Which::NONE {
                        plane.level(at, y + size as isize * 8, 1, q, which);
                    }
                }
            }
        }
        if self.edges == Edges::All {
            return;
        }
        for (i, Square { seen, .. }) in self.row.iter().enumerate() {
            for (x, k) in (0..size).flat_map(|x| (0..size).map(move |k| (x, k))) {
                let [which, _] = seen.within(Self::block(c, x, k));
                if which != Which::NONE {
                    plane.level((i * size + x) * 8, y + k as isize * 8 + 4, 1, q, which);
                }
            }
        }
    }
    /// Those between columns, of eight lines from `y` on: the first ones of the row, or (`down`) the others.
    fn upright(&self, plane: &mut Lines, c: usize, down: usize, y: isize, q: I16x8) {
        let size = if c == 0 { 2 } else { 1 };
        let lines = PLAIN.map(|line| y + line);
        for (i, Square { seen, .. }) in self.row.iter().enumerate() {
            for x in 0..size {
                let which = match (self.edges, x) {
                    (_, 0) if i == 0 => continue,
                    (Edges::Unlike, 0) => {
                        let last = Self::block(c, size - 1, down);
                        seen.before(Self::block(c, 0, down), &self.row[i - 1].seen, last)
                    }
                    (Edges::Unlike, _) => {
                        seen.before(Self::block(c, 1, down), seen, Self::block(c, 0, down))
                    }
                    _ => Which::BOTH,
                };
                if which != Which::NONE {
                    plane.upright((i * size + x) * 8, lines, q, which);
                }
            }
        }
        if self.edges == Edges::All {
            return;
        }
        for (i, Square { seen, .. }) in self.row.iter().enumerate() {
            for x in 0..size {
                let [_, which] = seen.within(Self::block(c, x, down));
                if which != Which::NONE {
                    plane.upright((i * size + x) * 8 + 4, lines, q, which);
                }
            }
        }
    }

    /// Of a picture with both fields woven into one: lines of one field are never mixed with those of the
    /// other (figures 153 to 156).
    fn woven(&self, planes: &mut [Lines; 3], y: isize, q: I16x8, kept: &mut Kept) {
        let below = self.below.is_some();
        for (c, (plane, kept)) in planes.iter_mut().zip(kept).enumerate() {
            let size = if c == 0 { 16 } else { 8 };
            let wide = self.row.len() * size;
            let y = y * size as isize;
            kept.resize(wide * 4, 0);
            for (i, Square { seen, .. }) in self.row.iter().enumerate() {
                for (field, x) in (0..2).flat_map(|field| (0..size / 8).map(move |x| (field, x))) {
                    let at = i * size + x * 8;
                    if c == 0 {
                        self.woven_luma(plane, seen, (at, y, field), x, q, kept);
                        continue;
                    }
                    // (Its first edge goes down into the row below.)
                    if below && !self.first && seen.split_level(3 + c) {
                        plane.level_near(at, y + field + 4, q, kept);
                    }
                    if below {
                        plane.level(at, y + field + 8, 2, q, Which::BOTH);
                    }
                }
            }
            for (i, line) in kept.chunks_exact_mut(8).enumerate() {
                let (y, x) = (
                    y + size as isize - 4 + (i * 8 / wide) as isize,
                    i * 8 % wide,
                );
                line.copy_from_slice(&plane.eight(x, y));
            }
        }
    }
    /// The edges of a field of one half of a macroblock of luma: its left blocks (`x`: 0), or the others.
    fn woven_luma(
        &self,
        plane: &mut Lines,
        seen: &Seen,
        (at, y, field): (usize, isize, isize),
        x: usize,
        q: I16x8,
        kept: &[u8],
    ) {
        let (all, below) = (Which::BOTH, self.below.is_some());
        let y = y + field;
        if seen.split {
            if seen.split_level(field as usize * 2 + x) {
                plane.level(at, y + 8, 2, q, all);
            }
        } else {
            if !self.first && seen.split_level(x) {
                plane.level_near(at, y + 4, q, kept);
            }
            plane.level(at, y + 8, 2, q, all);
            if below && seen.split_level(2 + x) {
                plane.level(at, y + 12, 2, q, all);
            }
        }
        if below {
            plane.level(at, y + 16, 2, q, all);
        }
    }
    fn woven_upright(&self, planes: &mut [Lines; 3], y: isize, q: I16x8) {
        let [luma, chroma @ ..] = planes;
        for (i, Square { seen, .. }) in self.row.iter().enumerate() {
            for field in 0..2 {
                let lines = PLAIN.map(|line| y * 16 + field + line * 2);
                for x in 0..2 {
                    // (Which block has the first four of these lines, and which the others.)
                    let blocks = match seen.split {
                        true => [field as usize * 2 + x; 2],
                        false => [x, 2 + x],
                    };
                    let [one, other] = blocks.map(|block| seen.split_upright(block));
                    let which = Which::of(one, other);
                    let at = (i * 2 + x) * 8;
                    if which != Which::NONE {
                        luma.upright(at + 4, lines, q, which);
                    }
                    if at + 8 < self.row.len() * 16 {
                        luma.upright(at + 8, lines, q, Which::BOTH);
                    }
                }
            }
            let lines = [0, 2, 4, 6, 1, 3, 5, 7].map(|line| y * 8 + line);
            for (c, plane) in chroma.iter_mut().enumerate() {
                if seen.split_upright(4 + c) {
                    plane.upright(i * 8 + 4, lines, q, Which::BOTH);
                }
                if i + 1 < self.row.len() {
                    plane.upright(i * 8 + 8, lines, q, Which::BOTH);
                }
            }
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
