//! From coefficients to what they add to a picture (8.6.4 to 8.6.6), by butterflies over eight
//! columns at a time.

use super::super::bands::Sample;
use super::tables::{ODD16, ODD32, ODD8};

/// What coefficients, what they add to the picture and predictions under way are kept in: 16 bits, or
/// 32 where the stream asks for more precision than any film has.
pub(super) trait Wide: Copy + Default + PartialEq + Send + Sync + 'static {
    /// What sums of products are kept in.
    type Sum: Copy + Default;
    /// Of a number, or the nearest one that fits.
    fn of(v: i32) -> Self;
    fn get(self) -> i32;
    fn times(self, by: i16) -> Self::Sum;
    fn plus(a: Self::Sum, b: Self::Sum) -> Self::Sum;
    fn minus(a: Self::Sum, b: Self::Sum) -> Self::Sum;
    /// A sum divided by `2^down`, rounded, and cut off below `-most` - 1 and above `most`.
    fn round(v: Self::Sum, down: u32, most: i32) -> Self;
    /// Added to a sample of up to `top`.
    fn onto<S: Sample>(self, v: S, top: i32) -> S;
    /// The sum of two divided by `2^down`, rounded, as a sample of up to `top`.
    fn settle<S: Sample>(self, other: Self, down: u32, top: i32) -> S;
    /// `N` samples, each times its weight, the sum divided by `2^down`.
    fn weigh_samples<S: Sample, const N: usize>(v: [S; N], by: &[i16; N], down: u32) -> Self;
    /// `N` of these, each times its weight, the sum divided by 64.
    fn weigh_again<const N: usize>(v: [Self; N], by: &[i16; N]) -> Self;
    /// The sum of two, each times a weight, and of `more`, divided by `2^down`.
    fn weighed(self, by: i32, other: Self, other_by: i32, more: i32, down: u32) -> i32;
}
impl Wide for i16 {
    type Sum = i32;
    #[inline(always)]
    fn of(v: i32) -> Self {
        v.clamp(-32768, 32767) as Self
    }
    #[inline(always)]
    fn get(self) -> i32 {
        i32::from(self)
    }
    #[inline(always)]
    fn times(self, by: i16) -> i32 {
        i32::from(self) * i32::from(by)
    }
    #[inline(always)]
    fn plus(a: i32, b: i32) -> i32 {
        a.wrapping_add(b)
    }
    #[inline(always)]
    fn minus(a: i32, b: i32) -> i32 {
        a.wrapping_sub(b)
    }
    #[inline(always)]
    fn round(v: i32, down: u32, _: i32) -> Self {
        Self::of(v.wrapping_add(1 << (down - 1)) >> down)
    }
    #[inline(always)]
    fn onto<S: Sample>(self, v: S, top: i32) -> S {
        let sum = (v.get() as Self).saturating_add(self);
        S::of(i32::from(sum.max(0).min(top as Self)))
    }
    #[inline(always)]
    fn settle<S: Sample>(self, other: Self, down: u32, top: i32) -> S {
        // (Where 16 bits do not hold the sum, it is brighter than any sample.)
        let sum = self.saturating_add(other).saturating_add(1 << (down - 1));
        S::of(i32::from((sum >> down).max(0).min(top as Self)))
    }
    #[inline(always)]
    fn weigh_samples<S: Sample, const N: usize>(v: [S; N], by: &[i16; N], down: u32) -> Self {
        if S::SMALL {
            // 16 bits hold any sum of samples of 8 bits. (The weights take turns: the two in the
            // middle are above zero, those beside them below it, and so on.)
            let mut sum = 0u16;
            for k in 0..N {
                let part = u16::from(v[k].get() as u8) * u16::from(by[k].unsigned_abs() as u8);
                sum = if (k % 2 == 1) == (k < N / 2) {
                    sum.wrapping_add(part)
                } else {
                    sum.wrapping_sub(part)
                };
            }
            return sum as Self;
        }
        let mut sum = 0i32;
        for k in 0..N {
            sum = sum.wrapping_add(i32::from(v[k].get() as Self) * i32::from(by[k]));
        }
        (sum >> down) as Self
    }
    #[inline(always)]
    fn weigh_again<const N: usize>(v: [Self; N], by: &[i16; N]) -> Self {
        let mut sum = 0i32;
        for k in 0..N {
            sum = sum.wrapping_add(i32::from(v[k]) * i32::from(by[k]));
        }
        (sum >> 6) as Self
    }
    #[inline(always)]
    fn weighed(self, by: i32, other: Self, other_by: i32, more: i32, down: u32) -> i32 {
        let sum = i32::from(self) * i32::from(by as Self);
        let sum = sum.wrapping_add(i32::from(other) * i32::from(other_by as Self));
        sum.wrapping_add(more) >> down
    }
}
impl Wide for i32 {
    type Sum = i64;
    #[inline(always)]
    fn of(v: i32) -> Self {
        v
    }
    #[inline(always)]
    fn get(self) -> i32 {
        self
    }
    #[inline(always)]
    fn times(self, by: i16) -> i64 {
        i64::from(self) * i64::from(by)
    }
    #[inline(always)]
    fn plus(a: i64, b: i64) -> i64 {
        a.wrapping_add(b)
    }
    #[inline(always)]
    fn minus(a: i64, b: i64) -> i64 {
        a.wrapping_sub(b)
    }
    #[inline(always)]
    fn round(v: i64, down: u32, most: i32) -> Self {
        let most = i64::from(most);
        (v.wrapping_add(1 << (down - 1)) >> down).clamp(-most - 1, most) as Self
    }
    #[inline(always)]
    fn onto<S: Sample>(self, v: S, top: i32) -> S {
        S::of(v.get().saturating_add(self).clamp(0, top))
    }
    #[inline(always)]
    fn settle<S: Sample>(self, other: Self, down: u32, top: i32) -> S {
        let sum = self.wrapping_add(other).wrapping_add(1 << (down - 1));
        S::of((sum >> down).clamp(0, top))
    }
    #[inline(always)]
    fn weigh_samples<S: Sample, const N: usize>(v: [S; N], by: &[i16; N], down: u32) -> Self {
        let mut sum = 0i32;
        for k in 0..N {
            sum = sum.wrapping_add(v[k].get() * i32::from(by[k]));
        }
        sum >> down
    }
    #[inline(always)]
    fn weigh_again<const N: usize>(v: [Self; N], by: &[i16; N]) -> Self {
        let mut sum = 0i32;
        for k in 0..N {
            sum = sum.wrapping_add(v[k].wrapping_mul(i32::from(by[k])));
        }
        sum >> 6
    }
    #[inline(always)]
    fn weighed(self, by: i32, other: Self, other_by: i32, more: i32, down: u32) -> i32 {
        let sum = i64::from(self) * i64::from(by) + i64::from(other) * i64::from(other_by);
        ((sum + i64::from(more)) >> down) as i32
    }
}

