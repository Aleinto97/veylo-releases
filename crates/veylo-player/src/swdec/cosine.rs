//! The inverse cosine transform of blocks of 8 x 8, as MPEG's first formats have it (annex A of H.262).
//!
//! What a block comes to is defined exactly, and a decoder may be off by a little, each in its own way.
//! Here every sample is the number nearest to the exact one, but for the few that lie next to the middle
//! between two.

use super::lanes::{for_each_of, turned, I16x8, I32x4, Pair, U8x16};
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
        // How many of the columns, and of the rows, are something. (But for the last place.)
        let few = last & !1 == 0;
        let few = [few && self.reach & 0o40 == 0, few && self.reach & 0o44 == 0];
        let rows = match (self.size, few) {
            (..=MOST_5, [_, true]) => vectors::<9, 22, 5, true, true>(&self.all, first),
            (..=MOST_5, [true, _]) => vectors::<9, 22, 5, true, false>(&self.all, first),
            (..=MOST_5, _) => vectors::<9, 22, 5, false, false>(&self.all, first),
            (..=MOST_3, [_, true]) => vectors::<11, 20, 3, true, true>(&self.all, first),
            (..=MOST_3, _) => vectors::<11, 20, 3, false, false>(&self.all, first),
            _ => exact(&self.all, first).map(I16x8::of),
        };
        if few[0] {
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

/// Four sums, or two times as many: those of the lower halves of numbers, and of the upper ones.
#[inline(always)]
fn both<const N: usize>(
    a: [I32x4; N],
    b: [I32x4; N],
    with: impl Fn(I32x4, I32x4) -> I32x4,
) -> [I32x4; N] {
    std::array::from_fn(|i| with(a[i], b[i]))
}
/// How sums are made for a whole vector (`N` is 2), or for its lower half alone (1).
#[inline(always)]
fn products<const N: usize>(a: I16x8, b: I16x8, by: Pair) -> [I32x4; N] {
    if N == 1 {
        return [a.few_weighed(b, by); N];
    }
    let sums = a.products(b, by);
    std::array::from_fn(|i| sums[i])
}
#[inline(always)]
fn more_products<const N: usize>(a: I16x8, b: I16x8, by: Pair, sums: [I32x4; N]) -> [I32x4; N] {
    if N == 1 {
        return [a.more_few_weighed(b, by, sums[0]); N];
    }
    let sums = a.more_products(b, by, [sums[0], sums[N - 1]]);
    std::array::from_fn(|i| sums[i])
}
/// Eight sums of eight numbers, eight (or four) times beside each other: those with even places and the
/// others apart, whose sums and differences they are. `FEW`: only the first four are something, and the
/// last one if it is given (`LAST`). To each sum `more` is added.
#[inline(always)]
fn waves<const N: usize, const FEW: bool, const LAST: bool>(
    c: &[I16x8; 8],
    more: i32,
) -> [[I32x4; N]; 8] {
    let by = |a: i16, b: i16| Pair::of([a, b]);
    let add = |a, b| both::<N>(a, b, I32x4::add);
    let sub = |a, b| both::<N>(a, b, I32x4::sub);
    let more = [I32x4::all(more); N];
    // (Two of the first and the third at once: so there are fewer steps.)
    let mut even = [
        by(C[4], C[2]),
        by(C[4], C[6]),
        by(C[4], -C[6]),
        by(C[4], -C[2]),
    ]
    .map(|by| more_products(c[0], c[2], by, more));
    let mut odd = [
        by(C[1], C[3]),
        by(C[3], -C[7]),
        by(C[5], -C[1]),
        by(C[7], -C[5]),
    ]
    .map(|by| products(c[1], c[3], by));
    if !FEW {
        let others = [
            by(C[4], C[6]),
            by(-C[4], -C[2]),
            by(-C[4], C[2]),
            by(C[4], -C[6]),
        ];
        for (even, by) in even.iter_mut().zip(others) {
            *even = more_products(c[4], c[6], by, *even);
        }
    }
    if !FEW || LAST {
        let others = [
            by(C[5], C[7]),
            by(-C[1], -C[5]),
            by(C[7], C[3]),
            by(C[3], -C[1]),
        ];
        let fifth = if FEW { I16x8::all(0) } else { c[5] };
        for (odd, by) in odd.iter_mut().zip(others) {
            *odd = more_products(fifth, c[7], by, *odd);
        }
    }
    let [a, b, c, d] = std::array::from_fn(|i| add(even[i], odd[i]));
    let [h, g, f, e] = std::array::from_fn(|i| sub(even[i], odd[i]));
    [a, b, c, d, e, f, g, h]
}
/// Across, and then down. `DOWN` bits go after the first, so that `KEPT` are left behind the point, and
/// `LAST` after the second. `NARROW`: only the first four columns are something, but for a one in the last
/// place; `FEW`: and only the first four rows of these.
#[inline(always)]
fn vectors<
    const DOWN: i32,
    const LAST: i32,
    const KEPT: u32,
    const NARROW: bool,
    const FEW: bool,
>(
    c: &[i16; 64],
    first: i32,
) -> [I16x8; 8] {
    let (columns, _) = c.as_chunks::<8>();
    let columns = for_each_of!(8, I16x8::all(0), |i| I16x8::of(columns[i]));
    let mut rows;
    // (What a one in the last place comes to is known.)
    let last = I16x8::of(match (NARROW && c[63] != 0, KEPT) {
        (false, _) => [0; 8],
        (_, 5) => LAST_ONE_5,
        _ => LAST_ONE_3,
    });
    if FEW {
        // (Of four numbers to a column.)
        let across = waves::<1, true, false>(&columns, 0);
        let two = |i: usize| across[i][0].narrow_rounded::<DOWN>(across[i + 4][0]);
        let [a, b, c_, d] = [two(0), two(1), two(2), two(3)];
        let (ab, cd) = (a.mix_low(b), c_.mix_low(d));
        let (ef, gh) = (a.mix_high(b), c_.mix_high(d));
        let [low, high] = [ab.mix_low_2(cd), ab.mix_high_2(cd)];
        let [low_, high_] = [ef.mix_low_2(gh), ef.mix_high_2(gh)];
        rows = [I16x8::all(0); 8];
        rows[0] = low.mix_low_4(low_);
        rows[1] = low.mix_high_4(low_);
        rows[2] = high.mix_low_4(high_);
        rows[3] = high.mix_high_4(high_);
        rows[7] = last;
    } else {
        let across = waves::<2, NARROW, false>(&columns, 0);
        rows = turned(for_each_of!(8, last, |i| across[i][0]
            .narrow_rounded::<DOWN>(across[i][1])));
        if NARROW {
            rows[7] = rows[7].add(last);
        }
    }
    let more = (first << (14 + KEPT)) + (1 << (LAST - 1));
    let made = waves::<2, FEW, true>(&rows, more);
    for_each_of!(8, last, |i| made[i][0].narrow_down::<LAST>(made[i][1]))
}
/// What a one in the last place comes to across, with as many bits behind the point.
const LAST_ONE_5: [i16; 8] = [9, -25, 38, -44, 44, -38, 25, -9];
const LAST_ONE_3: [i16; 8] = [2, -6, 9, -11, 11, -9, 6, -2];

/// What each wave is in each place (`WAVES[x][u]`), in parts of `2^30`.
const WAVES: [[i32; 8]; 8] = {
    const FINE: [i32; 8] = [
        1_073_741_824,
        1_489_322_693,
        1_402_911_301,
        1_262_586_814,
        1_073_741_824,
        843_633_538,
        581_104_888,
        296_244_703,
    ];
    let (mut waves, mut i) = ([[0; 8]; 8], 0);
    while i < 64 {
        // (So many sixteenths of a half turn.)
        let (x, u) = (i / 8, i % 8);
        waves[x][u] = match (2 * x + 1) * u % 32 {
            i @ 0..=7 => FINE[i],
            8 | 24 => 0,
            i @ 9..=23 => -FINE[i.abs_diff(16)],
            i => FINE[32 - i],
        };
        i += 1;
    }
    waves
};
/// Whatever the coefficients are, sum by sum: exactly enough for every number there may be. (Those of eight-bit
/// samples have eleven bits and a sign. What a damaged file has beyond that is cut off.)
#[cold]
#[inline(never)]
fn exact(c: &[i16; 64], first: i32) -> [[i16; 8]; 8] {
    let c = c.map(|v| v.clamp(-2048, 2048));
    let columns = c.as_chunks::<8>().0;
    let half = WAVES.map(|waves| {
        let mut sums = [0_i64; 8];
        for (column, wave) in columns.iter().zip(waves) {
            for (sum, c) in sums.iter_mut().zip(column) {
                *sum += i64::from(wave) * i64::from(*c);
            }
        }
        // (20 bits behind the point.)
        sums.map(|sum| (sum + (1 << 9)) >> 10)
    });
    WAVES.map(|waves| {
        half.map(|half| {
            let mut sum = i64::from(first) << 44;
            for (half, wave) in half.iter().zip(waves) {
                sum += i64::from(wave >> 6) * half;
            }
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
