//! The inverse cosine transform of blocks of 8 x 8, as MPEG's first formats have it (annex A of H.262).
//!
//! What a block comes to is defined exactly, and a decoder may be off by a little, each in its own way.
//! Here every sample is the number nearest to the exact one, but for the few that lie next to the middle
//! between two.

use super::lanes::{turned, I16x8, I32x4, Pair, U8x16};
use super::rows::RowsMut;

/// The square root of two times the cosine of 1 to 7 sixteenths of a half turn, in parts of `2^14`. (Of
/// four it is one, and nothing is lost of it.)
const C: [i16; 8] = [0, 22_725, 21_407, 19_266, 16_384, 12_873, 8_867, 4_520];

/// The coefficients of a block.
pub(super) struct Block {
    /// Column after column: the one at `8 * u + v` has `u` half waves across and `v` down.
    pub all: [i16; 64],
    /// The places of all that may be something but for the first and the last, or-ed.
    pub reach: u8,
    /// The sum of these, whatever their signs.
    pub size: u32,
}
impl Default for Block {
    fn default() -> Self {
        Self {
            all: [0; 64],
            reach: 0,
            size: 0,
        }
    }
}
/// The most that these may come to for the vector units: no sum on the way has more than 16 bits, or 32,
/// where three bits behind the point are kept, or five.
const MOST_3: u32 = 2_950;
const MOST_5: u32 = 737;

impl Block {
    /// Its samples, which are put to the picture, from the first of `out` on, or added to what is there
    /// (`ADD`). Nothing is left of it.
    #[inline(always)]
    pub fn make<const ADD: bool>(&mut self, out: &mut [u8], stride: usize) {
        let first = i32::from(std::mem::take(&mut self.all[0]));
        let last = self.all[63];
        let out = RowsMut::<u8, 8>::new(out, stride, 8);
        if self.reach == 0 && (last == 0 || last == 1 && (first + 2) & 7 < 5) {
            // (One in the last place moves no sample by a quarter.)
            self.all[63] = 0;
            return level::<ADD>((first + 4 - i32::from(first < 0)) >> 3, out);
        }
        let few = self.reach & 0o44 == 0 && last & !1 == 0;
        let rows = match (self.size, few) {
            (..=MOST_5, true) => vectors::<9, 22, 5, true>(&self.all, first),
            (..=MOST_5, false) => vectors::<9, 22, 5, false>(&self.all, first),
            (..=MOST_3, true) => vectors::<11, 20, 3, true>(&self.all, first),
            (..=MOST_3, false) => vectors::<11, 20, 3, false>(&self.all, first),
            _ => exact(&self.all, first).map(I16x8::of),
        };
        if few {
            // (Four columns of four.)
            self.all[..32].fill(0);
            self.all[63] = 0;
        } else {
            self.all.fill(0);
        }
        (self.reach, self.size) = (0, 0);
        put::<ADD>(rows, out);
    }
}
/// The same number for all samples.
#[inline(always)]
fn level<const ADD: bool>(v: i32, out: RowsMut<u8, 8>) {
    if ADD {
        let (up, down) = (v.clamp(0, 255) as u8, (-v).clamp(0, 255) as u8);
        let (up, down) = (U8x16::all(up), U8x16::all(down));
        let mut out = out;
        while let Some([a, b]) = out.some::<2>() {
            let v = U8x16::halves([a, b]).add_most_8(up).above_8(down).get();
            a.copy_from_slice(&v[..8]);
            b.copy_from_slice(&v[8..]);
        }
    } else {
        let v = [v.clamp(0, 255) as u8; 8];
        for out in out {
            *out = v;
        }
    }
}
#[inline(always)]
fn put<const ADD: bool>(rows: [I16x8; 8], out: RowsMut<u8, 8>) {
    for (row, out) in rows.into_iter().zip(out) {
        *out = match ADD {
            true => row.add_most(I16x8::of_bytes(*out)).bytes(),
            false => row.bytes(),
        };
    }
}