/// What a block adds may be any number: only coefficients have a largest one.
const ANY: i32 = 1 << 30;

/// Coefficients of up to 32 x 32, row by row, as many to a row as the block has.
pub(super) type Block<T> = [T; 1024];
/// `L` places side by side.
type Lanes<V, const L: usize> = [V; L];

#[inline(always)]
fn each<A: Copy, B: Copy, V: Copy + Default, const L: usize>(
    a: &Lanes<A, L>,
    b: &Lanes<B, L>,
    of: impl Fn(A, B) -> V,
) -> Lanes<V, L> {
    let mut out = [V::default(); L];
    for i in 0..L {
        out[i] = of(a[i], b[i]);
    }
    out
}
/// Adds `line` times `by`.
#[inline(always)]
fn add_times<T: Wide, const L: usize>(sum: &mut Lanes<T::Sum, L>, line: &Lanes<T, L>, by: i16) {
    for i in 0..L {
        sum[i] = T::plus(sum[i], line[i].times(by));
    }
}

/// One dimension of the transform of `N` places, for `L` of them side by side. Of `c` only the first
/// `there` lines are not zero.
trait Turn<T: Wide, const N: usize> {
    fn turn<const L: usize>(c: &[Lanes<T, L>; N], there: usize) -> [Lanes<T::Sum, L>; N];
}
struct Cosine;

