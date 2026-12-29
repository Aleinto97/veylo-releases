//! The filter over the edges of blocks and of transforms (8.8): a row of blocks of 64 x 64 after the
//! other, once all of it is made. In each of them the upright edges come first, then the level ones,
//! sixteen samples along them at a time.

use super::super::bands::{Sample, Shape};
use super::super::lanes::{columns_of, rows_of, turned, I16x8, U8x16};
use super::super::rows::RowsMut;

/// What is to be done with eight samples along an edge: the level in the lower six bits (0: nothing),
/// and above them how far: by the narrow filter alone (0), also by that over 8 samples (1), or by that
/// over 16 (2).
type Kind = u8;
/// One for each of eight units (blocks of 8 x 8 samples of a plane) beside each other, the first one
/// in the lowest byte.
type Kinds = u64;
const EACH: u64 = 0x0101_0101_0101_0101;
/// Which of eight units have an edge of a transform at their beginning, by its size.
const BEGIN: [Kinds; 4] = [!0, !0, 0x00ff_00ff_00ff_00ff, 0x0000_00ff_0000_00ff];
/// How far such an edge is smoothed. (Between blocks of 32 x 32 that is never by the narrow filter
/// alone.)
const REACH: [Kinds; 4] = [0x0000_0040_0000_0040, 0x40 * EACH, 0x80 * EACH, 0x80 * EACH];
/// Those of the units of a block of 64 x 64, line by line, of the upright edges and of the level ones:
/// the edge that each unit begins with, and the one within it, between transforms of 4 x 4.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Edges {
    first: [[Kinds; 8]; 2],
    inner: [[Kinds; 8]; 2],
}
/// What the edges of a block go by.
#[derive(Clone, Copy, Debug)]
pub(super) struct Outline {
    /// Its first row and column in blocks of 8 x 8, and how many there are of them.
    pub at: [usize; 2],
    pub size: [usize; 2],
    pub tx: u8,
    /// The edges of its transforms are smoothed, too, not only its own.
    pub inside: bool,
    pub level: u8,
}
impl Edges {
    /// Adds those of a block of a plane (8.8.2). `end`: the rows and columns of the picture, and
    /// `halved`: whether the plane has half its lines, and half its samples to a line.
    pub fn add(&mut self, b: &Outline, end: [usize; 2], halved: [bool; 2]) {
        // Of chroma at half the size only every other block of 8 x 8 says something.
        let half = halved.map(usize::from);
        if b.level == 0 || b.at[0] & half[0] != 0 || b.at[1] & half[1] != 0 {
            return;
        }
        let place = |i: usize| {
            let first = (b.at[i] & 7) >> half[i];
            let many = b.size[i].min(end[i] - b.at[i]);
            (first, (many + half[i]) >> half[i])
        };
        let ((y, high), (x, wide)) = (place(0), place(1));
        let tx = usize::from(b.tx & 3);
        // The last one of an odd number: beyond its middle there is no picture any more.
        let last = |i: usize| (halved[i] && end[i] % 2 == 1).then(|| end[i] - 1);
        let own = |i: usize| last(i).filter(|last| last & !7 == b.at[i] & !7);
        let [last_y, last_x] = [own(0), own(1)].map(|at| at.map(|at| (at & 7) >> 1));
        let across = (!0 >> (64 - 8 * wide)) << (8 * x);
        let kinds = u64::from(b.level) * EACH;
        // Upright ones: the same in every line.
        let mut line = (kinds | REACH[tx]) & across;
        let first = 0xff << (8 * x);
        let begins = if b.inside { BEGIN[tx] } else { 0 };
        line &= if b.at[1] > 0 {
            begins | first
        } else {
            begins & !first
        };
        if let (Some(last), 2..) = (last_x, tx) {
            // (A wide filter would look beyond the picture.)
            let last = 0xc0 << (8 * last);
            line = line & !last | (line & last) >> 1;
        }
        let small = tx == 0 && b.inside;
        let mut inner = if small { kinds & across } else { 0 };
        if let Some(last) = last_x {
            // (Of the level ones, too, none is smoothed along that column.)
            inner &= !(0xff << (8 * last));
        }
        for y in y..y + high {
            self.first[0][y & 7] |= line;
            self.inner[0][y & 7] |= inner;
        }
        // Level ones.
        for i in 0..high {
            let (y, at) = (y + i, b.at[0] > 0);
            let begins = b.inside && BEGIN[tx] >> (8 * y) & 1 == 1;
            if at && (i == 0 || begins) || !at && i > 0 && begins {
                let mut reach = (REACH[tx] >> (8 * y)) as u8;
                if last_y == Some(y) {
                    reach = reach.min(0x40);
                }
                self.first[1][y & 7] |= (kinds | (u64::from(reach) * EACH)) & across;
            }
            if last_y != Some(y) {
                self.inner[1][y & 7] |= inner;
            }
        }
    }
}

/// How strongly edges are smoothed, by level.
pub(super) struct Smooth {
    /// How far neighbours may differ for an edge to be one of coding: next to each other, and across
    /// the edge; and from where on they are rough. (Of level 0 none may.) Each eight times.
    limits: [[[u8; 8]; 3]; 64],
    /// The same for samples of more than 8 bits.
    deep: Box<[[[i16; 8]; 3]; 64]>,
    depth: u32,
}
/// The lines of a plane that a row of blocks changes: its own, and the last ones of the row above.
pub(super) struct Lines<'a, S> {
    pub now: &'a mut [S],
    pub before: &'a mut [S],
    pub stride: usize,
}

