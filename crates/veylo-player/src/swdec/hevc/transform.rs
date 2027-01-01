//! From coefficients to what they add to a picture (8.6.4 to 8.6.6), by butterflies over eight
//! columns at a time.

use super::super::bands::Sample;
use super::super::kit::widest;
use super::super::kit::{Eights, Kit};
use super::super::lanes::{turned, I16x8, I32x4, Pair};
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
    /// A sum divided by `2^down`, rounded, and cut off below `-most` - 1 and above `most`.
    fn round(v: Self::Sum, down: u32, most: i32) -> Self;
    /// Added to a sample of up to `top`.
    fn onto<S: Sample>(self, v: S, top: i32) -> S;
    /// The sums of these and others, divided by `2^down` and rounded, as samples of up to `top`.
    fn settle<K: Kit, S: Sample, const E: usize>(
        kit: K,
        v: Eights<Self, E>,
        other: Eights<Self, E>,
        down: u32,
        top: i32,
    ) -> Eights<S, E>;
    /// The weights of samples ([`Sample::weights`]).
    type Weights<K: Kit, S: Sample, const N: usize>: Copy;
    fn weights<K: Kit, S: Sample, const N: usize>(kit: K, by: &[i16; N]) -> Self::Weights<K, S, N>;
    /// Sums of `N` samples, each times its weight, divided by `2^down` ([`Sample::weigh`]).
    fn weigh_samples<K: Kit, S: Sample, const N: usize, const E: usize>(
        kit: K,
        from: [&Eights<S, E>; N],
        by: &Self::Weights<K, S, N>,
        down: u32,
    ) -> Eights<Self, E>;
    /// The same of these, divided by 64.
    type Again<K: Kit, const N: usize>: Copy;
    fn again<K: Kit, const N: usize>(kit: K, by: &[i16; N]) -> Self::Again<K, N>;
    fn weigh_again<K: Kit, const N: usize, const E: usize>(
        kit: K,
        from: [&Eights<Self, E>; N],
        by: &Self::Again<K, N>,
    ) -> Eights<Self, E>;
    /// The sum of two, each times a weight, and of `more`, divided by `2^down`.
    fn weighed(self, by: i32, other: Self, other_by: i32, more: i32, down: u32) -> i32;
    /// The cosine transform of a block of `N` x `N`, of which only so many columns and rows are not
    /// zero. `by`: what its last sums are divided by, as a power of two, and the largest coefficient.
    fn turn_back<const N: usize>(c: &mut Block<Self>, size: (usize, usize), by: (u32, i32));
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
    fn round(v: i32, down: u32, _: i32) -> Self {
        Self::of(v.wrapping_add(1 << (down - 1)) >> down)
    }
    #[inline(always)]
    fn onto<S: Sample>(self, v: S, top: i32) -> S {
        let sum = (v.get() as Self).saturating_add(self);
        S::of(i32::from(sum.max(0).min(top as Self)))
    }
    #[inline(always)]
    fn settle<K: Kit, S: Sample, const E: usize>(
        kit: K,
        v: Eights<Self, E>,
        other: Eights<Self, E>,
        down: u32,
        top: i32,
    ) -> Eights<S, E> {
        S::settle(kit, v, other, down, top)
    }
    type Weights<K: Kit, S: Sample, const N: usize> = S::Weights<K, N>;
    #[inline(always)]
    fn weights<K: Kit, S: Sample, const N: usize>(kit: K, by: &[i16; N]) -> S::Weights<K, N> {
        S::weights(kit, by)
    }
    #[inline(always)]
    fn weigh_samples<K: Kit, S: Sample, const N: usize, const E: usize>(
        kit: K,
        from: [&Eights<S, E>; N],
        by: &S::Weights<K, N>,
        down: u32,
    ) -> Eights<Self, E> {
        S::weigh(kit, from, by, down)
    }
    type Again<K: Kit, const N: usize> = K::OfNumbers<N>;
    #[inline(always)]
    fn again<K: Kit, const N: usize>(kit: K, by: &[i16; N]) -> K::OfNumbers<N> {
        kit.of_numbers(by)
    }
    #[inline(always)]
    fn weigh_again<K: Kit, const N: usize, const E: usize>(
        kit: K,
        from: [&Eights<Self, E>; N],
        by: &K::OfNumbers<N>,
    ) -> Eights<Self, E> {
        kit.weigh(from.map(|line| *line), by, 6)
    }
    #[inline(always)]
    fn weighed(self, by: i32, other: Self, other_by: i32, more: i32, down: u32) -> i32 {
        let sum = i32::from(self) * i32::from(by as Self);
        let sum = sum.wrapping_add(i32::from(other) * i32::from(other_by as Self));
        sum.wrapping_add(more) >> down
    }
    #[inline(always)]
    fn turn_back<const N: usize>(c: &mut Block<Self>, size: (usize, usize), by: (u32, i32)) {
        eight_at_once::<N>(c, size, by.0);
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
    fn round(v: i64, down: u32, most: i32) -> Self {
        let most = i64::from(most);
        (v.wrapping_add(1 << (down - 1)) >> down).clamp(-most - 1, most) as Self
    }
    #[inline(always)]
    fn onto<S: Sample>(self, v: S, top: i32) -> S {
        S::of(v.get().saturating_add(self).clamp(0, top))
    }
    #[inline(always)]
    fn settle<K: Kit, S: Sample, const E: usize>(
        _: K,
        v: Eights<Self, E>,
        other: Eights<Self, E>,
        down: u32,
        top: i32,
    ) -> Eights<S, E> {
        each(|e, i| {
            let sum = v[e][i].wrapping_add(other[e][i]);
            S::of((sum.wrapping_add(1 << (down - 1)) >> down).clamp(0, top))
        })
    }
    type Weights<K: Kit, S: Sample, const N: usize> = [i16; N];
    #[inline(always)]
    fn weights<K: Kit, S: Sample, const N: usize>(_: K, by: &[i16; N]) -> [i16; N] {
        *by
    }
    #[inline(always)]
    fn weigh_samples<K: Kit, S: Sample, const N: usize, const E: usize>(
        _: K,
        from: [&Eights<S, E>; N],
        by: &[i16; N],
        down: u32,
    ) -> Eights<Self, E> {
        each(|e, i| {
            let each = from.iter().zip(by);
            let sum: i32 = each
                .map(|(line, by)| line[e][i].get() * i32::from(*by))
                .sum();
            sum >> down
        })
    }
    type Again<K: Kit, const N: usize> = [i16; N];
    #[inline(always)]
    fn again<K: Kit, const N: usize>(_: K, by: &[i16; N]) -> [i16; N] {
        *by
    }
    #[inline(always)]
    fn weigh_again<K: Kit, const N: usize, const E: usize>(
        _: K,
        from: [&Eights<Self, E>; N],
        by: &[i16; N],
    ) -> Eights<Self, E> {
        each(|e, i| {
            let each = from.iter().zip(by);
            let sum: i64 = each.map(|(line, by)| line[e][i].times(*by)).sum();
            (sum >> 6) as Self
        })
    }
    #[inline(always)]
    fn weighed(self, by: i32, other: Self, other_by: i32, more: i32, down: u32) -> i32 {
        let sum = i64::from(self) * i64::from(by) + i64::from(other) * i64::from(other_by);
        ((sum + i64::from(more)) >> down) as i32
    }
    #[inline(always)]
    fn turn_back<const N: usize>(c: &mut Block<Self>, size: (usize, usize), by: (u32, i32)) {
        by_the_book::<Self, N>(c, size, by);
    }
}

