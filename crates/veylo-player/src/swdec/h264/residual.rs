//! What a macroblock adds to its prediction: coefficients, and the samples they stand for (8.5).

use super::super::bands::Sample;
use super::tables::{NORM_ADJUST_4X4, NORM_ADJUST_8X8};
use crate::bitstream::h264::Pps;

/// What the coefficients are multiplied by, by quantiser and place: weight and step.
pub(super) struct Factors {
    /// Of intra luma and the two of chroma, then of inter ones.
    pub of4: [[[i32; 16]; 6]; 6],
    /// Of intra luma, and of inter; then of the two of chroma, where these are made like luma.
    pub of8: [[[i32; 64]; 6]; 6],
}
impl Factors {
    pub fn new(pps: &Pps) -> Self {
        let mut f = Self {
            of4: [[[0; 16]; 6]; 6],
            of8: [[[0; 64]; 6]; 6],
        };
        for (list, of4) in f.of4.iter_mut().enumerate() {
            let weights = pps.scaling_lists.raster_4x4(list);
            for (m, of4) in of4.iter_mut().enumerate() {
                for (i, v) in of4.iter_mut().enumerate() {
                    let class = match (i / 4 % 2, i % 2) {
                        (0, 0) => 0,
                        (1, 1) => 1,
                        _ => 2,
                    };
                    *v = i32::from(weights[i]) * i32::from(NORM_ADJUST_4X4[m][class]);
                }
            }
        }
        for (list, of8) in f.of8.iter_mut().enumerate() {
            let weights = pps.scaling_lists.raster_8x8(list);
            for (m, of8) in of8.iter_mut().enumerate() {
                for (i, v) in of8.iter_mut().enumerate() {
                    let (y, x) = (i / 8, i % 8);
                    let class = match (y % 4, x % 4) {
                        (0, 0) => 0,
                        (1 | 3, 1 | 3) => 1,
                        (2, 2) => 2,
                        (0, 1 | 3) | (1 | 3, 0) => 3,
                        (0, 2) | (2, 0) => 4,
                        _ => 5,
                    };
                    *v = i32::from(weights[i]) * i32::from(NORM_ADJUST_8X8[m][class]);
                }
            }
        }
        f
    }
}

/// `v` times `by` and `2^(up - all)`, rounded: the quantiser is taken away.
#[inline(always)]
pub(super) fn scale(v: i32, by: i32, up: i32, all: i32) -> i32 {
    // (No stream that is right has more than 22 bits here: with that, no sum below overflows.)
    const MOST: i32 = 1 << 22;
    let v = v.wrapping_mul(by);
    let v = if up >= all {
        v.wrapping_shl((up - all) as u32)
    } else {
        v.wrapping_add(1 << (all - 1 - up)) >> (all - up)
    };
    v.clamp(-MOST, MOST)
}

/// The sixteen averages of a whole macroblock (8.5.10).
pub(super) fn hadamard(c: &mut [i32; 16]) {
    let turn = |a: i32, b: i32, c: i32, d: i32| {
        let (e, f, g, h) = (a + b, a - b, c + d, c - d);
        [e + g, e - g, f - h, f + h]
    };
    for r in 0..4 {
        let row = turn(c[r * 4], c[r * 4 + 1], c[r * 4 + 2], c[r * 4 + 3]);
        c[r * 4..r * 4 + 4].copy_from_slice(&row);
    }
    for x in 0..4 {
        let column = turn(c[x], c[4 + x], c[8 + x], c[12 + x]);
        for (r, v) in column.into_iter().enumerate() {
            c[r * 4 + x] = v;
        }
    }
}

/// Adds `N` x `N` samples to those that are there. (In 16 bits, which hold what any stream that is
/// right adds: the processor takes a line at once.)
#[inline(always)]
fn add<S: Sample, const N: usize>(out: &mut [S], stride: usize, rows: &[[i32; N]; N], top: i32) {
    for (line, row) in out.chunks_mut(stride).zip(rows) {
        let Some(line) = line.first_chunk_mut::<N>() else {
            return;
        };
        let more = row.map(|v| ((v + 32) >> 6) as i16);
        for (o, more) in line.iter_mut().zip(more) {
            let sum = (o.get() as i16).saturating_add(more);
            *o = S::of(i32::from(sum.max(0).min(top as i16)));
        }
    }
}

