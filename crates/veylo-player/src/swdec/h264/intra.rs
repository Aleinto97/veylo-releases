//! The prediction of a macroblock and its parts from their neighbours (8.3).

use super::super::rows::{Rows, RowsMut};
use super::filter::{Places, Samples};
use super::slice::{Seen, Slice};

/// The neighbours of a part, or what is made of them: the corner stands here, the row above goes on from it, and
/// the column to the left goes back from it.
type Edge<S> = [S; 48];
const O: usize = 16;

/// Of each neighbour of a part of `N` x `N` samples: the mean of it and of the next one, rounded up; and the mean of
/// it, twice, and of the two beside it.
#[inline(always)]
fn means<S: Samples, const N: usize>(e: &Edge<S>) -> [Edge<S>; 2] {
    let (mut two, mut three) = ([S::default(); 48], [S::default(); 48]);
    let mut from = O - N;
    while from < O + 2 * N {
        let row = |at: usize| S::row(e[at..].first_chunk().expect("sixteen"));
        let (before, own, next) = (row(from - 1), row(from), row(from + 1));
        two[from..from + 16].copy_from_slice(&S::out(own.mean(next)));
        three[from..from + 16].copy_from_slice(&S::out(before.mean_down(next).mean(own)));
        from += 16;
    }
    [two, three]
}
/// The neighbours of an 8 x 8 part, smoothed before use (8.3.2.2.1).
fn smooth<S: Samples>(e: &mut Edge<S>, left: bool, up: bool, corner: bool) {
    // (The last ones on either side have themselves for a neighbour.)
    (e[O - 9], e[O + 17]) = (e[O - 8], e[O + 16]);
    let [_, mut three] = means::<S, 8>(e);
    let mix = |own: usize, next: usize| S::of((3 * e[own].get() + e[next].get() + 2) >> 2);
    if !corner {
        (three[O - 1], three[O + 1]) = (mix(O - 1, O - 2), mix(O + 1, O + 2));
        three[O] = e[O];
    } else {
        three[O] = match (up, left) {
            (true, true) => three[O],
            (true, false) => mix(O, O + 1),
            (false, true) => mix(O, O - 1),
            _ => e[O],
        };
    }
    if !left {
        three[O - 8..O].copy_from_slice(&e[O - 8..O]);
    }
    if !up {
        three[O + 1..O + 17].copy_from_slice(&e[O + 1..O + 17]);
    }
    *e = three;
}

