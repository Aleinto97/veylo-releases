//! From coefficients to what they add to a picture (8.7): sums, differences and turns of two numbers
//! at a time, over eight rows or columns at once.

use super::super::bands::Sample;
use super::super::lanes::{turned, I16x8, I32x4, Pair};
use super::super::rows::RowsMut;
use super::read::Residue;

/// `16384 * cos(angle * pi / 64)`.
const fn cos(angle: usize) -> i16 {
    const COS: [i16; 33] = [
        16384, 16364, 16305, 16207, 16069, 15893, 15679, 15426, 15137, 14811, 14449, 14053, 13623,
        13160, 12665, 12140, 11585, 11003, 10394, 9760, 9102, 8423, 7723, 7005, 6270, 5520, 4756,
        3981, 3196, 2404, 1606, 804, 0,
    ];
    match angle % 128 {
        a if a <= 32 => COS[a],
        a if a <= 64 => -COS[64 - a],
        a if a <= 96 => -COS[a - 64],
        a => COS[128 - a],
    }
}
const fn sin(angle: usize) -> i16 {
    cos(angle + 96)
}

/// Eight numbers on their way through a transform.
trait Eight: Copy {
    /// One of them.
    type One: Copy + Default;
    /// Sums of products, before they are rounded.
    type Sums: Copy;
    fn of(v: &[Self::One; 8]) -> Self;
    fn get(self) -> [Self::One; 8];
    fn plus(self, other: Self) -> Self;
    fn less(self, other: Self) -> Self;
    /// `self` times the first and `other` times the second.
    fn times(self, other: Self, by: [i16; 2]) -> Self::Sums;
    fn add(one: Self::Sums, two: Self::Sums) -> Self::Sums;
    fn sub(one: Self::Sums, two: Self::Sums) -> Self::Sums;
    /// Divided by `2^14` and rounded.
    fn settle(sums: Self::Sums) -> Self;
    /// Rows for columns.
    fn turned(rows: [Self; 8]) -> [Self; 8];
    /// Of the first four places of the first four.
    fn turned_4(rows: [Self; 4]) -> [Self; 4];
    /// Divided by `2^down`, rounded, and added to samples of up to `top`.
    fn onto<S: Sample>(self, line: &[S; 8], down: u32, top: i32) -> [S; 8];
}
/// As long as 16 bits hold all there is on the way: always with 8 bits, and nearly always with more.
impl Eight for I16x8 {
    type One = i16;
    type Sums = [I32x4; 2];
    #[inline(always)]
    fn of(v: &[i16; 8]) -> Self {
        Self::of(*v)
    }
    #[inline(always)]
    fn get(self) -> [i16; 8] {
        self.get()
    }
    #[inline(always)]
    fn plus(self, other: Self) -> Self {
        self.add(other)
    }
    #[inline(always)]
    fn less(self, other: Self) -> Self {
        self.sub(other)
    }
    #[inline(always)]
    fn times(self, other: Self, by: [i16; 2]) -> [I32x4; 2] {
        self.products(other, Pair::of(by))
    }
    #[inline(always)]
    fn add(one: [I32x4; 2], two: [I32x4; 2]) -> [I32x4; 2] {
        [one[0].add(two[0]), one[1].add(two[1])]
    }
    #[inline(always)]
    fn sub(one: [I32x4; 2], two: [I32x4; 2]) -> [I32x4; 2] {
        [one[0].sub(two[0]), one[1].sub(two[1])]
    }
    #[inline(always)]
    fn settle(sums: [I32x4; 2]) -> Self {
        sums[0].narrow_rounded::<14>(sums[1])
    }
    #[inline(always)]
    fn turned(rows: [Self; 8]) -> [Self; 8] {
        turned(rows)
    }
    #[inline(always)]
    fn turned_4([a, b, c, d]: [Self; 4]) -> [Self; 4] {
        let (ab, cd) = (a.mix_low(b), c.mix_low(d));
        let (low, high) = (ab.mix_low_2(cd), ab.mix_high_2(cd));
        [low, low.mix_high_4(low), high, high.mix_high_4(high)]
    }
    #[inline(always)]
    fn onto<S: Sample>(self, line: &[S; 8], down: u32, top: i32) -> [S; 8] {
        let sum = S::lanes(line).add_most(self.rounded(down));
        if S::SMALL {
            return S::of_lanes(sum);
        }
        S::of_lanes(sum.within(I16x8::all(0), I16x8::all(top as i16)))
    }
}
/// The rest.
#[derive(Clone, Copy)]
struct Deep([i32; 8]);
impl Deep {
    #[inline(always)]
    fn each<T>(self, other: Self, of: impl Fn(i32, i32) -> T) -> [T; 8] {
        std::array::from_fn(|i| of(self.0[i], other.0[i]))
    }
}
impl Eight for Deep {
    type One = i32;
    type Sums = [i64; 8];
    #[inline(always)]
    fn of(v: &[i32; 8]) -> Self {
        Self(*v)
    }
    #[inline(always)]
    fn get(self) -> [i32; 8] {
        self.0
    }
    #[inline(always)]
    fn plus(self, other: Self) -> Self {
        Self(self.each(other, i32::wrapping_add))
    }
    #[inline(always)]
    fn less(self, other: Self) -> Self {
        Self(self.each(other, i32::wrapping_sub))
    }
    #[inline(always)]
    fn times(self, other: Self, by: [i16; 2]) -> [i64; 8] {
        let by = by.map(i64::from);
        self.each(other, |a, b| i64::from(a) * by[0] + i64::from(b) * by[1])
    }
    #[inline(always)]
    fn add(one: [i64; 8], two: [i64; 8]) -> [i64; 8] {
        std::array::from_fn(|i| one[i] + two[i])
    }
    #[inline(always)]
    fn sub(one: [i64; 8], two: [i64; 8]) -> [i64; 8] {
        std::array::from_fn(|i| one[i] - two[i])
    }
    #[inline(always)]
    fn settle(sums: [i64; 8]) -> Self {
        Self(sums.map(|sum| ((sum + (1 << 13)) >> 14) as i32))
    }
    #[inline(always)]
    fn turned(rows: [Self; 8]) -> [Self; 8] {
        std::array::from_fn(|y| Self(std::array::from_fn(|x| rows[x].0[y])))
    }
    #[inline(always)]
    fn turned_4(rows: [Self; 4]) -> [Self; 4] {
        std::array::from_fn(|y| Self(std::array::from_fn(|x| rows[x & 3].0[y])))
    }
    #[inline(always)]
    fn onto<S: Sample>(self, line: &[S; 8], down: u32, top: i32) -> [S; 8] {
        std::array::from_fn(|i| {
            let more = self.0[i].wrapping_add(1 << down >> 1) >> down;
            S::of(line[i].get().wrapping_add(more).clamp(0, top))
        })
    }
}