/// What the even lines and the odd ones come to are added for the first half and subtracted for the
/// second one, back to front.
macro_rules! butterflies {
    ($n:literal, $half:literal, $even:expr, $odd:expr) => {{
        let (even, odd) = ($even, $odd);
        let mut out = [[T::Sum::default(); L]; $n];
        for i in 0..$half {
            out[i] = each(&even[i], &odd[i], T::plus);
            out[$n - 1 - i] = each(&even[i], &odd[i], T::minus);
        }
        out
    }};
}
/// Every other line, from the first.
macro_rules! even_lines {
    ($c:ident, $half:literal) => {{
        let mut even = [[T::default(); L]; $half];
        for i in 0..$half {
            even[i] = $c[2 * i];
        }
        even
    }};
}
/// The sums of the odd lines.
macro_rules! odd_lines {
    ($c:ident, $there:ident, $half:literal, $table:ident) => {{
        let mut odd = [[T::Sum::default(); L]; $half];
        for (i, by) in $table.iter().enumerate() {
            if 2 * i + 1 >= $there {
                break;
            }
            for (odd, by) in odd.iter_mut().zip(by) {
                add_times::<T, L>(odd, &$c[2 * i + 1], *by);
            }
        }
        odd
    }};
}
impl<T: Wide> Turn<T, 4> for Cosine {
    #[inline(always)]
    fn turn<const L: usize>(c: &[Lanes<T, L>; 4], _: usize) -> [Lanes<T::Sum, L>; 4] {
        let two = |a: usize, b: usize, by: [i16; 2]| {
            each(&c[a], &c[b], |a: T, b: T| T::plus(a.times(by[0]), b.times(by[1])))
        };
        let even = [two(0, 2, [64, 64]), two(0, 2, [64, -64])];
        let odd = [two(1, 3, [83, 36]), two(1, 3, [36, -83])];
        butterflies!(4, 2, even, odd)
    }
}
impl<T: Wide> Turn<T, 8> for Cosine {
    #[inline(always)]
    fn turn<const L: usize>(c: &[Lanes<T, L>; 8], there: usize) -> [Lanes<T::Sum, L>; 8] {
        let even = <Self as Turn<T, 4>>::turn(&even_lines!(c, 4), there.div_ceil(2));
        butterflies!(8, 4, even, odd_lines!(c, there, 4, ODD8))
    }
}
impl<T: Wide> Turn<T, 16> for Cosine {
    #[inline(always)]
    fn turn<const L: usize>(c: &[Lanes<T, L>; 16], there: usize) -> [Lanes<T::Sum, L>; 16] {
        let even = <Self as Turn<T, 8>>::turn(&even_lines!(c, 8), there.div_ceil(2));
        butterflies!(16, 8, even, odd_lines!(c, there, 8, ODD16))
    }
}
impl<T: Wide> Turn<T, 32> for Cosine {
    #[inline(always)]
    fn turn<const L: usize>(c: &[Lanes<T, L>; 32], there: usize) -> [Lanes<T::Sum, L>; 32] {
        let even = <Self as Turn<T, 16>>::turn(&even_lines!(c, 16), there.div_ceil(2));
        butterflies!(32, 16, even, odd_lines!(c, there, 16, ODD32))
    }
}
/// The sine transform of luma of 4 x 4 in an intra block.
struct Sine;
impl<T: Wide> Turn<T, 4> for Sine {
    #[inline(always)]
    fn turn<const L: usize>(c: &[Lanes<T, L>; 4], _: usize) -> [Lanes<T::Sum, L>; 4] {
        const M: [[i16; 4]; 4] = [
            [29, 55, 74, 84],
            [74, 74, 0, -74],
            [84, -29, -74, 55],
            [55, -84, 74, -29],
        ];
        let mut out = [[T::Sum::default(); L]; 4];
        for (line, by) in c.iter().zip(M) {
            for (out, by) in out.iter_mut().zip(by) {
                add_times::<T, L>(out, line, by);
            }
        }
        out
    }
}

