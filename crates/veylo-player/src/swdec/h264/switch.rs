//! Slices that can take each other's place (8.6). Where a film goes over from one stream to another, both come to
//! the same picture there, though each makes it from another one: for that the prediction goes through the
//! transform and the quantiser as well, together with what the stream says of it.

use super::residual::{scale, Number, Transformed};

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
        let by = self.factors[(self.kept % 6) as usize][i];
        scale(steps, by, self.kept / 6, 4)
    }
}

/// The transform of a block that is predicted (8-415), line by line.
fn transformed<S: Transformed>(from: &[S], stride: usize) -> [i32; 16] {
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
fn put<S: Transformed>(out: &mut [S], stride: usize, c: &[i32; 16], top: i32) {
    for line in out.chunks_mut(stride).take(4) {
        line[..4].fill(S::default());
    }
    let columns = std::array::from_fn(|i| S::Number::of(c[i % 4 * 4 + i / 4]));
    S::add_4x4(out, stride, &columns, top);
}

/// A block of luma, already predicted. `levels`: what the stream says, line by line.
pub(super) fn luma<S: Transformed>(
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
pub(super) fn chroma<S: Transformed>(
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

#[cfg(test)]
mod tests {
    use super::super::residual::Factors;
    use super::*;
    use crate::bitstream::h264::Pps;
    use crate::robust::Rng;

    /// What it is all for: a slice that takes over comes to what the one it takes the place of came to, though it
    /// is made from another picture.
    #[test]
    fn one_stream_takes_over_from_another() {
        let mut rng = Rng(5);
        let factors = Factors::new(&Pps::default());
        for turn in 0..2000 {
            let steps = |over: bool, told: usize, kept: usize| Steps {
                told: told as i32,
                kept: kept as i32,
                over,
                factors: &factors.of4[3],
            };
            let (told, kept) = (rng.below(52), rng.below(52));
            let (here, there) = (steps(false, told, kept), steps(true, rng.below(52), kept));
            let mut some =
                |many: usize| -> Vec<u8> { (0..many).map(|_| rng.below(256) as u8).collect() };
            let (mut one, mut two) = (some(64), some(64));
            let mut level = || match rng.below(4) {
                0 => rng.below(9) as i32 - 4,
                _ => 0,
            };
            if turn % 2 == 0 {
                let said: [i32; 16] = std::array::from_fn(|_| level());
                // What the other stream has to say: what this block becomes, less what its own prediction is.
                let (from, own) = (transformed(&one, 8), transformed(&two, 8));
                let other = std::array::from_fn(|i| {
                    here.join(from[i], said[i], i, 0) - there.join(own[i], 0, i, 0)
                });
                luma(&mut one, 8, &said, &here, 255);
                luma(&mut two, 8, &other, &there, 255);
                let block = |v: &[u8]| -> Vec<u8> {
                    v.chunks(8)
                        .take(4)
                        .flat_map(|line| line[..4].to_vec())
                        .collect()
                };
                assert_eq!(block(&one), block(&two), "{told} {kept}");
            } else {
                let averages: [i32; 4] = std::array::from_fn(|_| level());
                let said: [[i32; 16]; 4] =
                    std::array::from_fn(|_| std::array::from_fn(|_| level()));
                let turn = |[a, b, c, d]: [i32; 4]| {
                    [a + b + c + d, a - b + c - d, a + b - c - d, a - b - c + d]
                };
                let blocks =
                    |v: &[u8]| [0, 1, 2, 3].map(|i| transformed(&v[i / 2 * 32 + i % 2 * 4..], 8));
                let (from, own) = (blocks(&one), blocks(&two));
                let (a, b) = (from.map(|b| b[0]), own.map(|b| b[0]));
                let (a, b) = (turn(a), turn(b));
                let other_averages = std::array::from_fn(|i| {
                    here.join(a[i], averages[i], 0, 1) - there.join(b[i], 0, 0, 1)
                });
                let other = std::array::from_fn(|n| {
                    std::array::from_fn(|i| {
                        here.join(from[n][i], said[n][i], i, 0) - there.join(own[n][i], 0, i, 0)
                    })
                });
                chroma(&mut one, 8, averages, &said, &here, 255);
                chroma(&mut two, 8, other_averages, &other, &there, 255);
                assert_eq!(one, two, "{told} {kept}");
            }
        }
    }

    /// Where a stream says nothing the finest quantiser leaves a picture nearly as it is.
    #[test]
    fn nothing_is_lost_by_the_finest_steps() {
        let mut rng = Rng(6);
        let factors = Factors::new(&Pps::default());
        let steps = Steps {
            told: 0,
            kept: 0,
            over: false,
            factors: &factors.of4[3],
        };
        for _ in 0..200 {
            let was: Vec<u8> = (0..64).map(|_| rng.below(256) as u8).collect();
            let (mut one, mut two) = (was.clone(), was.clone());
            luma(&mut one, 8, &[0; 16], &steps, 255);
            chroma(&mut two, 8, [0; 4], &[[0; 16]; 4], &steps, 255);
            let near = |now: &[u8]| was.iter().zip(now).all(|(a, b)| a.abs_diff(*b) <= 1);
            assert!(near(&one) && near(&two));
        }
    }
}