type Sums = [I32x4; 2];
#[inline(always)]
fn plus(a: Sums, b: Sums) -> Sums {
    [a[0].add(b[0]), a[1].add(b[1])]
}
#[inline(always)]
fn less(a: Sums, b: Sums) -> Sums {
    [a[0].sub(b[0]), a[1].sub(b[1])]
}
/// Eight sums of eight numbers, eight times beside each other: those with even places and the others
/// apart, whose sums and differences they are. `FEW`: only the first four are something, and the last
/// one if it is given.
#[inline(always)]
fn waves<const FEW: bool>(c: &[I16x8; 8], last: bool) -> [Sums; 8] {
    let by = |a: i16, b: i16| Pair::of([a, b]);
    let nothing = I16x8::all(0);
    let (whole, turned_) = match FEW {
        true => {
            let first = c[0].products(nothing, by(C[4], 0));
            ([first; 2], [by(C[2], 0), by(C[6], 0)])
        }
        false => (
            [
                c[0].products(c[4], by(C[4], C[4])),
                c[0].products(c[4], by(C[4], -C[4])),
            ],
            [by(C[2], C[6]), by(C[6], -C[2])],
        ),
    };
    let other = if FEW { nothing } else { c[6] };
    let turned_ = turned_.map(|by| c[2].products(other, by));
    let even = [
        plus(whole[0], turned_[0]),
        plus(whole[1], turned_[1]),
        less(whole[1], turned_[1]),
        less(whole[0], turned_[0]),
    ];
    let mut odd = [
        by(C[1], C[3]),
        by(C[3], -C[7]),
        by(C[5], -C[1]),
        by(C[7], -C[5]),
    ]
    .map(|by| c[1].products(c[3], by));
    if !FEW || last {
        let more = [
            by(C[5], C[7]),
            by(-C[1], -C[5]),
            by(C[7], C[3]),
            by(C[3], -C[1]),
        ];
        for (odd, by) in odd.iter_mut().zip(more) {
            *odd = c[5].more_products(c[7], by, *odd);
        }
    }
    let mut out = even;
    let mut back = even;
    for ((out, back), odd) in out.iter_mut().zip(&mut back).zip(odd) {
        (*out, *back) = (plus(*out, odd), less(*back, odd));
    }
    let ([a, b, c, d], [h, g, f, e]) = (out, back);
    [a, b, c, d, e, f, g, h]
}
/// Across, and then down. `DOWN` bits go after the first, so that `KEPT` are left behind the point, and
/// `LAST` after the second.
#[inline(always)]
fn vectors<const DOWN: i32, const LAST: i32, const KEPT: u32, const FEW: bool>(
    c: &[i16; 64],
    first: i32,
) -> [I16x8; 8] {
    let (columns, _) = c.as_chunks::<8>();
    let columns: [I16x8; 8] = std::array::from_fn(|i| I16x8::of(columns[i]));
    let across = waves::<FEW>(&columns, false).map(|[a, b]| a.narrow_rounded::<DOWN>(b));
    let mut columns = turned(across);
    if FEW {
        // (Of four columns the last place of all has nothing: what one there comes to is known.)
        columns[7] = I16x8::of(match (c[63], KEPT) {
            (0, _) => [0; 8],
            (_, 5) => LAST_ONE_5,
            _ => LAST_ONE_3,
        });
    }
    let first = I32x4::all(first << (14 + KEPT));
    let half = I32x4::all(1 << (LAST - 1));
    waves::<FEW>(&columns, true).map(|both| {
        // (What is in the middle goes away from zero.)
        let [a, b] = both
            .map(|v| v.add(first))
            .map(|v| v.add(v.down(31)).add(half));
        a.narrow_down::<LAST>(b)
    })
}
/// What a one in the last place comes to across, with as many bits behind the point.
const LAST_ONE_5: [i16; 8] = [9, -25, 38, -44, 44, -38, 25, -9];
const LAST_ONE_3: [i16; 8] = [2, -6, 9, -11, 11, -9, 6, -2];

