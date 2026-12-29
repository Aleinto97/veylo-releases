//! The filter against ringing (7.15): of each 8 x 8 samples of luma it finds the direction they run
//! in, and evens them out along it, and a little beside it.

use super::super::bands::Sample;

/// The two steps along each direction, down and across, from the first to the last and on to the first
/// two: what lies beside a direction is two before it and two after it.
const STEPS: [[[i32; 2]; 2]; 8] = [
    [[-1, 1], [-2, 2]],
    [[0, 1], [-1, 2]],
    [[0, 1], [0, 2]],
    [[0, 1], [1, 2]],
    [[1, 1], [2, 2]],
    [[1, 0], [2, 1]],
    [[1, 0], [2, 0]],
    [[1, 0], [2, -1]],
];

/// How strongly a block is filtered, along its direction and beside it, and how soon that ends.
#[derive(Clone, Copy, Debug)]
pub(super) struct Strength {
    pub along: i32,
    pub beside: i32,
    pub damping: u32,
}

/// The direction of 8 x 8 samples, and how clear it is (7.15.2).
pub(super) fn direction<S: Sample>(from: &[S], stride: usize, depth: u32) -> (usize, i32) {
    const PARTS: [i32; 9] = [0, 840, 420, 280, 210, 168, 140, 120, 105];
    let mut sums = [[0i32; 15]; 8];
    for (i, line) in from.chunks(stride).take(8).enumerate() {
        for (j, v) in line[..8].iter().enumerate() {
            let v = (v.get() >> (depth - 8)) - 128;
            sums[0][i + j] += v;
            sums[1][i + j / 2] += v;
            sums[2][i] += v;
            sums[3][3 + i - j / 2] += v;
            sums[4][7 + i - j] += v;
            sums[5][3 - i / 2 + j] += v;
            sums[6][j] += v;
            sums[7][i / 2 + j] += v;
        }
    }
    let mut cost = [0; 8];
    let square = |v: i32| v * v;
    for way in [2, 6] {
        cost[way] = sums[way][..8].iter().map(|v| square(*v)).sum::<i32>() * PARTS[8];
    }
    for way in [0, 4] {
        let of = &sums[way];
        let ends = (0..7).map(|i| (square(of[i]) + square(of[14 - i])) * PARTS[i + 1]);
        cost[way] = ends.sum::<i32>() + square(of[7]) * PARTS[8];
    }
    for way in [1, 3, 5, 7] {
        let of = &sums[way];
        let middle = of[3..8].iter().map(|v| square(*v)).sum::<i32>() * PARTS[8];
        let ends = (0..3).map(|j| (square(of[j]) + square(of[10 - j])) * PARTS[2 * j + 2]);
        cost[way] = middle + ends.sum::<i32>();
    }
    let mut best = 0;
    for way in 1..8 {
        if cost[way] > cost[best] {
            best = way;
        }
    }
    (best, (cost[best] - cost[(best + 4) & 7]) >> 10)
}
/// The direction of chroma, whose samples may lie farther apart one way than the other.
pub(super) fn of_chroma(way: usize, halved: [u32; 2]) -> usize {
    match halved {
        [0, 1] => [1, 2, 2, 2, 3, 4, 6, 0][way & 7],
        [1, 0] => [7, 0, 2, 4, 5, 6, 6, 6][way & 7],
        _ => way,
    }
}

/// Where a block lies: all samples there are, its first one, and how far it is from line to line; and
/// how many samples there are to its left and above it, and from its first one to the right and down.
pub(super) struct Block<'a, S> {
    pub all: &'a [S],
    pub at: usize,
    pub stride: usize,
    pub size: [usize; 2],
    pub before: [usize; 2],
    pub after: [usize; 2],
}
impl<S: Sample> Block<'_, S> {
    /// As it is.
    pub fn copy(&self, out: &mut [S], stride: usize) {
        let from = self.all[self.at..].chunks(self.stride).take(self.size[1]);
        for (out, line) in out.chunks_mut(stride).zip(from) {
            out[..self.size[0]].copy_from_slice(&line[..self.size[0]]);
        }
    }
    /// Filtered (7.15.3).
    pub fn filter(&self, out: &mut [S], stride: usize, way: usize, by: Strength, depth: u32) {
        let up = depth - 8;
        let (along, beside) = (by.along, by.beside);
        let taps = if along >> up & 1 == 1 { [3, 3] } else { [4, 2] };
        let less = |far: i32, most: i32| {
            if most == 0 {
                return 0;
            }
            let down = by.damping.saturating_sub(most.ilog2());
            let v = (most - (far.abs() >> down)).clamp(0, far.abs());
            if far < 0 {
                -v
            } else {
                v
            }
        };
        let there = |x: i32, y: i32| {
            let [left, above] = self.before.map(|v| -(v as i32));
            let [right, below] = self.after.map(|v| v as i32);
            (left..right).contains(&x) && (above..below).contains(&y)
        };
        for y in 0..self.size[1] {
            for x in 0..self.size[0] {
                let at = self.at + y * self.stride + x;
                let own = self.all[at].get();
                let (mut sum, mut least, mut most) = (0, own, own);
                for k in 0..2 {
                    let mut take = |way: usize, weight: i32, strength: i32| {
                        let [down, across] = STEPS[way & 7][k];
                        for sign in [-1, 1] {
                            let (x, y) = (x as i32 + sign * across, y as i32 + sign * down);
                            if there(x, y) {
                                let at = self.at as isize
                                    + y as isize * self.stride as isize
                                    + x as isize;
                                let v = self.all[at as usize].get();
                                sum += weight * less(v - own, strength);
                                (least, most) = (least.min(v), most.max(v));
                            }
                        }
                    };
                    take(way, taps[k], along);
                    take(way + 2, 2 - k as i32, beside);
                    take(way + 6, 2 - k as i32, beside);
                }
                let v = own + ((8 + sum - i32::from(sum < 0)) >> 4);
                out[y * stride + x] = S::of(v.clamp(least, most));
            }
        }
    }
}