/// A part of `N` x `N` samples from its neighbours, of which those to the left and above are there or not.
fn draw<S: Samples, const N: usize>(
    mut e: Edge<S>,
    mode: u8,
    (left, up): (bool, bool),
    out: RowsMut<S, N>,
) {
    // One sample goes on down its column, or along its line, or everywhere.
    if mode < 3 {
        let sum = |of: &[S]| of.iter().map(|v| v.get()).sum::<i32>();
        let line: [S; N] = match mode {
            0 => *e[O + 1..].first_chunk().expect("the row above"),
            1 => {
                for (y, line) in out.enumerate() {
                    *line = [e[(O - 1 - y) & 15]; N];
                }
                return;
            }
            _ => {
                let (above, beside) = (sum(&e[O + 1..=O + N]), sum(&e[O - N..O]));
                let (n, shift) = (N as i32, N.trailing_zeros());
                let average = match (up, left) {
                    (true, true) => (above + beside + n) >> (shift + 1),
                    (true, false) => (above + n / 2) >> shift,
                    (false, true) => (beside + n / 2) >> shift,
                    _ => above / n,
                };
                [S::of(average); N]
            }
        };
        out.for_each(|out| *out = line);
        return;
    }
    // (The last ones on either side go on.)
    (e[O - N - 1], e[O + 2 * N + 1]) = (e[O - N], e[O + 2 * N]);
    let [two, three] = means::<S, N>(&e);
    // Every line is a piece of these, or of one of them after the other.
    let line =
        |of: &[S], from: usize| -> [S; N] { *of[from..].first_chunk().expect("a line of it") };
    match mode {
        3 => {
            for (y, out) in out.enumerate() {
                *out = line(&three, O + 2 + y);
            }
        }
        4 => {
            for (y, out) in out.enumerate() {
                *out = line(&three, O - y);
            }
        }
        5 => {
            // Every other line is the one two above it, one sample on.
            let (mut even, mut odd) = ([S::default(); 12], [S::default(); 12]);
            even[3..3 + N].copy_from_slice(&two[O..O + N]);
            odd[3..3 + N].copy_from_slice(&three[O..O + N]);
            for i in 0..3 {
                even[i] = three[O - 5 + 2 * i];
                odd[i] = three[O - 6 + 2 * i];
            }
            for (y, out) in out.enumerate() {
                *out = line(if y % 2 == 0 { &even } else { &odd }, 3 - y / 2);
            }
        }
        6 => {
            // Each line is the one above it, two samples on.
            let mut all = [S::default(); 24];
            for i in 0..N {
                all[2 * i] = three[O - N + i];
                all[2 * i + 1] = two[O - N + i];
            }
            all[2 * N..3 * N].copy_from_slice(&three[O..O + N]);
            for (y, out) in out.enumerate() {
                *out = line(&all, 2 * N - 1 - 2 * y);
            }
        }
        7 => {
            for (y, out) in out.enumerate() {
                *out = match y % 2 {
                    0 => line(&two, O + 1 + y / 2),
                    _ => line(&three, O + 2 + y / 2),
                };
            }
        }
        _ => {
            let mut all = [e[O - N]; 24];
            for i in 0..N - 1 {
                all[2 * i] = two[O - 2 - i];
                all[2 * i + 1] = three[O - 2 - i];
            }
            for (y, out) in out.enumerate() {
                *out = line(&all, 2 * y);
            }
        }
    }
}

impl<S: Samples, const FILM: bool> Slice<'_, '_, S, FILM> {
    /// A part of `n` x `n` samples of luma, or of chroma that is made like it, whose first 4 x 4 block is
    /// (`bx`, `by`).
    pub fn predict_part(&mut self, c: usize, bx: usize, by: usize, n: usize, mode: u8) {
        match n {
            8 => self.part::<8>(c, bx, by, mode),
            _ => self.part::<4>(c, bx, by, mode),
        }
    }
    fn part<const N: usize>(&mut self, c: usize, bx: usize, by: usize, mode: u8) {
        // (Of a film it is luma itself.)
        let c = if FILM { 0 } else { c };
        let seen = &self.seen;
        let as_it_is = self.plain() && self.maker.own_way && mode < 2;
        let stride = self.step[c];
        let at = self.first[c] + by * 4 * stride + bx * 4;
        let depth = self.maker.depth[usize::from(c > 0)];
        let plane = &mut self.maker.band.planes[c];
        let wide = N / 4;
        let left = bx > 0 || seen.left[by & 3] && seen.left[(by + wide - 1) & 3];
        let up = by > 0 || seen.up;
        let corner = match (bx, by) {
            (0, _) => seen.corner[by & 3],
            (_, 0) => seen.up,
            _ => true,
        };
        let right = if bx + wide > 3 {
            by == 0 && seen.up_right
        } else if by == 0 {
            seen.up
        } else {
            // Made before it, in the order of the blocks.
            matches!((N, bx, by), (8, ..) | (_, 0 | 2, _) | (_, 1, 2))
        };
        let middle = S::of(1 << (depth - 1));
        let mut e = [middle; 48];
        if up {
            let above = &plane[at - stride..];
            e[O + 1..=O + N].copy_from_slice(&above[..N]);
            if right {
                e[O + 1 + N..=O + 2 * N].copy_from_slice(&above[N..2 * N]);
            } else {
                let last = e[O + N];
                e[O + 1 + N..=O + 2 * N].fill(last);
            }
        }
        if left {
            for (y, [v]) in Rows::<S, 1>::new(&plane[at - 1..], stride, N).enumerate() {
                e[(O - 1 - y) & 15] = *v;
            }
        }
        if corner {
            e[O] = plane[at - stride - 1];
        }
        if N == 8 && !as_it_is {
            smooth(&mut e, left, up, corner);
        }
        draw(
            e,
            mode,
            (left, up),
            RowsMut::<S, N>::new(&mut plane[at..], stride, N),
        );
    }