impl Smooth {
    pub fn new(sharpness: u8, depth: u32) -> Self {
        let less = match sharpness {
            0 => 0,
            1..=4 => 1,
            _ => 2,
        };
        let mut limits = [[[0; 8]; 3]; 64];
        for (level, out) in (0..).zip(&mut limits).skip(1) {
            let mut limit = level >> less;
            if sharpness > 0 {
                limit = limit.min(9 - sharpness);
            }
            let limit = limit.max(1);
            *out = [limit, 2 * (level + 2) + limit, level >> 4].map(|v| [v; 8]);
        }
        let deep = limits.map(|each| each.map(|limit| limit.map(|v| i16::from(v) << (depth - 8))));
        Self {
            limits,
            deep: Box::new(deep),
            depth,
        }
    }

    /// Smooths a row of blocks of 64 x 64. `edges`: those of luma and those of chroma, for each of
    /// them. `planes`: which ones there are, with their lines.
    pub fn row<S: Smoothed>(&self, edges: &[[Edges; 2]], shape: Shape, planes: &mut [Lines<S>]) {
        #[cfg(target_arch = "x86_64")]
        if super::super::kit::Avx2::there().is_some() {
            // SAFETY: the processor has what the function is made for.
            return unsafe { self.row_avx2(edges, shape, planes) };
        }
        self.row_with(edges, shape, planes);
    }
    /// The same, made for processors that have AVX2: its instructions say where a result goes, and so
    /// there are a quarter fewer.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    fn row_avx2<S: Smoothed>(&self, edges: &[[Edges; 2]], shape: Shape, planes: &mut [Lines<S>]) {
        self.row_with(edges, shape, planes);
    }
    #[inline(always)]
    fn row_with<S: Smoothed>(&self, edges: &[[Edges; 2]], shape: Shape, planes: &mut [Lines<S>]) {
        for (i, edges) in edges.iter().enumerate() {
            for (c, lines) in planes.iter_mut().enumerate() {
                let halved = shape.halved(c);
                let edges = &edges[usize::from(c > 0)];
                let (x, high) = ((i * 64) >> halved[0], 64 >> halved[1]);
                // (With its size known beforehand there is less to check.)
                if halved[0] == 0 {
                    self.upright::<S, 72>(lines, x, high, edges);
                    self.level::<S, 4, 64>(lines, x, high, edges);
                } else {
                    self.upright::<S, 40>(lines, x, high, edges);
                    self.level::<S, 2, 32>(lines, x, high, edges);
                }
            }
        }
    }

    /// Two lines of units at a time, from left to right. `W`: as many samples to a line as there are,
    /// and eight before them (or behind, where the picture begins).
    #[inline(always)]
    fn upright<S: Smoothed, const W: usize>(
        &self,
        lines: &mut Lines<S>,
        x: usize,
        high: usize,
        edges: &Edges,
    ) {
        let before = x.min(8);
        for y in (0..high / 8).step_by(2) {
            let of = |kinds: &[[Kinds; 8]; 2]| [kinds[0][y], kinds[0][y + 1]];
            let (first, inner) = (of(&edges.first), of(&edges.inner));
            if first[0] | first[1] | inner[0] | inner[1] == 0 {
                continue;
            }
            let [first, inner] = [first, inner].map(|kinds| kinds.map(Kinds::to_le_bytes));
            let from = &mut lines.now[y * 8 * lines.stride + x - before..];
            let rows = RowsMut::<S, W>::new(from, lines.stride, 16).some();
            let mut rows: [&mut [S; W]; 16] = rows.expect("as many");
            for i in 0..W / 8 - 1 {
                let at = before + i * 8;
                let kinds = [first[0][i], first[1][i]];
                if kinds != [0; 2] {
                    self.upright_edge(&mut rows, at, kinds);
                }
                let kinds = [inner[0][i], inner[1][i]];
                if kinds != [0; 2] {
                    self.upright_edge(&mut rows, at + 4, kinds);
                }
            }
        }
    }
    #[inline(always)]
    fn upright_edge<S: Smoothed, const W: usize>(
        &self,
        rows: &mut [&mut [S; W]; 16],
        x: usize,
        kinds: [Kind; 2],
    ) {
        #[inline(always)]
        fn eight<S: Smoothed, const W: usize>(rows: &[&mut [S; W]; 16], x: usize) -> [S::Row; 8] {
            S::columns(std::array::from_fn(|y| {
                *rows[y][x..].first_chunk().expect("eight")
            }))
        }
        #[inline(always)]
        fn put<S: Smoothed, const W: usize>(
            rows: &mut [&mut [S; W]; 16],
            x: usize,
            columns: [S::Row; 8],
        ) {
            for (row, new) in rows.iter_mut().zip(S::rows(columns)) {
                *row[x..].first_chunk_mut().expect("eight") = new;
            }
        }
        let (p, q, changed) = if kinds[0].max(kinds[1]) >> 6 == 2 {
            let (mut p, mut q) = (eight(rows, x - 8), eight(rows, x));
            p.reverse();
            let changed = smooth(&mut p, &mut q, kinds, self);
            if changed > 3 {
                p.reverse();
                put(rows, x - 8, p);
                put(rows, x, q);
                return;
            }
            ([p[0], p[1], p[2], p[3]], [q[0], q[1], q[2], q[3]], changed)
        } else {
            let [a, b, c, d, e, f, g, h] = eight(rows, x - 4);
            let (mut p, mut q) = ([d, c, b, a], [e, f, g, h]);
            let changed = smooth(&mut p, &mut q, kinds, self);
            (p, q, changed)
        };
        if changed > 0 {
            let all = [p[3], p[2], p[1], p[0], q[0], q[1], q[2], q[3]];
            put(rows, x - 4, all);
        }
    }

    /// Two units side by side at a time, line by line. `P`: how many pairs there are, which are `W`
    /// samples to a line.
    #[inline(always)]
    fn level<S: Smoothed, const P: usize, const W: usize>(
        &self,
        lines: &mut Lines<S>,
        x: usize,
        high: usize,
        edges: &Edges,
    ) {
        let stride = lines.stride;
        for y in 0..high / 8 {
            let (first, inner) = (edges.first[1][y], edges.inner[1][y]);
            if first != 0 {
                let (above, below) = match y {
                    0 => {
                        let from = lines.before.len().saturating_sub(8 * stride);
                        (&mut lines.before[from..], &mut *lines.now)
                    }
                    _ => {
                        let (above, below) = lines.now.split_at_mut(y * 8 * stride);
                        (&mut above[(y * 8 - 8) * stride..], below)
                    }
                };
                let mut above: [_; 8] = pieces::<S, P, W, 8>(above, stride, x);
                above.reverse();
                let mut below: [_; 8] = pieces::<S, P, W, 8>(below, stride, x);
                self.level_edge::<S, P, 8>(&mut above, &mut below, first);
            }
            if inner != 0 {
                let (above, below) = lines.now.split_at_mut((y * 8 + 4) * stride);
                // (The four nearest: the narrow filter asks for no more.)
                let above = &mut above[y * 8 * stride..];
                let mut above: [_; 4] = pieces::<S, P, W, 4>(above, stride, x);
                above.reverse();
                let mut below: [_; 4] = pieces::<S, P, W, 4>(below, stride, x);
                self.level_edge::<S, P, 4>(&mut above, &mut below, inner);
            }
        }
    }
    /// `N`: how many lines there are on either side.
    #[inline(always)]
    fn level_edge<S: Smoothed, const P: usize, const N: usize>(
        &self,
        above: &mut [&mut [[S; 16]; P]; N],
        below: &mut [&mut [[S; 16]; P]; N],
        kinds: Kinds,
    ) {
        let kinds = kinds.to_le_bytes();
        for i in 0..P {
            let kinds = [kinds[2 * i], kinds[2 * i + 1]];
            if kinds == [0; 2] {
                continue;
            }
            // (Eight on either side are looked at only where the filter reaches over 16.)
            if N == 8 && kinds[0].max(kinds[1]) >> 6 == 2 {
                self.level_piece::<S, P, N, 8>(above, below, i, kinds);
            } else {
                self.level_piece::<S, P, N, 4>(above, below, i, kinds);
            }
        }
    }
    /// Piece `i` of an edge, by the `K` nearest lines.
    #[inline(always)]
    fn level_piece<S: Smoothed, const P: usize, const N: usize, const K: usize>(
        &self,
        above: &mut [&mut [[S; 16]; P]; N],
        below: &mut [&mut [[S; 16]; P]; N],
        i: usize,
        kinds: [Kind; 2],
    ) {
        let mut p: [_; K] = std::array::from_fn(|k| S::row(&above[k][i]));
        let mut q: [_; K] = std::array::from_fn(|k| S::row(&below[k][i]));
        let changed = smooth(&mut p, &mut q, kinds, self);
        for k in 0..changed.min(K) {
            (above[k][i], below[k][i]) = (S::out(p[k]), S::out(q[k]));
        }
    }
}
/// `N` lines from sample `x` on, `P` pieces of sixteen to each.
#[inline(always)]
fn pieces<S, const P: usize, const W: usize, const N: usize>(
    plane: &mut [S],
    stride: usize,
    x: usize,
) -> [&mut [[S; 16]; P]; N] {
    let lines = RowsMut::<S, W>::new(&mut plane[x..], stride, N).some::<N>();
    lines.expect("as many").map(|line| {
        let pieces = line.as_chunks_mut().0.first_chunk_mut();
        pieces.expect("as many")
    })
}