/// Two places turned by an angle (B of the standard).
#[inline(always)]
fn turn<T: Eight>(t: &mut [T], a: usize, b: usize, angle: usize) {
    let (cos, sin) = (cos(angle), sin(angle));
    let (one, two) = (t[a], t[b]);
    t[a] = T::settle(one.times(two, [cos, -sin]));
    t[b] = T::settle(one.times(two, [sin, cos]));
}
/// The same, and the two change places.
#[inline(always)]
fn turn_over<T: Eight>(t: &mut [T], a: usize, b: usize, angle: usize) {
    turn(t, a, b, angle);
    t.swap(a, b);
}
/// The sum of two and their difference (H).
#[inline(always)]
fn both<T: Eight>(t: &mut [T], a: usize, b: usize) {
    (t[a], t[b]) = (t[a].plus(t[b]), t[a].less(t[b]));
}
#[inline(always)]
fn turned_by<T: Eight>(t: &[T], (a, b, angle): (usize, usize, usize)) -> [T::Sums; 2] {
    let (cos, sin) = (cos(angle), sin(angle));
    [t[a].times(t[b], [sin, cos]), t[a].times(t[b], [cos, -sin])]
}
/// Two pairs turned, and the sums and differences of what comes out, rounded only then (SB, SH).
#[inline(always)]
fn join<T: Eight>(t: &mut [T], one: (usize, usize, usize), two: (usize, usize, usize)) {
    let (x, y) = (turned_by(t, one), turned_by(t, two));
    t[one.0] = T::settle(T::add(x[0], y[0]));
    t[two.0] = T::settle(T::sub(x[0], y[0]));
    t[one.1] = T::settle(T::add(x[1], y[1]));
    t[two.1] = T::settle(T::sub(x[1], y[1]));
}
/// One step after the other, each written out, for the compiler to see all places.
macro_rules! steps {
    ($t:ident; $($step:ident: $(($($at:expr),+))+;)+) => {
        $($($step(&mut $t, $($at),+);)+)+
    };
}

