//! The prediction of a block from the samples above it and to its left (8.5.1).

use super::super::bands::Sample;

/// The samples around a block of up to 32 x 32. Those that are not there have a value of their own.
pub(super) struct Around<S> {
    /// Twice as many as the block is wide, from the one above its first.
    pub above: [S; 64],
    pub left: [S; 32],
    pub corner: S,
}
impl<S: Sample> Default for Around<S> {
    fn default() -> Self {
        Self {
            above: [S::default(); 64],
            left: [S::default(); 32],
            corner: S::default(),
        }
    }
}

/// The modes, as they are numbered.
pub(super) const FLAT: u8 = 0;
pub(super) const DOWN: u8 = 1;
pub(super) const ACROSS: u8 = 2;
const LEFT_45: u8 = 3;
const RIGHT_135: u8 = 4;
const RIGHT_117: u8 = 5;
const RIGHT_153: u8 = 6;
const LEFT_207: u8 = 7;
const LEFT_63: u8 = 8;

/// Whether a mode looks at the samples above the next block on the right.
pub(super) fn looks_right(mode: u8) -> bool {
    matches!(mode, LEFT_45 | LEFT_63)
}

/// Makes a block of `4 << tx` samples a side at the beginning of `out`. `there`: whether there are
/// samples to the left and above.
pub(super) fn predict<S: Sample>(
    out: &mut [S],
    stride: usize,
    tx: u8,
    mode: u8,
    around: &Around<S>,
    there: [bool; 2],
    depth: u32,
) {
    match tx {
        0 => predict_of::<S, 4>(out, stride, mode, around, there, depth),
        1 => predict_of::<S, 8>(out, stride, mode, around, there, depth),
        2 => predict_of::<S, 16>(out, stride, mode, around, there, depth),
        _ => predict_of::<S, 32>(out, stride, mode, around, there, depth),
    }
}

/// The mean of two, and of three of which the middle one counts twice, rounded up.
#[inline(always)]
fn two<S: Sample>([a, b]: [S; 2]) -> S {
    a.mean(b)
}
#[inline(always)]
fn three<S: Sample>([a, b, c]: [S; 3]) -> S {
    S::of(((a.get() as u32 + 2 * b.get() as u32 + c.get() as u32 + 2) >> 2) as i32)
}
/// The means of all neighbours in a line, as many as there is room for.
#[inline(always)]
fn means<S: Sample, const K: usize>(line: &[S], out: &mut [S], of: impl Fn([S; K]) -> S) {
    for (out, v) in out.iter_mut().zip(line.array_windows::<K>()) {
        *out = of(*v);
    }
}