/// Samples the filter works on.
pub(super) trait Smoothed: Sample {
    type Row: Row;
    fn row(v: &[Self; 16]) -> Self::Row;
    fn out(row: Self::Row) -> [Self; 16];
    /// Of sixteen lines of eight, and the way back.
    fn columns(rows: [[Self; 8]; 16]) -> [Self::Row; 8];
    fn rows(columns: [Self::Row; 8]) -> [[Self; 8]; 16];
}
/// Sixteen of them, as they are reckoned with. What compares gives all ones or zeros.
pub(super) trait Row: Copy {
    fn none() -> Self;
    /// The limits of two levels ([`Smooth::limits`]), eight times each.
    fn limits(with: &Smooth, kinds: [Kind; 2], which: usize) -> Self;
    /// What of 8 bits is one.
    fn one(with: &Smooth) -> Self;
    /// Where the kinds reach so far at least.
    fn reaches(kinds: [Kind; 2], least: usize) -> Self;
    /// How far they are from each other.
    fn apart(self, other: Self) -> Self;
    fn most(self, other: Self) -> Self;
    /// Twice this and half the other.
    fn step(self, other: Self) -> Self;
    /// Not above the other.
    fn up_to(self, other: Self) -> Self;
    fn both(self, other: Self) -> Self;
    /// This and not the other.
    fn but(self, other: Self) -> Self;
    fn any(self) -> bool;
    fn choose(self, one: Self, other: Self) -> Self;
    /// The narrow filter (8.8.5.2) where `on` says so, for the four samples around the edge. `rough`:
    /// where only the two inner ones are to change.
    fn narrow(around: [Self; 4], on: Self, rough: Self, with: &Smooth) -> [Self; 4];
    /// The wide ones (8.8.5.3): of the samples before the edge and behind it, from the farthest that
    /// changes on.
    fn wide_8(p: &[Self; 4], q: &[Self; 4]) -> [Self; 6];
    fn wide_16(p: &[Self; 8], q: &[Self; 8]) -> [Self; 14];
}