// The cosine transforms (8.7.1.3): each is the next smaller one of its even places, with what the
// odd ones make added to its first half, and taken from it, back to front, for the second.
macro_rules! with_odd {
    ($even:expr, $odd:expr, $n:literal, $half:literal) => {{
        let (even, odd) = ($even, $odd);
        let mut out = [even[0]; $n];
        for i in 0..$half {
            out[i] = even[i].plus(odd[$half - 1 - i]);
            out[$n - 1 - i] = even[i].less(odd[$half - 1 - i]);
        }
        out
    }};
}
#[inline(always)]
fn cosine_4<T: Eight>(x: [T; 4]) -> [T; 4] {
    let (mut even, mut t) = ([x[0], x[2]], [x[1], x[3]]);
    steps! { even; turn_over: (0, 1, 16); }
    steps! { t; turn: (0, 1, 24); }
    with_odd!(even, t, 4, 2)
}
#[inline(always)]
fn cosine_8<T: Eight>(x: [T; 8]) -> [T; 8] {
    let mut t = [x[1], x[5], x[3], x[7]];
    steps! { t;
        turn: (0, 3, 28) (1, 2, 12);
        both: (0, 1) (3, 2);
        turn_over: (2, 1, 16);
    }
    with_odd!(cosine_4([x[0], x[2], x[4], x[6]]), t, 8, 4)
}
#[inline(always)]
fn cosine_16<T: Eight>(x: [T; 16]) -> [T; 16] {
    let mut t = [x[1], x[9], x[5], x[13], x[3], x[11], x[7], x[15]];
    steps! { t;
        turn: (0, 7, 30) (1, 6, 14) (2, 5, 22) (3, 4, 6);
        both: (0, 1) (3, 2) (4, 5) (7, 6);
        turn_over: (6, 1, 24) (2, 5, 72);
        both: (0, 3) (1, 2) (7, 4) (6, 5);
        turn_over: (5, 2, 16) (4, 3, 16);
    }
    let even = [x[0], x[2], x[4], x[6], x[8], x[10], x[12], x[14]];
    with_odd!(cosine_8(even), t, 16, 8)
}
#[inline(always)]
fn cosine_32<T: Eight>(x: [T; 32]) -> [T; 32] {
    let mut t = [
        x[1], x[17], x[9], x[25], x[5], x[21], x[13], x[29], x[3], x[19], x[11], x[27], x[7],
        x[23], x[15], x[31],
    ];
    steps! { t;
        turn: (0, 15, 31) (1, 14, 15) (2, 13, 23) (3, 12, 7);
        turn: (4, 11, 27) (5, 10, 11) (6, 9, 19) (7, 8, 3);
        both: (0, 1) (3, 2) (4, 5) (7, 6) (8, 9) (11, 10) (12, 13) (15, 14);
        turn_over: (14, 1, 28) (10, 5, 12) (6, 9, 84) (2, 13, 68);
        both: (0, 3) (1, 2) (7, 4) (6, 5) (8, 11) (9, 10) (15, 12) (14, 13);
        turn_over: (13, 2, 24) (12, 3, 24) (5, 10, 72) (4, 11, 72);
        both: (0, 7) (1, 6) (2, 5) (3, 4) (15, 8) (14, 9) (13, 10) (12, 11);
        turn_over: (11, 4, 16) (10, 5, 16) (9, 6, 16) (8, 7, 16);
    }
    let mut even = [x[0]; 16];
    for (i, even) in even.iter_mut().enumerate() {
        *even = x[2 * i];
    }
    with_odd!(cosine_16(even), t, 32, 16)
}

// The sine transforms (8.7.1.6 to 8.7.1.8).
#[inline(always)]
fn sine_4<T: Eight>(x: [T; 4]) -> [T; 4] {
    const A: i16 = 5283;
    const B: i16 = 9929;
    const C: i16 = 13377;
    const D: i16 = 15212;
    let of = |[a, b, c, d]: [i16; 4]| {
        T::settle(T::add(x[0].times(x[1], [a, b]), x[2].times(x[3], [c, d])))
    };
    [
        of([A, C, D, B]),
        of([B, C, -A, -D]),
        of([C, 0, -C, C]),
        of([D, -C, B, -A]),
    ]
}
#[inline(always)]
fn neg<T: Eight>(v: T) -> T {
    v.less(v).less(v)
}
#[inline(always)]
fn sine_8<T: Eight>(x: [T; 8]) -> [T; 8] {
    let mut t = [x[7], x[0], x[5], x[2], x[3], x[4], x[1], x[6]];
    steps! { t;
        join: ((0, 1, 30), (4, 5, 14)) ((2, 3, 22), (6, 7, 6));
        join: ((4, 5, 24), (6, 7, 120));
        both: (0, 2) (1, 3);
        turn_over: (2, 3, 16) (6, 7, 16);
    }
    let [a, b, c, d, e, f, g, h] = t;
    [a, neg(e), g, neg(c), d, neg(h), f, neg(b)]
}
#[inline(always)]
fn sine_16<T: Eight>(x: [T; 16]) -> [T; 16] {
    let mut t = [
        x[15], x[0], x[13], x[2], x[11], x[4], x[9], x[6], x[7], x[8], x[5], x[10], x[3], x[12],
        x[1], x[14],
    ];
    steps! { t;
        join: ((0, 1, 31), (8, 9, 15)) ((2, 3, 27), (10, 11, 11));
        join: ((4, 5, 23), (12, 13, 7)) ((6, 7, 19), (14, 15, 3));
        join: ((8, 9, 28), (12, 13, 124)) ((10, 11, 12), (14, 15, 108));
        both: (0, 4) (1, 5) (2, 6) (3, 7);
        join: ((4, 5, 24), (6, 7, 120)) ((12, 13, 24), (14, 15, 120));
        both: (0, 2) (1, 3) (8, 10) (9, 11);
        turn: (2, 3, 48) (6, 7, 112) (10, 11, 112) (14, 15, 48);
    }
    [
        t[0],
        neg(t[8]),
        t[12],
        neg(t[4]),
        t[6],
        t[14],
        t[10],
        t[2],
        t[3],
        t[11],
        t[15],
        t[7],
        t[5],
        neg(t[13]),
        t[9],
        neg(t[1]),
    ]
}