/// `E` times eight numbers, one by one.
#[inline(always)]
fn each<T: Copy + Default, const E: usize>(of: impl Fn(usize, usize) -> T) -> Eights<T, E> {
    let mut out = [[T::default(); 8]; E];
    for (e, out) in out.iter_mut().enumerate() {
        for (i, out) in out.iter_mut().enumerate() {
            *out = of(e, i);
        }
    }
    out
}

/// What a block adds may be any number: only coefficients have a largest one.
const ANY: i32 = 1 << 30;

/// Coefficients of up to 32 x 32, row by row, as many to a row as the block has.
pub(super) type Block<T> = [T; 1024];
/// What each coefficient of a transform of `N` places weighs at each of them (8-317).
const fn weight(n: usize, k: usize, place: usize) -> i16 {
    // The rows of the smaller ones are every other one of the next larger, and the second half of
    // each is the first one back to front, with the other sign for the odd ones.
    let (place, sign) = match place < n / 2 {
        true => (place, 1),
        false => (n - 1 - place, if k % 2 == 1 { -1 } else { 1 }),
    };
    sign * match (n, k % 2) {
        (_, _) if k == 0 => 64,
        (32, 1) => ODD32[k / 2][place],
        (16, 1) => ODD16[k / 2][place],
        (8, 1) => ODD8[k / 2][place],
        (4, 1) => [[83, 36], [36, -83]][k / 2][place],
        (2, _) => 64,
        _ => weight(n / 2, k / 2, place),
    }
}
/// The same with sums as wide as need be, every product by itself: only streams that ask for more
/// precision than any film has take this way.
fn by_the_book<T: Wide, const N: usize>(
    c: &mut Block<T>,
    (columns, rows): (usize, usize),
    (down, most): (u32, i32),
) {
    let mut turned = [[T::default(); N]; N];
    let sum = |line: &dyn Fn(usize) -> T, many: usize, place: usize| {
        (0..many).fold(T::Sum::default(), |sum, k| {
            T::plus(sum, line(k).times(weight(N, k, place)))
        })
    };
    for x in 0..columns.min(N) {
        for (y, out) in turned[x].iter_mut().enumerate() {
            *out = T::round(sum(&|k| c[k * N + x], rows.min(N), y), 7, most);
        }
    }
    for y in 0..N {
        for x in 0..N {
            c[y * N + x] = T::round(sum(&|k| turned[k][y], columns.min(N), x), down, ANY);
        }
    }
}