/// Rows for columns.
#[inline(always)]
pub(super) fn sideways<T: Copy + Default, const L: usize>(c: &[[T; L]; L]) -> [[T; L]; L] {
    let mut out = *c;
    // The first half and the second one mixed, one by one, as often as the side can be halved.
    let mut half = 1;
    while half < L {
        let all = out;
        let (one, two) = all.as_flattened().split_at(L * L / 2);
        let both = one.iter().zip(two);
        for (out, (one, two)) in out.as_flattened_mut().chunks_exact_mut(2).zip(both) {
            out[0] = *one;
            out[1] = *two;
        }
        half *= 2;
    }
    out
}

/// One dimension: down the first `columns` columns of `from`, of whose rows the first `rows` are not
/// zero. What comes out lies on its side in `to`.
#[inline(always)]
fn dimension<T: Wide, W: Turn<T, N>, const N: usize, const L: usize>(
    from: &[T],
    to: &mut [T],
    (columns, rows): (usize, usize),
    (down, most): (u32, i32),
) {
    let (from, _) = from.as_chunks::<N>();
    for x in (0..columns).step_by(L) {
        let mut c = [[T::default(); L]; N];
        for (c, row) in c.iter_mut().zip(&from[..rows]) {
            c.copy_from_slice(&row[x..x + L]);
        }
        let sums = W::turn(&c, rows);
        for (y, sums) in sums.as_chunks::<L>().0.iter().enumerate() {
            let mut tile = [[T::default(); L]; L];
            for (tile, sum) in tile.iter_mut().zip(sums) {
                for i in 0..L {
                    tile[i] = T::round(sum[i], down, most);
                }
            }
            for (i, line) in sideways(&tile).iter().enumerate() {
                to[(x + i) * N + y * L..][..L].copy_from_slice(line);
            }
        }
    }
}
/// What the coefficients in `c` add to the picture, in their place. Only the first `columns` columns
/// and `rows` rows of them are not zero (both multiples of 4).
#[inline(never)]
fn both<T: Wide, W: Turn<T, N>, const N: usize, const L: usize>(
    c: &mut Block<T>,
    (columns, rows): (usize, usize),
    (down, most): (u32, i32),
) {
    let mut turned = [[T::default(); N]; N];
    let turned = turned.as_flattened_mut();
    dimension::<T, W, N, L>(c, turned, (columns, rows), (7, most));
    dimension::<T, W, N, L>(turned, c, (N, columns.next_multiple_of(L)), (down, ANY));
}

/// Whose coefficients it takes: `down` is by how much the last sums are divided, and `most` the
/// largest coefficient.
pub(super) fn inverse_cosine<T: Wide>(
    c: &mut Block<T>,
    log2: u32,
    (columns, rows): (usize, usize),
    by: (u32, i32),
) {
    match log2 {
        2 => both::<T, Cosine, 4, 4>(c, (4, 4), by),
        3 => both::<T, Cosine, 8, 8>(c, (8, rows), by),
        4 => both::<T, Cosine, 16, 8>(c, (columns, rows), by),
        _ => both::<T, Cosine, 32, 8>(c, (columns, rows), by),
    }
}
pub(super) fn inverse_sine<T: Wide>(c: &mut Block<T>, by: (u32, i32)) {
    both::<T, Sine, 4, 4>(c, (4, 4), by);
}
/// The same where there is only the first coefficient: it adds as much everywhere.
pub(super) fn only_first<T: Wide>(v: T, (down, most): (u32, i32)) -> T {
    T::round(T::round(v.times(64), 7, most).times(64), down, ANY)
}