/// One dimension of `N` places.
#[inline(always)]
fn dimension<T: Eight, const N: usize, const SINE: bool>(x: [T; N]) -> [T; N] {
    macro_rules! by {
        ($n:literal: $way:ident) => {{
            let mut own = [x[0]; $n];
            own[..N].copy_from_slice(&x);
            let made = $way(own);
            std::array::from_fn(|i| made[i])
        }};
    }
    match (N, SINE) {
        (4, false) => by!(4: cosine_4),
        (4, true) => by!(4: sine_4),
        (8, false) => by!(8: cosine_8),
        (8, true) => by!(8: sine_8),
        (16, false) => by!(16: cosine_16),
        (16, true) => by!(16: sine_16),
        _ => by!(32: cosine_32),
    }
}
/// The numbers of eight rows or columns; from `there` on there are none. `MOST`: nor from there on,
/// which is known beforehand: so the compiler leaves out what they would have made.
#[inline(always)]
fn load<T: Eight, const N: usize, const MOST: usize>(
    from: &[T::One],
    at: usize,
    there: usize,
) -> [T; N] {
    let none = T::of(&[T::One::default(); 8]);
    let mut out = [none; N];
    let lines = from.chunks_exact(N);
    for (i, (out, line)) in out[..MOST].iter_mut().zip(lines).enumerate() {
        if MOST == N && i >= there {
            break;
        }
        if N == 4 {
            let mut four = [T::One::default(); 8];
            four[..4].copy_from_slice(line);
            *out = T::of(&four);
        } else if let Some(line) = line[at..].first_chunk() {
            *out = T::of(line);
        }
    }
    out
}
/// The rows of a block: `c` has them on their side, only the first `columns` and `rows` of them are
/// not zero, and what comes out stands as it should.
#[inline(always)]
fn rows<T: Eight, const N: usize, const MOST: usize, const SINE: bool>(
    c: &[T::One],
    (columns, rows): (usize, usize),
    out: &mut [T::One],
) {
    for y in (0..rows).step_by(8) {
        let made = dimension::<T, N, SINE>(load::<T, N, MOST>(c, y, columns));
        if N == 4 {
            let four = T::turned_4([made[0], made[1], made[2], made[3]]);
            for (out, line) in out.chunks_exact_mut(4).zip(four) {
                out.copy_from_slice(&line.get()[..4]);
            }
            return;
        }
        // (Eight lines, of which each tile fills eight places.)
        let Some(out) = out.get_mut(y * N..(y + 8) * N) else {
            return;
        };
        for (i, tile) in made.as_chunks::<8>().0.iter().enumerate() {
            for (out, line) in out.chunks_exact_mut(N).zip(T::turned(*tile)) {
                if let Some(out) = out.as_chunks_mut::<8>().0.get_mut(i) {
                    *out = line.get();
                }
            }
        }
    }
}
/// And its columns, of which the first `rows` numbers are not zero, onto the picture.
#[inline(always)]
fn columns<T: Eight, S: Sample, const N: usize, const MOST: usize, const SINE: bool>(
    c: &[T::One],
    rows: usize,
    to: &mut To<S>,
) {
    let down = (N.ilog2() + 2).min(6);
    // (Whole eights of them were made.)
    let rows = rows.next_multiple_of(8).min(N);
    if N == 4 {
        let made = dimension::<T, N, SINE>(load::<T, N, MOST>(c, 0, rows));
        for (line, more) in RowsMut::<S, 4>::new(to.out, to.stride, N).zip(made) {
            let mut eight = [S::default(); 8];
            eight[..4].copy_from_slice(line);
            line.copy_from_slice(&more.onto(&eight, down, to.top)[..4]);
        }
        return;
    }
    for x in (0..N).step_by(8) {
        let made = dimension::<T, N, SINE>(load::<T, N, MOST>(c, x, rows));
        for (line, more) in RowsMut::<S, 8>::new(&mut to.out[x..], to.stride, N).zip(made) {
            *line = more.onto(line, down, to.top);
        }
    }
}

/// Where a block goes: from the first sample of `out` on, whose lines lie `stride` apart, and the
/// largest sample.
pub(super) struct To<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    pub top: i32,
}
/// Room to work in, kept from one block to the next.
pub(super) struct Work {
    /// Zeros, but for the block at hand.
    c: [i16; 1024],
    half: [i16; 1024],
    /// The same for numbers that 16 bits do not hold.
    deep: [[i32; 1024]; 2],
}
impl Default for Work {
    fn default() -> Self {
        Self {
            c: [0; 1024],
            half: [0; 1024],
            deep: [[0; 1024]; 2],
        }
    }
}