/// Sixteen times the samples before an edge and behind it, the nearest first (8.8.5): the first eight
/// of one kind, and the others of theirs. Says how many on either side are changed. (`K`: eight on
/// either side where one of them reaches over 16, four elsewhere.)
#[inline(always)]
fn smooth<R: Row, const K: usize>(
    p: &mut [R; K],
    q: &mut [R; K],
    kinds: [Kind; 2],
    with: &Smooth,
) -> usize {
    let near = p[1].apart(p[0]).most(q[1].apart(q[0]));
    let mut far = near;
    for side in [&*p, &*q] {
        far = far.most(side[2].apart(side[1]).most(side[3].apart(side[2])));
    }
    let step = p[0].apart(q[0]).step(p[1].apart(q[1]));
    let on = far
        .up_to(R::limits(with, kinds, 0))
        .both(step.up_to(R::limits(with, kinds, 1)));
    if !on.any() {
        return 0;
    }
    // Where the filter over 8 samples works, and where that over 16.
    let reach = kinds[0].max(kinds[1]) >> 6;
    let one = R::one(with);
    let like_the_first = |from: std::ops::Range<usize>, first: R| {
        let each = from.map(|i| p[i].apart(p[0]).most(q[i].apart(q[0])));
        each.fold(first, R::most).up_to(one)
    };
    let mut flat = R::none();
    if reach > 0 {
        flat = like_the_first(2..4, near)
            .both(on)
            .both(R::reaches(kinds, 1));
    }
    let some_flat = reach > 0 && flat.any();
    let mut flatter = R::none();
    if K == 8 && some_flat {
        flatter = like_the_first(4..8, R::none())
            .both(flat)
            .both(R::reaches(kinds, 2));
    }
    let (p_old, q_old) = (*p, *q);
    if !some_flat || on.but(flat).any() {
        let rough = near.up_to(R::limits(with, kinds, 2));
        [p[1], p[0], q[0], q[1]] = R::narrow([p[1], p[0], q[0], q[1]], on, on.but(rough), with);
    }
    if !some_flat {
        return 2;
    }
    let four = |v: &[R; K]| *v.first_chunk().expect("four at least");
    let made = R::wide_8(&four(&p_old), &four(&q_old));
    for i in 0..3 {
        p[i] = flat.choose(made[2 - i], p[i]);
        q[i] = flat.choose(made[3 + i], q[i]);
    }
    let (Some(p_old), Some(q_old)) = (p_old.first_chunk(), q_old.first_chunk()) else {
        return 3;
    };
    if !flatter.any() {
        return 3;
    }
    let made = R::wide_16(p_old, q_old);
    for i in 0..7 {
        p[i] = flatter.choose(made[6 - i], p[i]);
        q[i] = flatter.choose(made[7 + i], q[i]);
    }
    7
}

