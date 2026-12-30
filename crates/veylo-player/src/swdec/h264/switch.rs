//! Slices that can take each other's place (8.6). Where a film goes over from one stream to another, both come to
//! the same picture there, though each makes it from another one: for that the prediction goes through the
//! transform and the quantiser as well, together with what the stream says of it.

use super::super::bands::Sample;
use super::residual::{add_4x4, scale};

/// What a slice says of it.
#[derive(Clone, Copy)]
pub(super) struct Switch {
    /// The quantiser of what a macroblock becomes, for luma.
    pub kept: i32,
    /// The stream speaks in steps of that quantiser: the slice is made to come to what another one comes to.
    /// (Otherwise in those of the macroblock's own one, as everywhere.)
    pub over: bool,
}
/// How the blocks of a plane are made.
pub(super) struct Steps<'a> {
    /// The two quantisers: of what the stream says, and of what the block becomes.
    pub told: i32,
    pub kept: i32,
    pub over: bool,
    /// What coefficients are multiplied by, for each step of a quantiser ([`super::residual::Factors`]).
    pub factors: &'a [[i32; 16]; 6],
}

/// One divided by the steps of a quantiser, times `2^15` and more, for each kind of place (8-419).
const PARTS: [[i64; 3]; 6] = [
    [13107, 5243, 8066],
    [11916, 4660, 7490],
    [10082, 4194, 6554],
    [9362, 3647, 5825],
    [8192, 3355, 5243],
    [7282, 2893, 4559],
];
/// The kind of a place in a block: 0 where neither its row nor its column is odd, 1 where both are.
fn kind(i: usize) -> usize {
    match (i / 4 % 2, i % 2) {
        (0, 0) => 0,
        (1, 1) => 1,
        _ => 2,
    }
}

impl Steps<'_> {
    /// How many steps of the second quantiser a coefficient is, times `2^-more`.
    fn steps(&self, v: i64, kind: usize, more: i32) -> i64 {
        let down = 15 + self.kept / 6 + more;
        let steps = (v.abs() * PARTS[(self.kept % 6) as usize][kind] + (1 << (down - 1))) >> down;
        if v < 0 {
            -steps
        } else {
            steps
        }
    }
    /// What the stream says in steps of the first one, as a coefficient of the transform the other way, times
    /// `2^more`.
    fn told(&self, level: i32, i: usize, more: i32) -> i64 {
        // (The squares of how long the transform makes each place.)
        const LONG: [i64; 3] = [16, 25, 20];
        let by = i64::from(self.factors[(self.told % 6) as usize][i]) * LONG[kind(i)];
        ((i64::from(level) * by) << (self.told / 6)) >> (10 - more)
    }
    /// A coefficient of the prediction, and what the stream says of it, together in steps of the second one.
    /// `more`: it is the sum of four averages.
    fn join(&self, predicted: i32, level: i32, i: usize, more: i32) -> i32 {
        let predicted = i64::from(predicted);
        let joined = if self.over {
            i64::from(level) + self.steps(predicted, kind(i), more)
        } else {
            self.steps(predicted + self.told(level, i, more), kind(i), more)
        };
        // (More than any stream that is right has.)
        joined.clamp(-(1 << 20), 1 << 20) as i32
    }
    /// The way back.
    fn back(&self, steps: i32, i: usize) -> i32 {
        scale(
            steps,
            self.factors[(self.kept % 6) as usize][i],
            self.kept / 6,
            4,
        )
    }
}

/// The transform of a block that is predicted (8-415), line by line.
fn transformed<S: Sample>(from: &[S], stride: usize) -> [i32; 16] {
    let turn = |[a, b, c, d]: [i32; 4]| {
        let (e, f, g, h) = (a + d, b + c, b - c, a - d);
        [e + f, 2 * h + g, e - f, h - 2 * g]
    };
    let mut lines = [[0; 4]; 4];
    for (out, line) in lines.iter_mut().zip(from.chunks(stride)) {
        if let Some(line) = line.first_chunk::<4>() {
            *out = turn(line.map(S::get));
        }
    }
    let columns: [[i32; 4]; 4] = std::array::from_fn(|x| turn(lines.map(|line| line[x])));
    std::array::from_fn(|i| columns[i % 4][i / 4])
}
/// Puts what coefficients stand for in the place of what is there.
fn put<S: Sample>(out: &mut [S], stride: usize, c: &[i32; 16], top: i32) {
    for line in out.chunks_mut(stride).take(4) {
        line[..4].fill(S::default());
    }
    add_4x4(out, stride, c, top);
}

/// A block of luma, already predicted. `levels`: what the stream says, line by line.
pub(super) fn luma<S: Sample>(
    out: &mut [S],
    stride: usize,
    levels: &[i32; 16],
    steps: &Steps,
    top: i32,
) {
    let made = transformed(out, stride);
    let made = std::array::from_fn(|i| steps.back(steps.join(made[i], levels[i], i, 0), i));
    put(out, stride, &made, top);
}

/// A plane of chroma, four blocks, already predicted. `averages`: what the stream says of the four together;
/// `levels`: of the rest of each.
pub(super) fn chroma<S: Sample>(
    out: &mut [S],
    stride: usize,
    averages: [i32; 4],
    levels: &[[i32; 16]; 4],
    steps: &Steps,
    top: i32,
) {
    let turn =
        |[a, b, c, d]: [i32; 4]| [a + b + c + d, a - b + c - d, a + b - c - d, a - b - c + d];
    let place = |block: usize| block / 2 * 4 * stride + block % 2 * 4;
    let made = [0, 1, 2, 3].map(|block| transformed(&out[place(block)..], stride));
    let four = turn(made.map(|block| block[0]));
    let four = turn(std::array::from_fn(|i| {
        steps.join(four[i], averages[i], 0, 1)
    }));
    for (block, (made, levels)) in made.iter().zip(levels).enumerate() {
        let mut made = std::array::from_fn(|i| steps.back(steps.join(made[i], levels[i], i, 0), i));
        // (Rounded down here, as chroma's averages are everywhere.)
        let by = steps.factors[(steps.kept % 6) as usize][0];
        let average = four[block]
            .wrapping_mul(by)
            .wrapping_shl(steps.kept as u32 / 6);
        made[0] = (average >> 5).clamp(-(1 << 22), 1 << 22);
        put(&mut out[place(block)..], stride, &made, top);
    }
}