/// Adds a block of `4 << tx` places a side to the picture.
pub(super) fn add<S: Sample>(work: &mut Work, tx: u8, residue: Residue, mut to: To<S>) {
    let Residue { list, kind, reach } = residue;
    if (reach, kind) == (0, 0) {
        // (Of the largest blocks that may be the first four.)
        if let [one] = list {
            if one & 1023 == 0 {
                return flat(tx, *one as i32 >> 10, &mut to);
            }
        }
    }
    let half = u32::from(tx == 3);
    let size = [reach & 15, reach >> 4].map(|last| (usize::from(last) + 1) << half);
    let size = (size[0], size[1]);
    let place = |v: u32| v as usize & 1023;
    let mut all = 0;
    for v in list {
        let one = *v as i32 >> 10;
        work.c[place(*v)] = one as i16;
        all += if S::SMALL { 0 } else { one.unsigned_abs() };
    }
    // (What is on the way is never larger than all of them together, but for what rounding adds.)
    if all <= 32_000 {
        both_ways::<I16x8, S>(tx, kind, &work.c, &mut work.half, size, &mut to);
    } else {
        let [c, half] = &mut work.deep;
        list.iter().for_each(|v| c[place(*v)] = *v as i32 >> 10);
        both_ways::<Deep, S>(tx, kind, c, half, size, &mut to);
        list.iter().for_each(|v| c[place(*v)] = 0);
    }
    list.iter().for_each(|v| work.c[place(*v)] = 0);
}
#[inline(always)]
fn both_ways<T: Eight, S: Sample>(
    tx: u8,
    kind: u8,
    c: &[T::One],
    half: &mut [T::One],
    size: (usize, usize),
    to: &mut To<S>,
) {
    /// (Each by itself: together they would be one very large function.)
    #[inline(never)]
    fn across<T: Eight, const N: usize, const MOST: usize, const SINE: bool>(
        c: &[T::One],
        size: (usize, usize),
        half: &mut [T::One],
    ) {
        rows::<T, N, MOST, SINE>(c, size, half);
    }
    #[inline(never)]
    fn down<T: Eight, S: Sample, const N: usize, const MOST: usize, const SINE: bool>(
        half: &[T::One],
        rows: usize,
        to: &mut To<S>,
    ) {
        columns::<T, S, N, MOST, SINE>(half, rows, to);
    }
    /// The same, made for processors that have AVX2: its instructions say where a result goes, and so
    /// there are fewer.
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline(never)]
    fn across_avx2<T: Eight, const N: usize, const MOST: usize, const SINE: bool>(
        c: &[T::One],
        size: (usize, usize),
        half: &mut [T::One],
    ) {
        rows::<T, N, MOST, SINE>(c, size, half);
    }
    #[cfg(target_arch = "x86_64")]
    #[target_feature(enable = "avx2")]
    #[inline(never)]
    fn down_avx2<T: Eight, S: Sample, const N: usize, const MOST: usize, const SINE: bool>(
        half: &[T::One],
        rows: usize,
        to: &mut To<S>,
    ) {
        columns::<T, S, N, MOST, SINE>(half, rows, to);
    }
    #[cfg(target_arch = "x86_64")]
    let wide = super::super::kit::Avx2::there().is_some();
    macro_rules! across {
        ($n:literal, $most:literal, $sine:literal) => {{
            #[cfg(target_arch = "x86_64")]
            if wide {
                // SAFETY: the processor has what the function is made for.
                unsafe { across_avx2::<T, $n, $most, $sine>(c, size, half) };
            } else {
                across::<T, $n, $most, $sine>(c, size, half);
            }
            #[cfg(not(target_arch = "x86_64"))]
            across::<T, $n, $most, $sine>(c, size, half);
        }};
    }
    macro_rules! down {
        ($n:literal, $most:literal, $sine:literal) => {{
            #[cfg(target_arch = "x86_64")]
            if wide {
                // SAFETY: as above.
                unsafe { down_avx2::<T, S, $n, $most, $sine>(half, size.1, to) };
            } else {
                down::<T, S, $n, $most, $sine>(half, size.1, to);
            }
            #[cfg(not(target_arch = "x86_64"))]
            down::<T, S, $n, $most, $sine>(half, size.1, to);
        }};
    }
    let few = (size.0 <= 8, size.1 <= 8);
    macro_rules! of {
        ($n:literal, $most:literal) => {{
            match (kind & 2, few.0) {
                (0, true) => across!($n, $most, false),
                (0, _) => across!($n, $n, false),
                _ => across!($n, $n, true),
            }
            match (kind & 1, few.1) {
                (0, true) => down!($n, $most, false),
                (0, _) => down!($n, $n, false),
                _ => down!($n, $n, true),
            }
        }};
    }
    match tx {
        0 => of!(4, 4),
        1 => of!(8, 8),
        2 => of!(16, 8),
        _ => {
            match few.0 {
                true => across!(32, 8, false),
                _ => across!(32, 32, false),
            }
            match few.1 {
                true => down!(32, 8, false),
                _ => down!(32, 32, false),
            }
        }
    }
}
/// The first coefficient alone adds the same everywhere.
fn flat<S: Sample>(tx: u8, v: i32, to: &mut To<S>) {
    let turned = |v: i64| (v * i64::from(cos(16)) + (1 << 13)) >> 14;
    let down = (u32::from(tx) + 4).min(6);
    let v = turned(turned(i64::from(v)));
    let v = ((v + (1 << down >> 1)) >> down).clamp(-32768, 32767) as i16;
    #[inline(always)]
    fn with<S: Sample, const N: usize>(more: I16x8, to: &mut To<S>) {
        for line in RowsMut::<S, N>::new(to.out, to.stride, N) {
            for eight in line.as_chunks_mut::<8>().0 {
                *eight = more.onto(eight, 0, to.top);
            }
        }
    }
    let more = I16x8::all(v);
    match tx {
        0 => {
            for line in RowsMut::<S, 4>::new(to.out, to.stride, 4) {
                *line = line.map(|one| S::of((one.get() + i32::from(v)).clamp(0, to.top)));
            }
        }
        1 => with::<S, 8>(more, to),
        2 => with::<S, 16>(more, to),
        _ => with::<S, 32>(more, to),
    }
}