/// Adds what a block of `n` x `n` has to the samples that are there.
pub(super) fn add<S: Sample, T: Wide>(
    out: &mut [S],
    stride: usize,
    n: usize,
    more: &Block<T>,
    top: i32,
) {
    match n {
        4 => add_of::<S, T, 4>(out, stride, more, top),
        8 => add_of::<S, T, 8>(out, stride, more, top),
        16 => add_of::<S, T, 16>(out, stride, more, top),
        _ => add_of::<S, T, 32>(out, stride, more, top),
    }
}
fn add_of<S: Sample, T: Wide, const N: usize>(
    out: &mut [S],
    stride: usize,
    more: &Block<T>,
    top: i32,
) {
    let more = &more.as_chunks::<N>().0[..N];
    for (line, more) in out.chunks_mut(stride).zip(more) {
        let Some(line) = line.first_chunk_mut::<N>() else {
            return;
        };
        for i in 0..N {
            line[i] = more[i].onto(line[i], top);
        }
    }
}
/// Adds the same everywhere.
pub(super) fn add_all<S: Sample, T: Wide>(
    out: &mut [S],
    stride: usize,
    n: usize,
    more: T,
    top: i32,
) {
    for line in out.chunks_mut(stride).take(n) {
        for v in &mut line[..n] {
            *v = more.onto(*v, top);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The transform as the standard writes it, a sum over the whole matrix.
    fn by_the_book(c: &[i32], n: usize, down: u32) -> Vec<i32> {
        const COS: [i32; 33] = [
            64, 90, 90, 90, 89, 88, 87, 85, 83, 82, 80, 78, 75, 73, 70, 67, 64, 61, 57, 54, 50, 46,
            43, 38, 36, 31, 25, 22, 18, 13, 9, 4, 0,
        ];
        let m = |k: usize, i: usize| match (k * (32 / n) * (2 * i + 1)) % 128 {
            a @ 0..=32 => COS[a],
            a @ 33..=64 => -COS[64 - a],
            a @ 65..=96 => -COS[a - 64],
            a => COS[128 - a],
        };
        let mut t = vec![0; n * n];
        for x in 0..n {
            for y in 0..n {
                let sum: i32 = (0..n).map(|k| m(k, y) * c[k * n + x]).sum();
                t[y * n + x] = ((sum + 64) >> 7).clamp(-32768, 32767);
            }
        }
        let mut out = vec![0; n * n];
        for y in 0..n {
            for x in 0..n {
                let sum: i32 = (0..n).map(|k| m(k, x) * t[y * n + k]).sum();
                out[y * n + x] = (sum + (1 << (down - 1))) >> down;
            }
        }
        out
    }

    #[test]
    fn the_butterflies_give_what_the_matrix_gives() {
        fn check<T: Wide>(rng: &mut Rng) {
            for log2 in 2..=5u32 {
                let n = 1usize << log2;
                for (columns, rows) in [(n, n), (4, 4), (4, n), (n, 4), (12, 8), (8, 20)] {
                    let (columns, rows) = (columns.min(n), rows.min(n));
                    let mut c = [T::default(); 1024];
                    for y in 0..rows {
                        for x in 0..columns {
                            c[y * n + x] = T::of(rng.below(700) as i32 - 350);
                        }
                    }
                    let as_is: Vec<i32> = c[..n * n].iter().map(|v| v.get()).collect();
                    let want = by_the_book(&as_is, n, 10);
                    inverse_cosine(&mut c, log2, (columns, rows), (10, 32767));
                    let made: Vec<i32> = c[..n * n].iter().map(|v| v.get()).collect();
                    assert_eq!(made, want, "{n} with {columns} x {rows}");
                }
                let first = rng.below(4000) as i32 - 2000;
                let mut c = [T::default(); 1024];
                c[0] = T::of(first);
                inverse_cosine(&mut c, log2, (4, 4), (12, 32767));
                let all = only_first(T::of(first), (12, 32767));
                assert!(c[..n * n].iter().all(|v| *v == all), "{first} alone in {n}");
            }
        }
        let mut rng = Rng(7);
        for _ in 0..20 {
            check::<i16>(&mut rng);
            check::<i32>(&mut rng);
        }
    }

    #[test]
    fn what_is_turned_twice_is_as_before() {
        let c: [[u16; 8]; 8] = std::array::from_fn(|y| std::array::from_fn(|x| (y * 8 + x) as u16));
        let turned = sideways(&c);
        assert!((0..64).all(|i| turned[i % 8][i / 8] == c[i / 8][i % 8]));
        assert_eq!(sideways(&turned), c);
    }
}