impl Smoothed for u8 {
    type Row = U8x16;
    #[inline(always)]
    fn row(v: &[u8; 16]) -> U8x16 {
        U8x16::of(*v)
    }
    #[inline(always)]
    fn out(row: U8x16) -> [u8; 16] {
        row.get()
    }
    #[inline(always)]
    fn columns(rows: [[u8; 8]; 16]) -> [U8x16; 8] {
        columns_of(rows)
    }
    #[inline(always)]
    fn rows(columns: [U8x16; 8]) -> [[u8; 8]; 16] {
        rows_of(columns)
    }
}
impl Row for U8x16 {
    #[inline(always)]
    fn none() -> Self {
        Self::all(0)
    }
    #[inline(always)]
    fn limits(with: &Smooth, kinds: [Kind; 2], which: usize) -> Self {
        Self::halves(kinds.map(|kind| &with.limits[usize::from(kind & 63)][which]))
    }
    #[inline(always)]
    fn one(_: &Smooth) -> Self {
        Self::all(1)
    }
    #[inline(always)]
    fn reaches(kinds: [Kind; 2], least: usize) -> Self {
        const YES: [[[u8; 8]; 4]; 3] = [
            [[255; 8]; 4],
            [[0; 8], [255; 8], [255; 8], [255; 8]],
            [[0; 8], [0; 8], [255; 8], [255; 8]],
        ];
        Self::halves(kinds.map(|kind| &YES[least][usize::from(kind >> 6)]))
    }
    #[inline(always)]
    fn apart(self, other: Self) -> Self {
        self.apart(other)
    }
    #[inline(always)]
    fn most(self, other: Self) -> Self {
        self.max_8(other)
    }
    #[inline(always)]
    fn step(self, other: Self) -> Self {
        self.add_most_8(self).add_most_8(other.half())
    }
    #[inline(always)]
    fn up_to(self, other: Self) -> Self {
        self.up_to(other)
    }
    #[inline(always)]
    fn both(self, other: Self) -> Self {
        self.and_8(other)
    }
    #[inline(always)]
    fn but(self, other: Self) -> Self {
        self.and_not(other)
    }
    #[inline(always)]
    fn any(self) -> bool {
        self.any()
    }
    #[inline(always)]
    fn choose(self, one: Self, other: Self) -> Self {
        self.choose(one, other)
    }
    #[inline(always)]
    fn narrow(around: [Self; 4], on: Self, rough: Self, _: &Smooth) -> [Self; 4] {
        let [p1, p0, q0, q1] = around.map(Self::around_half);
        let inner = q0.sub_signed(p0);
        let by = rough.and_8(p1.sub_signed(q1));
        let by = by.add_signed(inner).add_signed(inner).add_signed(inner);
        let by = by.and_8(on);
        let ahead = by.add_signed(Self::all(4)).down_signed::<3>();
        let back = by.add_signed(Self::all(3)).down_signed::<3>();
        let outer = ahead.add_signed(Self::all(1)).down_signed::<1>();
        let outer = outer.and_not(rough);
        let out = [
            p1.add_signed(outer),
            p0.add_signed(back),
            q0.sub_signed(ahead),
            q1.sub_signed(outer),
        ];
        out.map(Self::around_half)
    }
    // Where the wide filters work, the samples on either side differ by one at most from the one at the
    // edge, and these two by 77 (an edge with more than that is none of coding): so each result is that
    // sample and a small number, which 8 bits hold as it is halved step by step.
    #[inline(always)]
    fn wide_8(p: &[Self; 4], q: &[Self; 4]) -> [Self; 6] {
        // The three on one side, from the nearest on.
        let side = |p: &[Self; 4], q: &[Self; 4]| {
            let [_, d1, d2, d3] = [0, 1, 2, 3].map(|i| p[i].sub_8(p[0]));
            let [e1, e2] = [1, 2].map(|i| q[i].sub_8(q[0]));
            let across = q[0].sub_8(p[0]);
            let two = d1.add_8(d2).add_8(Self::all(4));
            let near = two.add_8(d3).add_8(e1);
            // Each is eight times the first, and so much more: once, twice or three times the way
            // across, and what the others differ.
            let third = two.add_8(d2).add_8(d3).add_8(d3).add_8(d3).add_8(across);
            let second = near.add_8(d1).add_8(d3).down_signed::<1>().add_8(across);
            let first = near.add_8(e2).half_sum(across).add_8(across);
            [
                first.down_signed::<2>().add_8(p[0]),
                second.down_signed::<2>().add_8(p[0]),
                third.down_signed::<3>().add_8(p[0]),
            ]
        };
        let ([a, b, c], [d, e, f]) = (side(p, q), side(q, p));
        [c, b, a, d, e, f]
    }
    #[inline(always)]
    fn wide_16(p: &[Self; 8], q: &[Self; 8]) -> [Self; 14] {
        // The seven on one side, from the farthest on.
        let side = |p: &[Self; 8], q: &[Self; 8]| {
            let d: [Self; 8] = std::array::from_fn(|i| p[i].sub_8(p[0]));
            let across = q[0].sub_8(p[0]);
            // Sixteen times the first, and so much more: the way across so many times, and this.
            let far = d[7].add_8(d[7]);
            let far = far
                .add_8(far)
                .add_8(far)
                .add_8(d[7])
                .add_8(d[6])
                .add_8(Self::all(8));
            let mut more = (1..7).fold(far, |sum, i| sum.add_8(d[i]));
            let mut out = [p[0]; 7];
            for (i, out) in out.iter_mut().enumerate() {
                // (The bits of how many times, from the lowest on.)
                let times = i + 1;
                let mut v = more;
                for bit in 0..3 {
                    v = match times >> bit & 1 {
                        1 => v.half_sum(across),
                        _ => v.down_signed::<1>(),
                    };
                }
                *out = v.down_signed::<1>().add_8(p[0]);
                if i < 6 {
                    let (leaves, comes) = (d[6 - i], d[5 - i]);
                    let next = q[i + 1].sub_8(q[0]);
                    more = more.sub_8(d[7]).sub_8(leaves).add_8(comes).add_8(next);
                }
            }
            out
        };
        let (before, behind) = (side(p, q), side(q, p));
        std::array::from_fn(|i| if i < 7 { before[i] } else { behind[13 - i] })
    }
}