/// The transform of pictures that lose nothing (8.7.1.10).
pub(super) fn add_exact<S: Sample>(list: &[u32], to: To<S>) {
    let pass = |c: [i32; 4], down: u32| {
        let [mut a, mut c, mut d, mut b] = c.map(|v| v >> down);
        a = a.wrapping_add(c);
        d = d.wrapping_sub(b);
        let e = a.wrapping_sub(d) >> 1;
        b = e.wrapping_sub(b);
        c = e.wrapping_sub(c);
        [a.wrapping_sub(b), b, c, d.wrapping_add(c)]
    };
    let mut rows = [[0; 4]; 4];
    for v in list {
        let at = *v as usize & 15;
        rows[at & 3][at >> 2] = *v as i32 >> 10;
    }
    let rows = rows.map(|row| pass(row, 2));
    for x in 0..4 {
        let column = pass(std::array::from_fn(|y| rows[y][x]), 0);
        for (line, more) in to.out.chunks_mut(to.stride).zip(column) {
            line[x] = S::of(line[x].get().wrapping_add(more).clamp(0, to.top));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The transforms as the standard tells them (8.7.1), step by step.
    struct Book(Vec<i64>);
    impl Book {
        fn b(&mut self, a: usize, b: usize, angle: i32, flip: bool) {
            let angle = angle.rem_euclid(128) as usize;
            let (c, s) = (i64::from(cos(angle)), i64::from(sin(angle)));
            let (x, y) = (self.0[a], self.0[b]);
            self.0[a] = (x * c - y * s + 8192) >> 14;
            self.0[b] = (x * s + y * c + 8192) >> 14;
            if flip {
                self.0.swap(a, b);
            }
        }
        fn h(&mut self, a: usize, b: usize, flip: bool) {
            let (a, b) = if flip { (b, a) } else { (a, b) };
            let (x, y) = (self.0[a], self.0[b]);
            (self.0[a], self.0[b]) = (x + y, x - y);
        }
        fn sb(&self, s: &mut [i64], a: usize, b: usize, angle: i32) {
            let angle = angle.rem_euclid(128) as usize;
            let (c, sine) = (i64::from(cos(angle)), i64::from(sin(angle)));
            (s[b], s[a]) = (
                self.0[a] * c - self.0[b] * sine,
                self.0[a] * sine + self.0[b] * c,
            );
        }
        fn sh(&mut self, s: &[i64], a: usize, b: usize) {
            self.0[a] = (s[a] + s[b] + 8192) >> 14;
            self.0[b] = (s[a] - s[b] + 8192) >> 14;
        }
        fn brev(bits: u32, v: usize) -> usize {
            (0..bits).map(|i| (v >> i & 1) << (bits - 1 - i)).sum()
        }
        fn cosine(&mut self, n: u32) {
            let (n0, n1, n2, n3) = (1 << n, 1 << (n - 1), 1 << (n - 2), (1 << n) >> 3);
            let long = n as usize;
            if n == 2 {
                self.b(0, 1, 16, true);
            } else {
                self.cosine(n - 1);
            }
            for i in 0..n2 {
                self.b(n1 + i, n0 - 1 - i, 32 - Self::brev(5, n1 + i) as i32, false);
            }
            if n >= 3 {
                for (i, j) in (0..n3).flat_map(|i| [(i, 0), (i, 1)]) {
                    self.h(n1 + 4 * i + 2 * j, n1 + 1 + 4 * i + 2 * j, j == 1);
                }
            }
            if n == 5 {
                for (i, j) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let angle = 28 - 16 * i as i32 + 56 * j as i32;
                    let (a, b) = (
                        n0 - long + 3 - n2 * j - 4 * i,
                        n1 + long - 4 + n2 * j + 4 * i,
                    );
                    self.b(a, b, angle, true);
                }
                for (i, j) in (0..2).flat_map(|i| (0..4).map(move |j| (i, j))) {
                    self.h(n1 + n3 * j + i, n1 + n2 - 5 + n3 * j - i, j & 1 == 1);
                }
            }
            if n >= 4 {
                for (i, j) in (0..=usize::from(n == 5)).flat_map(|i| [(i, 0), (i, 1)]) {
                    let (a, b) = (n0 - long + 2 - i - n2 * j, n1 + long - 3 + i + n2 * j);
                    self.b(a, b, 24 + 48 * j as i32, true);
                }
                for (i, j) in (0..2 * long - 6).flat_map(|i| [(i, 0), (i, 1)]) {
                    self.h(n1 + n2 * j + i, n1 + n2 - 1 + n2 * j - i, j == 1);
                }
            }
            if n >= 3 {
                for i in 0..n3 {
                    self.b(n0 - n3 - 1 - i, n1 + n3 + i, 16, true);
                }
            }
            for i in 0..n1 {
                self.h(i, n0 - 1 - i, false);
            }
        }
        fn sine(&mut self, n: u32) {
            let old = self.0.clone();
            if n == 2 {
                let [a, b, c, d] = [old[0], old[1], old[2], old[3]];
                let x0 = 5283 * a + 15212 * c + 9929 * d;
                let x1 = 9929 * a - 5283 * c - 15212 * d;
                let (x2, x3) = (13377 * (a - c + d), 13377 * b);
                let made = [x0 + x3, x1 + x3, x2, x0 + x1 - x3];
                self.0 = made.map(|v| (v + 8192) >> 14).to_vec();
                return;
            }
            let (n0, n1) = (1usize << n, 1usize << (n - 1));
            for i in 0..n1 {
                (self.0[2 * i], self.0[2 * i + 1]) = (old[n0 - 1 - 2 * i], old[2 * i]);
            }
            let mut s = vec![0; n0];
            if n == 3 {
                (0..4).for_each(|i| self.sb(&mut s, 2 * i, 1 + 2 * i, 30 - 8 * i as i32));
                (0..4).for_each(|i| self.sh(&s, i, 4 + i));
                (0..2).for_each(|i| self.sb(&mut s, 4 + 3 * i, 5 + i, 24 - 16 * i as i32));
                (0..2).for_each(|i| self.sh(&s, 4 + i, 6 + i));
                (0..2).for_each(|i| self.h(i, 2 + i, false));
                (0..2).for_each(|i| self.b(2 + 4 * i, 3 + 4 * i, 16, true));
            } else {
                (0..8).for_each(|i| self.sb(&mut s, 2 * i, 1 + 2 * i, 31 - 4 * i as i32));
                (0..8).for_each(|i| self.sh(&s, i, 8 + i));
                (0..4).for_each(|i| self.sb(&mut s, 8 + 2 * i, 9 + 2 * i, 28 - 16 * i as i32));
                (0..4).for_each(|i| self.sh(&s, 8 + i, 12 + i));
                (0..4).for_each(|i| self.h(i, 4 + i, false));
                for (i, j) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let (a, b) = (4 + 8 * i + 3 * j, 5 + 8 * i + j);
                    self.sb(&mut s, a, b, 24 - 16 * j as i32);
                }
                for (i, j) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    self.sh(&s, 4 + 8 * j + i, 6 + 8 * j + i);
                }
                for (i, j) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    self.h(8 * j + i, 2 + 8 * j + i, false);
                }
                for (i, j) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    let angle = 48 + 64 * (i ^ j) as i32;
                    self.b(2 + 4 * j + 8 * i, 3 + 4 * j + 8 * i, angle, false);
                }
            }
            let old = self.0.clone();
            for (i, v) in self.0.iter_mut().enumerate() {
                let bit = |k: u32| i >> k & 1;
                *v = old[if n == 3 {
                    4 * (bit(0) ^ bit(1)) + 2 * (bit(1) ^ bit(2)) + bit(2)
                } else {
                    8 * (bit(0) ^ bit(1)) + 4 * (bit(1) ^ bit(2)) + 2 * (bit(2) ^ bit(3)) + bit(3)
                }];
            }
            let minus: &[usize] = if n == 3 {
                &[1, 3, 5, 7]
            } else {
                &[1, 3, 13, 15]
            };
            minus.iter().for_each(|i| self.0[*i] = -self.0[*i]);
        }
        fn one(line: Vec<i64>, sine: bool) -> Vec<i64> {
            let n = line.len().ilog2();
            let mut book = Self(line);
            if sine {
                book.sine(n);
            } else {
                let old = book.0.clone();
                for (i, v) in book.0.iter_mut().enumerate() {
                    *v = old[Self::brev(n, i)];
                }
                book.cosine(n);
            }
            book.0
        }
        /// What a block adds.
        fn block(n: usize, kind: u8, c: &[i64]) -> Vec<i64> {
            let rows: Vec<i64> = c
                .chunks(n)
                .flat_map(|row| Self::one(row.to_vec(), kind & 2 != 0))
                .collect();
            let mut out = vec![0; n * n];
            let down = (n.ilog2() + 2).min(6);
            for x in 0..n {
                let column = (0..n).map(|y| rows[y * n + x]).collect();
                for (y, v) in Self::one(column, kind & 1 != 0).into_iter().enumerate() {
                    out[y * n + x] = (v + (1 << down >> 1)) >> down;
                }
            }
            out
        }
    }

    /// Blocks of every size and kind, with few coefficients and with many, small and large.
    fn check<S: Sample>(top: i32) {
        let mut rng = Rng(21);
        let mut work = Work::default();
        for round in 0..1200 {
            let tx = (round % 4) as u8;
            let kind = if tx == 3 { 0 } else { (round / 4 % 4) as u8 };
            let n = 4usize << tx;
            // Where they may be, and how many and how large they are.
            let side = [1, 2, n / 2, n][rng.below(4)];
            let many = [1, 3, side * side / 2 + 1, side * side][rng.below(4)];
            let most = ((top as usize + 1) * n) >> rng.below(8);
            let room = 32_000 / many.max(1);
            let mut c = vec![0i64; n * n];
            for _ in 0..many {
                let at = rng.below(side) * n + rng.below(side);
                let most = if S::SMALL { most.min(room) } else { most };
                c[at] = rng.below(2 * most + 1) as i64 - most as i64;
            }
            let some = c.iter().enumerate().filter(|(_, v)| **v != 0);
            let some: Vec<_> = some.map(|(at, v)| (at % n, at / n, *v as i32)).collect();
            let list: Vec<u32> = some
                .iter()
                .map(|(x, y, v)| (*v as u32) << 10 | (x * n + y) as u32)
                .collect();
            let last = |of: fn(&(usize, usize, i32)) -> usize| {
                let last = some.iter().map(of).max().unwrap_or(0);
                (last >> usize::from(tx == 3)) as u8
            };
            let stride = n + 9;
            let first: Vec<S> = (0..stride * n)
                .map(|_| S::of(rng.below(top as usize + 1) as i32))
                .collect();
            let mut out = first.clone();
            let to = To {
                out: &mut out,
                stride,
                top,
            };
            if list.is_empty() {
                continue;
            }
            let residue = Residue {
                list: &list,
                kind,
                reach: last(|v| v.0) | last(|v| v.1) << 4,
            };
            add(&mut work, tx, residue, to);
            let more = Book::block(n, kind, &c);
            for (i, (made, first)) in out.iter().zip(&first).enumerate() {
                let (y, x) = (i / stride, i % stride);
                let more = if x < n { more[y * n + x] } else { 0 };
                let right = (i64::from(first.get()) + more).clamp(0, i64::from(top));
                assert_eq!(
                    i64::from(made.get()),
                    right,
                    "{n} kind {kind}, {many} in {side}, at {x}, {y}"
                );
            }
            assert!(work.c.iter().all(|v| *v == 0));
            assert!(work.deep[0].iter().all(|v| *v == 0));
        }
    }
    #[test]
    fn transforms_are_those_of_the_book() {
        check::<u8>(255);
        check::<u16>(1023);
        check::<u16>(4095);
    }

    /// The exact transform gives back what its opposite made of a picture.
    #[test]
    fn nothing_is_lost() {
        let there = |[p, q, r, s]: [i32; 4]| {
            let (a, d) = (p + q, s - r);
            let e = (a - d) >> 1;
            let (b, c) = (e - q, e - r);
            [a - c, c, d + b, b]
        };
        let mut rng = Rng(4);
        for _ in 0..500 {
            let more: [[i32; 4]; 4] = [0; 4].map(|_| [0; 4].map(|_| rng.below(201) as i32 - 100));
            let mut c = more;
            for x in 0..4 {
                let column = there(std::array::from_fn(|y| c[y][x]));
                (0..4).for_each(|y| c[y][x] = column[y]);
            }
            let c = c.map(there);
            let list: Vec<u32> = (0..16)
                .map(|at| ((c[at % 4][at / 4] * 4) << 10) as u32 | at as u32)
                .filter(|v| v >> 10 != 0)
                .collect();
            let mut out = [100u8; 16];
            let to = To {
                out: &mut out,
                stride: 4,
                top: 255,
            };
            add_exact(&list, to);
            let right: Vec<u8> = more.iter().flatten().map(|v| (100 + v) as u8).collect();
            assert_eq!(out[..], right[..]);
        }
    }
}