/// Eight sums of 32 bits.
type Sums = [I32x4; 2];
#[inline(always)]
fn plus(a: Sums, b: Sums) -> Sums {
    [a[0].add(b[0]), a[1].add(b[1])]
}
#[inline(always)]
fn minus(a: Sums, b: Sums) -> Sums {
    [a[0].sub(b[0]), a[1].sub(b[1])]
}
/// The sums of the odd lines for the first `H` places: line `k` of them is `c[(2 * k + 1) * apart]`,
/// and only the first `many` are not zero.
#[inline(always)]
fn odd_sums<const H: usize>(
    c: &[I16x8; 32],
    apart: usize,
    many: usize,
    table: &[[i16; H]; H],
) -> [Sums; H] {
    let mut out = [[I32x4::all(0); 2]; H];
    for (place, out) in out.iter_mut().enumerate() {
        for k in (0..many.min(H)).step_by(2) {
            let (one, two) = (c[((2 * k + 1) * apart) & 31], c[((2 * k + 3) * apart) & 31]);
            let by = Pair::of([table[k][place], table[k + 1][place]]);
            *out = one.more_products(two, by, *out);
        }
    }
    out
}
/// What the even lines come to for the first half of the places, and the odd ones, make all of them.
macro_rules! both_halves {
    ($even:expr, $odd:expr, $n:literal, $half:literal) => {{
        let (even, odd) = ($even, $odd);
        let mut out = [[I32x4::all(0); 2]; $n];
        for i in 0..$half {
            out[i] = plus(even[i], odd[i]);
            out[$n - 1 - i] = minus(even[i], odd[i]);
        }
        out
    }};
}
#[inline(always)]
fn sums_of_4(c: &[I16x8; 32], apart: usize) -> [Sums; 4] {
    let two = |a: usize, b: usize, by: [i16; 2]| {
        c[(a * apart) & 31].products(c[(b * apart) & 31], Pair::of(by))
    };
    let even = [two(0, 2, [64, 64]), two(0, 2, [64, -64])];
    let odd = [two(1, 3, [83, 36]), two(1, 3, [36, -83])];
    both_halves!(even, odd, 4, 2)
}
/// (`there`: how many of the lines are not zero.)
#[inline(always)]
fn sums_of_8(c: &[I16x8; 32], apart: usize, there: usize) -> [Sums; 8] {
    let odd = odd_sums(c, apart, there / 2, &ODD8);
    both_halves!(sums_of_4(c, 2 * apart), odd, 8, 4)
}
#[inline(always)]
fn sums_of_16(c: &[I16x8; 32], apart: usize, there: usize) -> [Sums; 16] {
    let odd = odd_sums(c, apart, there / 2, &ODD16);
    both_halves!(sums_of_8(c, 2 * apart, there.div_ceil(2)), odd, 16, 8)
}
#[inline(always)]
fn sums_of_32(c: &[I16x8; 32], there: usize) -> [Sums; 32] {
    let odd = odd_sums(c, 1, there / 2, &ODD32);
    both_halves!(sums_of_16(c, 2, there.div_ceil(2)), odd, 32, 16)
}