    /// The luma of a whole macroblock, or one of its chroma planes. `mode`: 0 down from above, 1
    /// across from the left, 2 the average, 3 a slope.
    pub fn predict_whole(&mut self, c: usize, mode: u32) {
        match self.side(c) {
            [16, _] => self.whole::<16, 16>(c, mode),
            [_, 8] => self.whole::<8, 8>(c, mode),
            _ => self.whole::<8, 16>(c, mode),
        }
    }
    fn whole<const W: usize, const H: usize>(&mut self, c: usize, mode: u32) {
        let Seen {
            left: rows_beside,
            up,
            corner: [up_left, ..],
            ..
        } = self.seen;
        let (at, stride) = (self.first[c], self.step[c]);
        let depth = self.maker.depth[usize::from(c > 0)];
        let middle = S::of(1 << (depth - 1));
        let plane = &mut self.maker.band.planes[c];
        let (mut above, mut beside) = ([middle; W], [middle; H]);
        if up {
            above.copy_from_slice(&plane[at - stride..][..W]);
        }
        if self.around.left {
            let lines = Rows::<S, 1>::new(&plane[at - 1..], stride, H);
            for (b, [v]) in beside.iter_mut().zip(lines) {
                *b = *v;
            }
        }
        let corner = match up_left {
            true => plane[at - stride - 1],
            false => middle,
        };
        let sum = |edge: &[S]| edge.iter().map(|v| v.get()).sum::<i32>();
        let out = RowsMut::<S, W>::new(&mut plane[at..], stride, H);
        match mode {
            0 => out.for_each(|row| *row = above),
            1 => {
                for (row, b) in out.zip(beside) {
                    *row = [b; W];
                }
            }
            // Luma has one average, chroma one for each 4 x 4 block.
            2 if W == 16 => {
                let average = match (up, rows_beside == [true; 4]) {
                    (true, true) => (sum(&above) + sum(&beside) + 16) >> 5,
                    (true, false) => (sum(&above) + 8) >> 4,
                    (false, true) => (sum(&beside) + 8) >> 4,
                    _ => middle.get(),
                };
                out.for_each(|row| *row = [S::of(average); W]);
            }
            2 => {
                let above = [0, 1].map(|x| up.then(|| sum(&above[4 * x..][..4])));
                let mut out = out;
                for (y, beside) in beside.as_chunks::<4>().0.iter().enumerate() {
                    // (Two rows of blocks of luma may be one of chroma.)
                    let [one, two] = match H {
                        8 => [2 * y, 2 * y + 1],
                        _ => [y; 2],
                    };
                    let seen = rows_beside[one & 3] && rows_beside[two & 3];
                    let beside = seen.then(|| sum(beside));
                    let average = |x: usize| {
                        // Off the diagonal the nearer edge alone counts.
                        let (a, b) = match (x > 0, y > 0) {
                            (true, false) if above[x].is_some() => (above[x], None),
                            (false, true) if beside.is_some() => (None, beside),
                            _ => (above[x], beside),
                        };
                        S::of(match (a, b) {
                            (Some(a), Some(b)) => (a + b + 4) >> 3,
                            (Some(v), None) | (None, Some(v)) => (v + 2) >> 2,
                            _ => middle.get(),
                        })
                    };
                    let mut line = [average(0); W];
                    line[4..].fill(average(1));
                    for row in out.by_ref().take(4) {
                        *row = line;
                    }
                }
            }
            _ => {
                let lean = |edge: &[S]| -> i32 {
                    let half = edge.len() / 2;
                    let of = |k: usize| {
                        let near = match (half - 1).checked_sub(k + 1) {
                            Some(near) => edge[near],
                            None => corner,
                        };
                        (k as i32 + 1) * (edge[half + k].get() - near.get())
                    };
                    let sum: i32 = (0..half).map(of).sum();
                    match half {
                        8 => (5 * sum + 32) >> 6,
                        _ => (34 * sum + 32) >> 6,
                    }
                };
                let (across, down) = (lean(&above), lean(&beside));
                let base = 16 * (above[W - 1].get() + beside[H - 1].get()) + 16;
                let top = (1 << depth) - 1;
                for (y, row) in out.enumerate() {
                    let base = base + down * (y as i32 + 1 - H as i32 / 2);
                    for (x, v) in row.iter_mut().enumerate() {
                        let x = across * (x as i32 + 1 - W as i32 / 2);
                        *v = S::of(((base + x) >> 5).clamp(0, top));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Every part is what the standard says of each of its samples (8.3.1.2 and 8.3.2.2).
    #[test]
    fn parts_are_as_each_sample_by_itself() {
        fn check<S: Samples, const N: usize>(rng: &mut Rng, top: i32) {
            let e: Edge<S> = std::array::from_fn(|_| S::of(rng.below(top as usize + 1) as i32));
            // (From the lowest neighbour on the left, by 0 for the corner, to the last one above.)
            let m = N as isize;
            let g = |i: isize| e[(O as isize + i.clamp(-m, 2 * m)) as usize].get();
            let two = |a: isize, b: isize| (g(a) + g(b) + 1) >> 1;
            let three = |a: isize, b: isize, c: isize| (g(a) + 2 * g(b) + g(c) + 2) >> 2;
            let sum = |from: isize, to: isize| (from..to).map(g).sum::<i32>();
            let (n, shift) = (N as i32, N.trailing_zeros());
            for (mode, (left, up)) in (0..9).flat_map(|mode| {
                [(true, true), (true, false), (false, true)].map(|there| (mode, there))
            }) {
                let right = |x: isize, y: isize| match mode {
                    0 => g(x + 1),
                    1 => g(-y - 1),
                    2 => match (left, up) {
                        (true, true) => (sum(-m, 0) + sum(1, m + 1) + n) >> (shift + 1),
                        (true, false) => (sum(-m, 0) + n / 2) >> shift,
                        _ => (sum(1, m + 1) + n / 2) >> shift,
                    },
                    3 => three(x + y + 1, x + y + 2, x + y + 3),
                    4 => three(x - y - 1, x - y, x - y + 1),
                    5 => {
                        let i = x - (y >> 1);
                        match 2 * x - y {
                            z if z < 0 => three(2 * x - y, 2 * x - y + 1, 2 * x - y + 2),
                            z if z & 1 == 0 => two(i, i + 1),
                            _ => three(i - 1, i, i + 1),
                        }
                    }
                    6 => {
                        let i = y - (x >> 1);
                        match 2 * y - x {
                            z if z < 0 => three(x - 2 * y, x - 2 * y - 1, x - 2 * y - 2),
                            z if z & 1 == 0 => two(-i, -i - 1),
                            _ => three(1 - i, -i, -i - 1),
                        }
                    }
                    7 => {
                        let i = x + (y >> 1);
                        match y & 1 {
                            0 => two(i + 1, i + 2),
                            _ => three(i + 1, i + 2, i + 3),
                        }
                    }
                    _ => {
                        let i = y + (x >> 1);
                        match (x + 2 * y) & 1 {
                            0 => two(-i - 1, -i - 2),
                            _ => three(-i - 1, -i - 2, -i - 3),
                        }
                    }
                };
                let mut out = [S::default(); 80];
                draw(e, mode, (left, up), RowsMut::<S, N>::new(&mut out, 10, N));
                for (i, v) in out.iter().enumerate() {
                    let (x, y) = (i % 10, i / 10);
                    let right = match x < N && y < N {
                        true => right(x as isize, y as isize),
                        false => 0,
                    };
                    assert_eq!(v.get(), right, "{N}, mode {mode}: {x} {y} of {top}");
                }
            }
        }
        let mut rng = Rng(3);
        for _ in 0..300 {
            check::<u8, 4>(&mut rng, 255);
            check::<u8, 8>(&mut rng, 255);
            check::<u16, 4>(&mut rng, 16_383);
            check::<u16, 8>(&mut rng, 1023);
        }
    }
}