/// Numbers of 16 bits, of which 12 are used at most.
#[derive(Clone, Copy)]
pub(super) struct Deep([I16x8; 2]);
impl Deep {
    #[inline(always)]
    fn each(self, of: impl Fn(I16x8) -> I16x8) -> Self {
        Self(self.0.map(of))
    }
    #[inline(always)]
    fn with(self, other: Self, of: impl Fn(I16x8, I16x8) -> I16x8) -> Self {
        Self([of(self.0[0], other.0[0]), of(self.0[1], other.0[1])])
    }
}
impl Smoothed for u16 {
    type Row = Deep;
    #[inline(always)]
    fn row(v: &[u16; 16]) -> Deep {
        let (one, other) = v.split_at(8);
        Deep([one, other].map(|v| Self::lanes(v.first_chunk().expect("eight"))))
    }
    #[inline(always)]
    fn out(row: Deep) -> [u16; 16] {
        let mut out = [0; 16];
        for (out, row) in out.as_chunks_mut().0.iter_mut().zip(row.0) {
            *out = Self::of_lanes(row);
        }
        out
    }
    #[inline(always)]
    fn columns(rows: [[u16; 8]; 16]) -> [Deep; 8] {
        let half = |from: usize| turned(std::array::from_fn(|i| Self::lanes(&rows[from + i])));
        let (one, other) = (half(0), half(8));
        std::array::from_fn(|i| Deep([one[i], other[i]]))
    }
    #[inline(always)]
    fn rows(columns: [Deep; 8]) -> [[u16; 8]; 16] {
        let half = [0, 1].map(|h| turned(columns.map(|column| column.0[h])));
        std::array::from_fn(|i| Self::of_lanes(half[i / 8][i % 8]))
    }
}
impl Row for Deep {
    #[inline(always)]
    fn none() -> Self {
        Self([I16x8::all(0); 2])
    }
    #[inline(always)]
    fn limits(with: &Smooth, kinds: [Kind; 2], which: usize) -> Self {
        Self(kinds.map(|kind| I16x8::of(with.deep[usize::from(kind & 63)][which])))
    }
    #[inline(always)]
    fn one(with: &Smooth) -> Self {
        Self([I16x8::all(1 << (with.depth - 8)); 2])
    }
    #[inline(always)]
    fn reaches(kinds: [Kind; 2], least: usize) -> Self {
        Self(kinds.map(|kind| I16x8::all(-i16::from(usize::from(kind >> 6) >= least))))
    }
    #[inline(always)]
    fn apart(self, other: Self) -> Self {
        self.with(other, I16x8::away)
    }
    #[inline(always)]
    fn most(self, other: Self) -> Self {
        self.with(other, I16x8::max)
    }
    #[inline(always)]
    fn step(self, other: Self) -> Self {
        self.with(other, |a, b| a.add(a).add(b.down::<1>()))
    }
    #[inline(always)]
    fn up_to(self, other: Self) -> Self {
        self.with(other, I16x8::not_above)
    }
    #[inline(always)]
    fn both(self, other: Self) -> Self {
        self.with(other, I16x8::and)
    }
    #[inline(always)]
    fn but(self, other: Self) -> Self {
        self.with(other, |a, b| b.choose(I16x8::all(0), a))
    }
    #[inline(always)]
    fn any(self) -> bool {
        self.0[0].min(self.0[1]).any()
    }
    #[inline(always)]
    fn choose(self, one: Self, other: Self) -> Self {
        Self([0, 1].map(|h| self.0[h].choose(one.0[h], other.0[h])))
    }
    #[inline(always)]
    fn narrow(around: [Self; 4], on: Self, rough: Self, with: &Smooth) -> [Self; 4] {
        // (Less a half of the largest: so the ends are those of numbers with a sign.)
        let ends = 1i16 << (with.depth - 1);
        let (least, most) = (I16x8::all(-ends), I16x8::all(ends - 1));
        let within = |v: I16x8| v.within(least, most);
        let made = [0, 1].map(|h| {
            let [p1, p0, q0, q1] = around.map(|v| v.0[h].add(least));
            let inner = q0.sub(p0);
            let by = rough.0[h].and(within(p1.sub(q1)));
            let by = within(by.add(inner).add(inner).add(inner)).and(on.0[h]);
            let ahead = within(by.add(I16x8::all(4))).down::<3>();
            let back = within(by.add(I16x8::all(3))).down::<3>();
            let outer = ahead.add(I16x8::all(1)).down::<1>();
            let outer = rough.0[h].choose(I16x8::all(0), outer);
            let out = [p1.add(outer), p0.add(back), q0.sub(ahead), q1.sub(outer)];
            out.map(|v| within(v).sub(least))
        });
        std::array::from_fn(|i| Self([made[0][i], made[1][i]]))
    }
    #[inline(always)]
    fn wide_8(p: &[Self; 4], q: &[Self; 4]) -> [Self; 6] {
        let made = wide_halves::<4, 3>(p.map(|v| v.0), q.map(|v| v.0));
        let sum = |i: usize| Self([made[0][i], made[1][i]]);
        std::array::from_fn(|i| sum(i).each(|v| v.add(I16x8::all(4)).down_unsigned::<3>()))
    }
    #[inline(always)]
    fn wide_16(p: &[Self; 8], q: &[Self; 8]) -> [Self; 14] {
        // (Sixteen times 12 bits: 16 without a sign hold them.)
        let made = wide_halves::<8, 7>(p.map(|v| v.0), q.map(|v| v.0));
        let sum = |i: usize| Self([made[0][i], made[1][i]]);
        std::array::from_fn(|i| sum(i).each(|v| v.add(I16x8::all(8)).down_unsigned::<4>()))
    }
}
/// The sums of a wide filter ([`wide`]) for two times eight samples.
#[inline(always)]
fn wide_halves<const H: usize, const N: usize>(
    p: [[I16x8; 2]; H],
    q: [[I16x8; 2]; H],
) -> [[I16x8; 14]; 2] {
    [0, 1].map(|h| wide::<H, N>(&p.map(|v| v[h]), &q.map(|v| v[h])))
}
/// The sums of `2 * H` neighbours of each sample, itself twice and those beyond the last one `H - 1`
/// steps from the edge as that one; from the farthest changed before the edge to that behind it.
#[inline(always)]
fn wide<const H: usize, const N: usize>(p: &[I16x8; H], q: &[I16x8; H]) -> [I16x8; 14] {
    // Place `i` counts from the farthest one before the edge.
    let v = |i: usize| if i < H { p[H - 1 - i] } else { q[i - H] };
    let last = 2 * H - 1;
    // Around place 1: the first one counts `N` times, which is once less than a power of two.
    let mut first = v(0);
    for _ in 0..H.ilog2() {
        first = first.add(first);
    }
    let mut sum = first.sub(v(0)).add(v(1));
    for i in 1..=H {
        sum = sum.add(v(i));
    }
    let mut out = [sum; 14];
    for (i, out) in out[..2 * N].iter_mut().enumerate().skip(1) {
        // From around place `i` to around place `i + 1`.
        let more = v(i + 1).sub(v(i));
        let ends = v((i + 1 + N).min(last)).sub(v(i.saturating_sub(N)));
        sum = sum.add(more).add(ends);
        *out = sum;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Samples across an edge as the standard has them smoothed (8.8.5): `v[8]` is the first one
    /// behind it.
    fn book(v: &mut [i32; 16], size: u8, [limit, blimit, thresh]: [i32; 3], depth: u32) {
        let (p, q) = (|i: usize| 7 - i, |i: usize| 8 + i);
        let d = |a: usize, b: usize| (v[a] - v[b]).abs();
        let high = d(p(1), p(0)) > thresh || d(q(1), q(0)) > thresh;
        let near = (0..3).all(|i| d(p(i + 1), p(i)) <= limit && d(q(i + 1), q(i)) <= limit);
        if !near || d(p(0), q(0)) * 2 + d(p(1), q(1)) / 2 > blimit {
            return;
        }
        let one = 1 << (depth - 8);
        let flat = |r: std::ops::Range<usize>| {
            r.into_iter()
                .all(|i| d(p(i), p(0)) <= one && d(q(i), q(0)) <= one)
        };
        let log2 = match size {
            _ if size == 0 || !flat(1..4) => 0,
            _ if size == 1 || !flat(4..8) => 3,
            _ => 4,
        };
        if log2 == 0 {
            let half = 0x80 << (depth - 8);
            let clamp = |v: i32| v.clamp(-(1 << (depth - 1)), (1 << (depth - 1)) - 1);
            let [ps1, ps0, qs0, qs1] = [v[p(1)], v[p(0)], v[q(0)], v[q(1)]].map(|v| v - half);
            let filter = if high { clamp(ps1 - qs1) } else { 0 };
            let filter = clamp(filter + 3 * (qs0 - ps0));
            let one = clamp(filter + 4) >> 3;
            let two = clamp(filter + 3) >> 3;
            v[q(0)] = clamp(qs0 - one) + half;
            v[p(0)] = clamp(ps0 + two) + half;
            if !high {
                let filter = (one + 1) >> 1;
                v[q(1)] = clamp(qs1 - filter) + half;
                v[p(1)] = clamp(ps1 + filter) + half;
            }
            return;
        }
        let n = (1i32 << (log2 - 1)) - 1;
        let old = *v;
        let at = |i: i32| old[(8 + i) as usize];
        for i in -n..n {
            let near: i32 = (-n..=n).map(|j| at((i + j).clamp(-(n + 1), n))).sum();
            v[(8 + i) as usize] = (at(i) + near + (1 << (log2 - 1))) >> log2;
        }
    }

    fn check<S: Smoothed>(depth: u32) {
        let mut rng = Rng(17);
        let mut changed = [0; 3];
        for round in 0..6000 {
            let sharpness = rng.below(8) as u8;
            let smooth = Smooth::new(sharpness, depth);
            // (One of the two units may have nothing to be done.)
            let kinds: [Kind; 2] = std::array::from_fn(|i| match rng.below(4) {
                0 if i == 1 => 0,
                _ => (1 + rng.below(63) + 64 * rng.below(3)) as Kind,
            });
            let level_edge = round % 2 == 0;
            // Two flat sides, more or less.
            let top = (1usize << depth) - 1;
            let (rough, high) = ([1, 2, 5, 40][rng.below(4)], rng.below(30) << (depth - 8));
            let base = rng.below(top - high);
            let stride = 32;
            let mut lines: Vec<S> = (0..stride * 24)
                .map(|i| {
                    let (x, y) = (i % stride, i / stride);
                    let behind = if level_edge { y >= 8 } else { x >= 8 };
                    let v =
                        base + if behind { high } else { 0 } + (rng.below(rough) << (depth - 8));
                    S::of(v.min(top) as i32)
                })
                .collect();
            let first = lines.clone();
            // The units it is about: two beside each other below line 8, or two below each other right
            // of column 8, from line 8 on.
            let mut edges = Edges::default();
            let [one, other] = kinds.map(u64::from);
            if level_edge {
                edges.first[1][0] = one | other << 8;
            } else {
                (edges.first[0][0], edges.first[0][1]) = (one, other);
            }
            let (before, now) = lines.split_at_mut(stride * 8);
            let mut planes = Lines {
                now,
                before,
                stride,
            };
            if level_edge {
                smooth.level::<S, 1, 16>(&mut planes, 8, 8, &edges);
            } else {
                smooth.upright::<S, 24>(&mut planes, 8, 16, &edges);
            }
            let mut right = first.clone();
            for k in 0..16 {
                let kind = kinds[k / 8];
                if kind == 0 {
                    continue;
                }
                let at = |i: usize| match level_edge {
                    true => i * stride + 8 + k,
                    false => (8 + k) * stride + i,
                };
                let mut v = std::array::from_fn(|i| first[at(i)].get());
                let old = v;
                let limits = smooth.limits[usize::from(kind & 63)];
                let limits = limits.map(|v| i32::from(v[0]) << (depth - 8));
                book(&mut v, kind >> 6, limits, depth);
                changed[usize::from(kind >> 6)] += usize::from(v != old);
                (0..16).for_each(|i| right[at(i)] = S::of(v[i]));
            }
            let same = lines.iter().zip(&right).all(|(a, b)| a.get() == b.get());
            assert!(same, "{kinds:?}, level {level_edge}, {depth}");
        }
        assert!(changed.iter().all(|many| *many > 1000), "{changed:?}");
    }
    #[test]
    fn edges_are_smoothed_as_the_book_says() {
        check::<u8>(8);
        check::<u16>(8);
        check::<u16>(10);
        check::<u16>(12);
    }

    /// Whether an edge is smoothed, and how far, is what the standard says (8.8.2, 8.8.3), for blocks
    /// of all sizes in pictures of all sizes.
    #[test]
    fn edges_are_those_of_the_book() {
        use crate::swdec::vp9::tables::{HIGH, WIDE};
        let mut rng = Rng(5);
        for round in 0..3000 {
            let end = [1 + rng.below(8), 1 + rng.below(20)];
            let halved = [round & 1 == 1, round & 2 == 2];
            // Blocks of 64 x 64 beside each other, each in pieces of one size.
            let mut edges = [Edges::default(); 3];
            let mut of: Vec<Option<(usize, Outline)>> = vec![None; 8 * 24];
            for (sb, edges) in edges[..end[1].div_ceil(8)].iter_mut().enumerate() {
                let size = 3 + rng.below(10);
                let (wide, high) = (usize::from(WIDE[size]), usize::from(HIGH[size]));
                for (y, x) in (0..8).step_by(high).flat_map(|y| {
                    let xs = (0..8).step_by(wide);
                    xs.map(move |x| (y, x + 8 * sb))
                }) {
                    if y >= end[0] || x >= end[1] {
                        continue;
                    }
                    let most = [1, 1, 1, 2, 2, 2, 3, 3, 3, 3][size - 3];
                    let outline = Outline {
                        at: [y, x],
                        size: [high, wide],
                        tx: rng.below(most + 1) as u8,
                        inside: rng.below(2) == 1,
                        level: rng.below(5) as u8,
                    };
                    // (Of chroma a transform is no larger than the block.)
                    let mut outline = outline;
                    let least =
                        (wide >> usize::from(halved[1])).min(high >> usize::from(halved[0]));
                    outline.tx = outline.tx.min(match least {
                        0 | 1 => 1,
                        2 => 2,
                        _ => 3,
                    });
                    edges.add(&outline, end, halved);
                    for (v, u) in (0..high).flat_map(|v| (0..wide).map(move |u| (v, u))) {
                        of[((y + v) & 7) * 24 + x + u] = Some((size, outline));
                    }
                }
            }
            for level in [false, true] {
                let (sub, other) = (
                    usize::from(halved[usize::from(!level)]),
                    usize::from(halved[usize::from(level)]),
                );
                for (edge, unit, sb) in (0..16usize >> sub)
                    .flat_map(|e| (0..8usize >> other).map(move |u| (e, u)))
                    .flat_map(|(e, u)| (0..3).map(move |sb| (e, u, sb)))
                {
                    // In samples of luma.
                    let along = edge * (4 << sub);
                    let across = (unit * 8) << other;
                    let (x, y) = match level {
                        false => (sb * 64 + along, across),
                        true => (sb * 64 + across, along),
                    };
                    let (half_y, half_x) = (usize::from(halved[0]), usize::from(halved[1]));
                    let (row, column) =
                        ((y >> 3 >> half_y) << half_y, (x >> 3 >> half_x) << half_x);
                    let block = of.get(row * 24 + column).copied().flatten();
                    let on = x < 8 * end[1] && y < 8 * end[0] && if level { y > 0 } else { x > 0 };
                    let mut right = 0;
                    if let (Some((size, b)), true) = (block, on) {
                        let size = if sub == 1 { size.max(6) } else { size };
                        let own = match level {
                            false => x % (8 * usize::from(WIDE[size])) == 0,
                            true => y % (8 * usize::from(HIGH[size])) == 0,
                        };
                        let odd = level && half_x == 1 && end[1] % 2 == 1 && edge % 2 == 1;
                        let tx = edge % (1 << b.tx) == 0 && !(odd && x + 8 >= end[1] * 8);
                        if b.level > 0 && (own || tx && b.inside) {
                            let mut reach = if b.tx == 0 && edge % 8 == 0 {
                                1
                            } else {
                                b.tx.min(2)
                            };
                            let last = match level {
                                false => half_x == 1 && x >> 3 == end[1] - 1,
                                true => half_y == 1 && y >> 3 == end[0] - 1,
                            };
                            if last && reach == 2 {
                                reach = 1;
                            }
                            right = b.level | reach << 6;
                        }
                    }
                    let kinds = if edge % 2 == 0 {
                        &edges[sb].first
                    } else {
                        &edges[sb].inner
                    };
                    let (line, place) = if level {
                        (edge / 2, unit)
                    } else {
                        (unit, edge / 2)
                    };
                    let made = kinds[usize::from(level)][line].to_le_bytes()[place];
                    assert_eq!(
                        made, right,
                        "{level} {edge} {unit} of {sb}, {end:?} {halved:?} {block:?}"
                    );
                }
            }
        }
    }
}