/// Whatever the coefficients are, sum by sum: exactly enough for every number there may be.
#[cold]
#[inline(never)]
fn exact(c: &[i16; 64], first: i32) -> [[i16; 8]; 8] {
    // The same factors in parts of `2^30`.
    const FINE: [i64; 8] = [
        1_073_741_824,
        1_489_322_693,
        1_402_911_301,
        1_262_586_814,
        1_073_741_824,
        843_633_538,
        581_104_888,
        296_244_703,
    ];
    // (Of the wave `u` in place `x`: so many sixteenths of a half turn.)
    let wave = |u: usize, x: usize| match (2 * x + 1) * u % 32 {
        i @ 0..=7 => FINE[i],
        8 | 24 => 0,
        i @ 9..=23 => -FINE[i.abs_diff(16)],
        i => FINE[32 - i],
    };
    let half: [[i64; 8]; 8] = std::array::from_fn(|x| {
        std::array::from_fn(|v| {
            let sum: i64 = (0..8).map(|u| wave(u, x) * i64::from(c[u * 8 + v])).sum();
            // (20 bits behind the point.)
            (sum + (1 << 9)) >> 10
        })
    });
    std::array::from_fn(|y| {
        std::array::from_fn(|x| {
            let sum: i64 = (0..8).map(|v| (wave(v, y) >> 6) * half[x][v]).sum();
            let sum = sum + (i64::from(first) << 44);
            let v = (sum + (1 << 46) - i64::from(sum < 0)) >> 47;
            v.clamp(-32768, 32767) as i16
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The transform as the standard defines it.
    fn book(c: &[i16; 64]) -> [f64; 64] {
        use std::f64::consts::{FRAC_1_SQRT_2, PI};
        let wave = |u: usize, x: usize| {
            let whole = if u == 0 { FRAC_1_SQRT_2 } else { 1.0 };
            whole * ((2 * x + 1) as f64 * u as f64 * PI / 16.0).cos()
        };
        let mut out = [0.0; 64];
        for (i, out) in out.iter_mut().enumerate() {
            let (y, x) = (i / 8, i % 8);
            for u in 0..8 {
                for v in 0..8 {
                    *out += f64::from(c[u * 8 + v]) * wave(u, x) * wave(v, y) / 4.0;
                }
            }
        }
        out
    }
    fn block(c: &[i16; 64]) -> Block {
        let mut block = Block {
            all: *c,
            ..Block::default()
        };
        for (i, v) in c
            .iter()
            .enumerate()
            .take(63)
            .skip(1)
            .filter(|(_, v)| **v != 0)
        {
            block.reach |= i as u8;
            block.size += u32::from(v.unsigned_abs());
        }
        // (One in the last place alone is not said.)
        if c[63] & !1 != 0 {
            block.reach |= 63;
            block.size += u32::from(c[63].unsigned_abs());
        }
        block
    }

    /// Whatever the coefficients, a sample is the number nearest to the exact one, or, in a few of a
    /// hundred, the next one where it lies nearly in the middle.
    #[test]
    fn samples_are_the_nearest_ones() {
        let mut rng = Rng(5);
        let (mut all, mut off, mut far) = (0u32, 0u32, 0f64);
        for round in 0..60_000 {
            let mut c = [0i16; 64];
            let (many, most) = [
                (1, 2047),
                (3, 40),
                (6, 300),
                (20, 60),
                (64, 12),
                (64, 60),
                (10, 2047),
            ][round % 7];
            let few = rng.below(2) == 0;
            for _ in 0..rng.below(many + 1) {
                let at = match few {
                    true => rng.below(4) * 8 + rng.below(4),
                    false => rng.below(64),
                };
                c[at] = (rng.below(2 * most + 1) as i32 - most as i32) as i16;
            }
            if rng.below(2) == 0 {
                c[0] = rng.below(2048) as i16;
            }
            if rng.below(2) == 0 {
                c[63] ^= 1;
            }
            let right = book(&c);
            let start: [u8; 64] = std::array::from_fn(|_| rng.below(256) as u8);
            let mut put = [0u8; 80];
            block(&c).make::<false>(&mut put, 10);
            let mut added = [0u8; 80];
            for (added, start) in added.chunks_mut(10).zip(start.chunks(8)) {
                added[..8].copy_from_slice(start);
            }
            let mut one = block(&c);
            one.make::<true>(&mut added, 10);
            assert!(one.all == [0; 64] && one.reach == 0 && one.size == 0);
            for (i, right) in right.into_iter().enumerate() {
                let at = i / 8 * 10 + i % 8;
                // (Half-way it goes away from zero.)
                let near = (right.abs() + 0.5 + 1e-9).floor() * right.signum();
                all += 1;
                for (made, was) in [(put[at], 0.0), (added[at], f64::from(start[i]))] {
                    if f64::from(made) != (near + was).clamp(0.0, 255.0) {
                        off += 1;
                        let middle = (right.abs().fract() - 0.5).abs();
                        far = far.max(middle);
                        assert!((f64::from(made) - (right + was)).abs() < 0.6, "{c:?} {i}");
                    }
                }
            }
        }
        // (Two in a thousand, and none of them further from the middle than this.)
        assert!(off * 250 < all && far < 0.06, "{off} of {all}, {far}");
    }

    /// What the standard asks of every transform (IEEE 1180): the errors of 10,000 blocks of numbers
    /// from `-most` to `most`.
    #[test]
    fn errors_are_as_small_as_asked_for() {
        let mut rng = Rng(77);
        // What each coefficient alone comes to: the way there and the way back are the same.
        let bases: Vec<[f64; 64]> = (0..64)
            .map(|i| {
                let mut one = [0i16; 64];
                one[i] = 1024;
                book(&one).map(|v| v / 1024.0)
            })
            .collect();
        for most in [256usize, 5, 300] {
            let (mut sum, mut squares) = ([0f64; 64], [0f64; 64]);
            const MANY: usize = 10_000;
            for _ in 0..MANY {
                // Coefficients of random samples.
                let samples: [f64; 64] =
                    std::array::from_fn(|_| rng.below(2 * most + 1) as f64 - most as f64);
                let c: [i16; 64] = std::array::from_fn(|i| {
                    let sum: f64 = samples.iter().zip(&bases[i]).map(|(s, b)| s * b).sum();
                    sum.round().clamp(-2048.0, 2047.0) as i16
                });
                let mut added = [128u8; 64];
                let right = book(&c).map(|v| v.round());
                block(&c).make::<true>(&mut added, 8);
                for i in 0..64 {
                    let right = (right[i] + 128.0).clamp(0.0, 255.0);
                    let error = f64::from(added[i]) - right;
                    assert!(error.abs() <= 1.0);
                    sum[i] += error;
                    squares[i] += error * error;
                }
            }
            let many = MANY as f64;
            assert!(sum.iter().all(|v| v.abs() / many <= 0.015), "{most}");
            assert!(squares.iter().all(|v| v / many <= 0.06), "{most}");
            assert!(
                sum.iter().sum::<f64>().abs() / 64.0 / many <= 0.0015,
                "{most}"
            );
            assert!(squares.iter().sum::<f64>() / 64.0 / many <= 0.02, "{most}");
        }
    }
}