fn predict_of<S: Sample, const N: usize>(
    out: &mut [S],
    stride: usize,
    mode: u8,
    around: &Around<S>,
    there: [bool; 2],
    depth: u32,
) {
    let above: &[S; N] = around.above.first_chunk().expect("as many");
    let left: &[S; N] = around.left.first_chunk().expect("as many");
    let mut lines = out.chunks_mut(stride).take(N);
    // Each line of a slanted one is a part of the same longer line, or of two of them by turns.
    let mut slide = |line: [&[S]; 2], from: &dyn Fn(usize) -> usize| {
        for (y, out) in lines.by_ref().enumerate() {
            if let (Some(out), Some(line)) = (
                out.first_chunk_mut::<N>(),
                line[y & 1][from(y)..].first_chunk::<N>(),
            ) {
                *out = *line;
            }
        }
    };
    let last = left[N - 1];
    let mut one = [S::default(); 96];
    match mode {
        LEFT_45 => {
            means(&around.above[..2 * N], &mut one, three);
            // (The last one has no neighbours on the right.)
            one[2 * N - 2] = around.above[2 * N - 1];
            slide([&one, &one], &|y| y);
        }
        LEFT_63 => {
            let mut other = one;
            means(&around.above[..2 * N], &mut one, two);
            means(&around.above[..2 * N], &mut other, three);
            slide([&one, &other], &|y| y / 2);
        }
        LEFT_207 => {
            let mut more = [last; 34];
            more[..N].copy_from_slice(left);
            one[2 * N - 2..].fill(last);
            for (i, both) in one[..2 * N].as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let near = [more[i], more[i + 1], more[i + 2]];
                *both = [two([near[0], near[1]]), three(near)];
            }
            slide([&one, &one], &|y| 2 * y);
        }
        RIGHT_135 | RIGHT_117 | RIGHT_153 => {
            // From the lowest on the left over the corner to the last one above.
            let mut edge = [S::default(); 65];
            for (edge, left) in edge[..N].iter_mut().zip(left.iter().rev()) {
                *edge = *left;
            }
            edge[N] = around.corner;
            edge[N + 1..=2 * N].copy_from_slice(above);
            let edge = &edge[..=2 * N];
            // `threes[i]` is that around place `i + 1`.
            let mut threes = [S::default(); 64];
            means(edge, &mut threes, three);
            match mode {
                RIGHT_135 => slide([&threes, &threes], &|y| N - 1 - y),
                RIGHT_117 => {
                    let mut other = one;
                    means(&edge[N..], &mut one[N / 2..], two);
                    other[N / 2..N / 2 + N].copy_from_slice(&threes[N - 1..2 * N - 1]);
                    for k in 1..N / 2 {
                        one[N / 2 - k] = threes[N - 2 * k];
                        other[N / 2 - k] = threes[N - 1 - 2 * k];
                    }
                    slide([&one, &other], &|y| N / 2 - y / 2);
                }
                _ => {
                    for (i, both) in one[..2 * N].as_chunks_mut::<2>().0.iter_mut().enumerate() {
                        *both = [two([edge[i], edge[i + 1]]), threes[i]];
                    }
                    one[2 * N..3 * N - 2].copy_from_slice(&threes[N..2 * N - 2]);
                    slide([&one, &one], &|y| 2 * (N - 1 - y));
                }
            }
        }
        FLAT => {
            let sum = |line: &[S; N]| line.iter().map(|v| v.get()).sum::<i32>();
            let (n, log2) = (N as i32, N.ilog2());
            let v = match there {
                [true, true] => (sum(left) + sum(above) + n) >> (log2 + 1),
                [true, false] => (sum(left) + n / 2) >> log2,
                [false, true] => (sum(above) + n / 2) >> log2,
                _ => 1 << (depth - 1),
            };
            lines.for_each(|line| line[..N].fill(S::of(v)));
        }
        DOWN => lines.for_each(|line| line[..N].copy_from_slice(above)),
        ACROSS => {
            for (line, v) in lines.zip(left) {
                line[..N].fill(*v);
            }
        }
        _ => {
            let top = (1 << depth) - 1;
            for (line, left) in lines.zip(left) {
                let more = left.get() - around.corner.get();
                let Some(line) = line.first_chunk_mut::<N>() else {
                    return;
                };
                for (out, above) in line.iter_mut().zip(above) {
                    let v = above.get() as i16 + more as i16;
                    *out = S::of(i32::from(v.max(0).min(top as i16)));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// A block as the standard tells it, sample by sample.
    fn book(n: usize, mode: u8, a: &Around<u16>, there: [bool; 2], depth: u32) -> Vec<Vec<i32>> {
        let above = |i: i32| match i {
            -1 => i32::from(a.corner),
            i => i32::from(a.above[i as usize]),
        };
        let left = |i: i32| i32::from(a.left[i as usize]);
        let size = n as i32;
        let mut pred = vec![vec![0; n]; n];
        for i in 0..size {
            for j in 0..size {
                let before = |y: i32, x: i32| pred[y as usize][x as usize];
                let v = match mode {
                    DOWN => above(j),
                    ACROSS => left(i),
                    LEFT_45 if i + j + 2 < 2 * size => {
                        (above(i + j) + 2 * above(i + j + 1) + above(i + j + 2) + 2) >> 2
                    }
                    LEFT_45 => above(2 * size - 1),
                    LEFT_63 if i & 1 == 1 => {
                        let k = i / 2 + j;
                        (above(k) + 2 * above(k + 1) + above(k + 2) + 2) >> 2
                    }
                    LEFT_63 => (above(i / 2 + j) + above(i / 2 + j + 1) + 1) >> 1,
                    RIGHT_117 => match (i, j) {
                        (0, _) => (above(j - 1) + above(j) + 1) >> 1,
                        (1, 0) => (left(0) + 2 * above(-1) + above(0) + 2) >> 2,
                        (1, _) => (above(j - 2) + 2 * above(j - 1) + above(j) + 2) >> 2,
                        (2, 0) => (above(-1) + 2 * left(0) + left(1) + 2) >> 2,
                        (_, 0) => (left(i - 3) + 2 * left(i - 2) + left(i - 1) + 2) >> 2,
                        _ => before(i - 2, j - 1),
                    },
                    RIGHT_135 => match (i, j) {
                        (0, 0) => (left(0) + 2 * above(-1) + above(0) + 2) >> 2,
                        (0, _) => (above(j - 2) + 2 * above(j - 1) + above(j) + 2) >> 2,
                        (1, 0) => (above(-1) + 2 * left(0) + left(1) + 2) >> 2,
                        (_, 0) => (left(i - 2) + 2 * left(i - 1) + left(i) + 2) >> 2,
                        _ => before(i - 1, j - 1),
                    },
                    RIGHT_153 => match (i, j) {
                        (0, 0) => (left(0) + above(-1) + 1) >> 1,
                        (_, 0) => (left(i - 1) + left(i) + 1) >> 1,
                        (0, 1) => (left(0) + 2 * above(-1) + above(0) + 2) >> 2,
                        (1, 1) => (above(-1) + 2 * left(0) + left(1) + 2) >> 2,
                        (_, 1) => (left(i - 2) + 2 * left(i - 1) + left(i) + 2) >> 2,
                        (0, _) => (above(j - 3) + 2 * above(j - 2) + above(j - 1) + 2) >> 2,
                        _ => before(i - 1, j - 2),
                    },
                    LEFT_207 => {
                        // (Steps 1 to 5, from the lowest line up.)
                        let (mut i, mut j) = (i, j);
                        while j >= 2 && i < size - 1 {
                            (i, j) = (i + 1, j - 2);
                        }
                        match (i, j) {
                            _ if i == size - 1 => left(size - 1),
                            (_, 0) => (left(i) + left(i + 1) + 1) >> 1,
                            _ if i == size - 2 => (left(i) + 3 * left(i + 1) + 2) >> 2,
                            _ => (left(i) + 2 * left(i + 1) + left(i + 2) + 2) >> 2,
                        }
                    }
                    FLAT => {
                        let sum = |line: &dyn Fn(i32) -> i32| (0..size).map(line).sum::<i32>();
                        match there {
                            [true, true] => (sum(&left) + sum(&above) + size) / (2 * size),
                            [true, false] => (sum(&left) + size / 2) / size,
                            [false, true] => (sum(&above) + size / 2) / size,
                            _ => 1 << (depth - 1),
                        }
                    }
                    _ => (above(j) + left(i) - above(-1)).clamp(0, (1 << depth) - 1),
                };
                pred[i as usize][j as usize] = v;
            }
        }
        pred
    }

    #[test]
    fn blocks_are_those_of_the_book() {
        let mut rng = Rng(8);
        for round in 0..1200u32 {
            let depth = [8, 10, 12][(round % 3) as usize];
            let around: Around<u16> = Around {
                above: std::array::from_fn(|_| rng.below(1 << depth) as u16),
                left: std::array::from_fn(|_| rng.below(1 << depth) as u16),
                corner: rng.below(1 << depth) as u16,
            };
            let (tx, mode) = ((round / 3 % 4) as u8, (round / 12 % 10) as u8);
            let there = [rng.below(3) > 0, rng.below(3) > 0];
            let n = 4usize << tx;
            let mut out = vec![7u16; (n + 5) * n];
            predict(&mut out, n + 5, tx, mode, &around, there, depth);
            let right = book(n, mode, &around, there, depth);
            for (line, right) in out.chunks(n + 5).zip(right) {
                let line: Vec<i32> = line.iter().map(|v| i32::from(*v)).collect();
                assert_eq!(line[..n], right, "{n}, mode {mode}, {there:?}");
                assert_eq!(line[n..], [7; 5]);
            }
            if depth == 8 {
                let small = Around::<u8> {
                    above: around.above.map(|v| v as u8),
                    left: around.left.map(|v| v as u8),
                    corner: around.corner as u8,
                };
                let mut bytes = vec![7u8; (n + 5) * n];
                predict(&mut bytes, n + 5, tx, mode, &small, there, depth);
                assert!(bytes.iter().zip(&out).all(|(a, b)| u16::from(*a) == *b));
            }
        }
    }
}