/// One dimension: down the first `columns` columns of `from`, of whose rows the first `rows` are not
/// zero (both multiples of 4). What comes out lies on its side in `to`.
#[inline(always)]
fn dimension<const N: usize>(
    from: &[i16],
    to: &mut [i16],
    (columns, rows): (usize, usize),
    down: u32,
) {
    let (from, _) = from.as_chunks::<N>();
    let half = I32x4::all(1 << (down - 1));
    for x in (0..columns).step_by(8) {
        let mut c = [I16x8::all(0); 32];
        for (c, row) in c.iter_mut().zip(&from[..rows]) {
            if let Some(line) = row[x..].first_chunk() {
                *c = I16x8::of(*line);
            }
        }
        let settle = |sums: &Sums| {
            let [low, high] = sums.map(|sum| sum.add(half).down(down));
            low.narrow(high)
        };
        let mut put = |sums: &[Sums]| {
            for (i, sums) in sums.as_chunks::<8>().0.iter().enumerate() {
                let mut tile = [I16x8::all(0); 8];
                for (tile, sums) in tile.iter_mut().zip(sums) {
                    *tile = settle(sums);
                }
                for (k, line) in turned(tile).into_iter().enumerate() {
                    if let Some(to) = to[(x + k) * N + i * 8..].first_chunk_mut() {
                        *to = line.get();
                    }
                }
            }
        };
        match N {
            8 => put(&sums_of_8(&c, 1, rows)),
            16 => put(&sums_of_16(&c, 1, rows)),
            _ => put(&sums_of_32(&c, rows)),
        }
    }
}
/// Two dimensions of 8 places or more.
#[inline(never)]
fn eight_at_once<const N: usize>(c: &mut Block<i16>, arg1: (usize, usize), down: u32) {
    widest(
        #[inline(always)]
        || eight_at_once_made::<N>(c, arg1, down),
    )
}
#[inline(always)]
fn eight_at_once_made<const N: usize>(
    c: &mut Block<i16>,
    (columns, rows): (usize, usize),
    down: u32,
) {
    let mut turned = [[0; N]; N];
    let turned = turned.as_flattened_mut();
    dimension::<N>(c, turned, (columns, rows), 7);
    dimension::<N>(turned, c, (N, columns.next_multiple_of(8)), down);
}

/// The two transforms of 4 x 4: `M` has a row for each coefficient.
#[inline(always)]
fn four<T: Wide>(c: &mut Block<T>, m: &[[i16; 4]; 4], (down, most): (u32, i32)) {
    let pass = |c: &[T; 16], down: u32, most: i32| -> [T; 16] {
        let mut sums = [T::Sum::default(); 16];
        for (k, by) in m.iter().enumerate() {
            for place in 0..4 {
                for i in 0..4 {
                    let more = c[k * 4 + i].times(by[place]);
                    sums[i * 4 + place] = T::plus(sums[i * 4 + place], more);
                }
            }
        }
        sums.map(|sum| T::round(sum, down, most))
    };
    if let Some(c) = c.first_chunk_mut::<16>() {
        *c = pass(&pass(c, 7, most), down, ANY);
    }
}

/// What the coefficients in `c` add to the picture, in their place. Only the first `columns` columns
/// and `rows` rows of them are not zero. `down` is by how much the last sums are divided, and `most`
/// the largest coefficient.
pub(super) fn inverse_cosine<T: Wide>(
    c: &mut Block<T>,
    log2: u32,
    (columns, rows): (usize, usize),
    by: (u32, i32),
) {
    const M: [[i16; 4]; 4] = [
        [64, 64, 64, 64],
        [83, 36, -36, -83],
        [64, -64, -64, 64],
        [36, -83, 83, -36],
    ];
    match log2 {
        2 => four(c, &M, by),
        3 => T::turn_back::<8>(c, (columns, rows), by),
        4 => T::turn_back::<16>(c, (columns, rows), by),
        _ => T::turn_back::<32>(c, (columns, rows), by),
    }
}
/// The sine transform of luma of 4 x 4 in an intra block.
pub(super) fn inverse_sine<T: Wide>(c: &mut Block<T>, by: (u32, i32)) {
    const M: [[i16; 4]; 4] = [
        [29, 55, 74, 84],
        [74, 74, 0, -74],
        [84, -29, -74, 55],
        [55, -84, 74, -29],
    ];
    four(c, &M, by);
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
    fn from_the_matrix(c: &[i32], n: usize, down: u32) -> Vec<i32> {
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
                    let want = from_the_matrix(&as_is, n, 10);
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
}