pub(super) fn add_4x4<S: Sample>(out: &mut [S], stride: usize, c: &[i32; 16], top: i32) {
    // Every column at once, then the same for the rows, which lie across by then.
    let pass = |c: [[i32; 4]; 4]| -> [[i32; 4]; 4] {
        let mut out = [[0; 4]; 4];
        for i in 0..4 {
            let (e, f) = (c[0][i] + c[2][i], c[0][i] - c[2][i]);
            let (g, h) = ((c[1][i] >> 1) - c[3][i], c[1][i] + (c[3][i] >> 1));
            (out[0][i], out[1][i]) = (e + h, f + g);
            (out[2][i], out[3][i]) = (f - g, e - h);
        }
        std::array::from_fn(|y| std::array::from_fn(|x| out[x][y]))
    };
    let across = std::array::from_fn(|x| std::array::from_fn(|y| c[y * 4 + x]));
    add(out, stride, &turned(pass(pass(across))), top);
}
/// Rows for columns.
fn turned<const N: usize>(c: [[i32; N]; N]) -> [[i32; N]; N] {
    std::array::from_fn(|y| std::array::from_fn(|x| c[x][y]))
}

/// What a block without a transform says of each of its samples, line by line. `along`: each says only how it
/// differs from the one before it: above it (`false`) or beside it.
pub(super) fn add_plain<S: Sample>(
    out: &mut [S],
    stride: usize,
    (c, wide): (&mut [i32], usize),
    along: Option<bool>,
    top: i32,
) {
    match along {
        Some(true) => {
            for line in c.chunks_exact_mut(wide) {
                for x in 1..wide {
                    line[x] = line[x].wrapping_add(line[x - 1]);
                }
            }
        }
        Some(false) => {
            for i in wide..c.len() {
                c[i] = c[i].wrapping_add(c[i - wide]);
            }
        }
        None => {}
    }
    for (line, c) in out.chunks_mut(stride).zip(c.chunks_exact(wide)) {
        for (o, more) in line.iter_mut().zip(c) {
            *o = S::of(o.get().saturating_add(*more).clamp(0, top));
        }
    }
}

/// Only the average: the same for all sixteen.
pub(super) fn add_average<S: Sample>(out: &mut [S], stride: usize, n: usize, v: i32, top: i32) {
    let v = ((v + 32) >> 6) as i16;
    for line in out.chunks_mut(stride).take(n) {
        for o in &mut line[..n] {
            let sum = (o.get() as i16).saturating_add(v);
            *o = S::of(i32::from(sum.max(0).min(top as i16)));
        }
    }
}

pub(super) fn add_8x8<S: Sample>(out: &mut [S], stride: usize, c: &[i32; 64], top: i32) {
    let pass = |c: [[i32; 8]; 8]| -> [[i32; 8]; 8] {
        let mut out = [[0; 8]; 8];
        for i in 0..8 {
            let d: [i32; 8] = std::array::from_fn(|k| c[k][i]);
            let (a, b) = (d[0] + d[4], d[0] - d[4]);
            let (e, f) = ((d[2] >> 1) - d[6], d[2] + (d[6] >> 1));
            let even = [a + f, b + e, b - e, a - f];
            let p = d[5] - d[3] - d[7] - (d[7] >> 1);
            let q = d[1] + d[7] - d[3] - (d[3] >> 1);
            let r = d[7] - d[1] + d[5] + (d[5] >> 1);
            let s = d[3] + d[5] + d[1] + (d[1] >> 1);
            let odd = [s - (p >> 2), (q >> 2) - r, q + (r >> 2), p + (s >> 2)];
            for k in 0..4 {
                out[k][i] = even[k] + odd[k];
                out[7 - k][i] = even[k] - odd[k];
            }
        }
        turned(out)
    };
    let across = std::array::from_fn(|x| std::array::from_fn(|y| c[y * 8 + x]));
    add(out, stride, &turned(pass(pass(across))), top);
}
