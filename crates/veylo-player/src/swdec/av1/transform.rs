//! From coefficients to what they add to a picture (section 7.13): turns, sums and differences of two
//! numbers at a time, over eight rows or columns at once.

use super::super::bands::Sample;
use super::super::kit::widest;
use super::super::lanes::{for_each_of, turned, I16x8, I32x4, Pair};
use super::super::rows::RowsMut;
use super::sizes::{TX_HIGH, TX_WIDE};

/// `4096 * cos(angle * pi / 128)`.
const fn cos(angle: usize) -> i16 {
    const COS: [i16; 65] = [
        4096, 4095, 4091, 4085, 4076, 4065, 4052, 4036, 4017, 3996, 3973, 3948, 3920, 3889, 3857,
        3822, 3784, 3745, 3703, 3659, 3612, 3564, 3513, 3461, 3406, 3349, 3290, 3229, 3166, 3102,
        3035, 2967, 2896, 2824, 2751, 2675, 2598, 2520, 2440, 2359, 2276, 2191, 2106, 2019, 1931,
        1842, 1751, 1660, 1567, 1474, 1380, 1285, 1189, 1092, 995, 897, 799, 700, 601, 501, 401,
        301, 201, 101, 0,
    ];
    match angle % 256 {
        a if a <= 64 => COS[a],
        a if a <= 128 => -COS[128 - a],
        a if a <= 192 => -COS[a - 128],
        a => COS[256 - a],
    }
}
const fn sin(angle: usize) -> i16 {
    cos(angle + 192)
}
/// Half of the square root of two, and what transforms of 4 and of 16 places multiply with that leave
/// numbers as they are, in parts of 4096.
const HALF: i16 = 2896;
const AS_IS_4: i16 = 5793;
const AS_IS_16: i16 = 11586;

/// Eight numbers on their way through a transform. What does not fit is the nearest number that does.
trait Eight: Copy {
    /// Whether transforms with few numbers have ways of their own. (Those whose numbers need more than
    /// 16 bits are rare, and each way of theirs takes as much room as all others together.)
    const SHORT: bool;
    /// One of them.
    type One: Copy + Default;
    /// Sums of products, before they are rounded.
    type Sums: Copy;
    fn of(v: &[Self::One; 8]) -> Self;
    fn plus(self, other: Self) -> Self;
    fn less(self, other: Self) -> Self;
    /// `self` times the first and `other` times the second.
    fn times(self, other: Self, by: [i16; 2]) -> Self::Sums;
    fn add(one: Self::Sums, two: Self::Sums) -> Self::Sums;
    /// Divided by 4096 and rounded.
    fn settle(sums: Self::Sums) -> Self;
    /// Times a number, divided by 4096 and rounded, then divided by `2^down` and rounded again.
    fn scaled(self, by: i16, down: u32) -> Self;
    /// Divided by `2^down` and rounded.
    fn rounded(self, down: u32) -> Self;
    /// Rows for columns.
    fn turned(rows: [Self; 8]) -> [Self; 8];
}
/// As long as 16 bits hold all there is on the way: always with 8 bits, and nearly always with more.
impl Eight for I16x8 {
    const SHORT: bool = true;
    type One = i16;
    type Sums = [I32x4; 2];
    #[inline(always)]
    fn of(v: &[i16; 8]) -> Self {
        Self::of(*v)
    }
    #[inline(always)]
    fn plus(self, other: Self) -> Self {
        self.add_most(other)
    }
    #[inline(always)]
    fn less(self, other: Self) -> Self {
        self.sub_most(other)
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
    fn settle(sums: [I32x4; 2]) -> Self {
        sums[0].narrow_rounded::<12>(sums[1])
    }
    #[inline(always)]
    fn scaled(self, by: i16, down: u32) -> Self {
        let sums = self.products(self, Pair::of([by, 0]));
        if down == 0 {
            return Self::settle(sums);
        }
        // (Rounded twice, as if one after the other.)
        let [one, two] = sums.map(|sum| {
            let sum = sum.add(I32x4::all(1 << 11)).down(12);
            sum.add(I32x4::all(1 << down >> 1)).down(down)
        });
        one.narrow(two)
    }
    #[inline(always)]
    fn rounded(self, down: u32) -> Self {
        self.rounded_up(down)
    }
    #[inline(always)]
    fn turned(rows: [Self; 8]) -> [Self; 8] {
        turned(rows)
    }
}
/// The rest: of `BITS` bits.
#[derive(Clone, Copy)]
struct Deep<const BITS: u32>([i32; 8]);
impl<const BITS: u32> Deep<BITS> {
    #[inline(always)]
    fn each<T>(self, other: Self, of: impl Fn(i32, i32) -> T) -> [T; 8] {
        std::array::from_fn(|i| of(self.0[i], other.0[i]))
    }
    #[inline(always)]
    fn fit(v: i32) -> i32 {
        let most = 1 << (BITS - 1);
        v.clamp(-most, most - 1)
    }
}
impl<const BITS: u32> Eight for Deep<BITS> {
    const SHORT: bool = false;
    type One = i32;
    type Sums = [i64; 8];
    #[inline(always)]
    fn of(v: &[i32; 8]) -> Self {
        Self(*v)
    }
    #[inline(always)]
    fn plus(self, other: Self) -> Self {
        Self(self.each(other, |a, b| Self::fit(a + b)))
    }
    #[inline(always)]
    fn less(self, other: Self) -> Self {
        Self(self.each(other, |a, b| Self::fit(a - b)))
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
    fn settle(sums: [i64; 8]) -> Self {
        Self(sums.map(|sum| Self::fit(((sum + (1 << 11)) >> 12) as i32)))
    }
    #[inline(always)]
    fn scaled(self, by: i16, down: u32) -> Self {
        // (Of more bits than these: it is not cut before it is divided.)
        Self(self.0.map(|v| {
            let v = (i64::from(v) * i64::from(by) + (1 << 11)) >> 12;
            Self::fit(((v + (1 << down >> 1)) >> down) as i32)
        }))
    }
    #[inline(always)]
    fn rounded(self, down: u32) -> Self {
        Self(self.0.map(|v| (v + (1 << down >> 1)) >> down))
    }
    #[inline(always)]
    fn turned(rows: [Self; 8]) -> [Self; 8] {
        std::array::from_fn(|y| Self(std::array::from_fn(|x| rows[x].0[y])))
    }
}
/// How the numbers are kept between rows and columns: with 16 bits, or, for pictures of 12, with 18.
trait Between: Copy + Default {
    type Down: Eight<One = Self>;
    fn of_small(v: I16x8) -> [Self; 8];
    fn of_deep<const BITS: u32>(v: Deep<BITS>) -> [Self; 8];
    /// Added to samples of up to `top`.
    fn onto<S: Sample>(more: Self::Down, line: &[S; 8], top: i32) -> [S; 8];
}
impl Between for i16 {
    type Down = I16x8;
    #[inline(always)]
    fn of_small(v: I16x8) -> [i16; 8] {
        v.get()
    }
    #[inline(always)]
    fn of_deep<const BITS: u32>(v: Deep<BITS>) -> [i16; 8] {
        v.0.map(|v| v.clamp(-32768, 32767) as i16)
    }
    #[inline(always)]
    fn onto<S: Sample>(more: I16x8, line: &[S; 8], top: i32) -> [S; 8] {
        // (What this rounds differently next to the largest number is cut off at the top anyway.)
        let sum = S::lanes(line).add_most(more.rounded(4));
        if S::SMALL {
            return S::of_lanes(sum);
        }
        S::of_lanes(sum.within(I16x8::all(0), I16x8::all(top as i16)))
    }
}
impl Between for i32 {
    type Down = Deep<18>;
    #[inline(always)]
    fn of_small(v: I16x8) -> [i32; 8] {
        v.get().map(i32::from)
    }
    #[inline(always)]
    fn of_deep<const BITS: u32>(v: Deep<BITS>) -> [i32; 8] {
        v.0.map(Deep::<18>::fit)
    }
    #[inline(always)]
    fn onto<S: Sample>(more: Deep<18>, line: &[S; 8], top: i32) -> [S; 8] {
        let more = more.rounded(4).0;
        std::array::from_fn(|i| S::of((line[i].get() + more[i]).clamp(0, top)))
    }
}
/// What goes through the rows, for either way to keep them.
trait Across: Eight {
    fn keep<H: Between>(self) -> [H; 8];
}
impl Across for I16x8 {
    #[inline(always)]
    fn keep<H: Between>(self) -> [H; 8] {
        H::of_small(self)
    }
}
impl<const BITS: u32> Across for Deep<BITS> {
    #[inline(always)]
    fn keep<H: Between>(self) -> [H; 8] {
        H::of_deep(self)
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
/// One step after the other, each written out, for the compiler to see all places.
macro_rules! steps {
    ($t:ident; $($step:ident: $(($($at:expr),+))+;)+) => {
        $($($step(&mut $t, $($at),+);)+)+
    };
}

// The cosine transforms (7.13.2.3): each is the next smaller one of its even places, with what the odd
// ones make added to its first half, and taken from it, back to front, for the second.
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
fn evens<T: Copy, const N: usize, const HALF: usize>(x: [T; N]) -> [T; HALF] {
    std::array::from_fn(|i| x[2 * i])
}
#[inline(always)]
fn cosine_4<T: Eight>(x: [T; 4]) -> [T; 4] {
    let (mut even, mut t) = ([x[0], x[2]], [x[1], x[3]]);
    steps! { even; turn_over: (0, 1, 32); }
    steps! { t; turn: (0, 1, 48); }
    with_odd!(even, t, 4, 2)
}
#[inline(always)]
fn cosine_8<T: Eight>(x: [T; 8]) -> [T; 8] {
    let mut t = [x[1], x[5], x[3], x[7]];
    steps! { t;
        turn: (0, 3, 56) (1, 2, 24);
        both: (0, 1) (3, 2);
        turn_over: (2, 1, 32);
    }
    with_odd!(cosine_4(evens(x)), t, 8, 4)
}
#[inline(always)]
fn cosine_16<T: Eight>(x: [T; 16]) -> [T; 16] {
    let mut t = [x[1], x[9], x[5], x[13], x[3], x[11], x[7], x[15]];
    steps! { t;
        turn: (0, 7, 60) (1, 6, 28) (2, 5, 44) (3, 4, 12);
        both: (0, 1) (3, 2) (4, 5) (7, 6);
        turn_over: (6, 1, 48) (5, 2, 112);
        both: (0, 3) (1, 2) (7, 4) (6, 5);
        turn_over: (5, 2, 32) (4, 3, 32);
    }
    with_odd!(cosine_8(evens(x)), t, 16, 8)
}
#[inline(always)]
fn cosine_32<T: Eight>(x: [T; 32]) -> [T; 32] {
    let mut t = [
        x[1], x[17], x[9], x[25], x[5], x[21], x[13], x[29], x[3], x[19], x[11], x[27], x[7],
        x[23], x[15], x[31],
    ];
    steps! { t;
        turn: (0, 15, 62) (1, 14, 30) (2, 13, 46) (3, 12, 14);
        turn: (4, 11, 54) (5, 10, 22) (6, 9, 38) (7, 8, 6);
        both: (0, 1) (3, 2) (4, 5) (7, 6) (8, 9) (11, 10) (12, 13) (15, 14);
        turn_over: (14, 1, 56) (13, 2, 120) (10, 5, 24) (9, 6, 88);
        both: (0, 3) (1, 2) (7, 4) (6, 5) (8, 11) (9, 10) (15, 12) (14, 13);
        turn_over: (13, 2, 48) (12, 3, 48) (11, 4, 112) (10, 5, 112);
        both: (0, 7) (1, 6) (2, 5) (3, 4) (15, 8) (14, 9) (13, 10) (12, 11);
        turn_over: (11, 4, 32) (10, 5, 32) (9, 6, 32) (8, 7, 32);
    }
    with_odd!(cosine_16(evens(x)), t, 32, 16)
}
#[inline(always)]
fn cosine_64<T: Eight>(x: [T; 64]) -> [T; 64] {
    let mut t = [
        x[1], x[33], x[17], x[49], x[9], x[41], x[25], x[57], x[5], x[37], x[21], x[53], x[13],
        x[45], x[29], x[61], x[3], x[35], x[19], x[51], x[11], x[43], x[27], x[59], x[7], x[39],
        x[23], x[55], x[15], x[47], x[31], x[63],
    ];
    steps! { t;
        turn: (0, 31, 63) (1, 30, 31) (2, 29, 47) (3, 28, 15);
        turn: (4, 27, 55) (5, 26, 23) (6, 25, 39) (7, 24, 7);
        turn: (8, 23, 59) (9, 22, 27) (10, 21, 43) (11, 20, 11);
        turn: (12, 19, 51) (13, 18, 19) (14, 17, 35) (15, 16, 3);
        both: (0, 1) (3, 2) (4, 5) (7, 6) (8, 9) (11, 10) (12, 13) (15, 14);
        both: (16, 17) (19, 18) (20, 21) (23, 22) (24, 25) (27, 26) (28, 29) (31, 30);
        turn_over: (30, 1, 60) (29, 2, 124) (26, 5, 28) (25, 6, 92);
        turn_over: (22, 9, 44) (21, 10, 108) (18, 13, 12) (17, 14, 76);
        both: (0, 3) (1, 2) (7, 4) (6, 5) (8, 11) (9, 10) (15, 12) (14, 13);
        both: (16, 19) (17, 18) (23, 20) (22, 21) (24, 27) (25, 26) (31, 28) (30, 29);
        turn_over: (29, 2, 56) (28, 3, 56) (27, 4, 120) (26, 5, 120);
        turn_over: (21, 10, 24) (20, 11, 24) (19, 12, 88) (18, 13, 88);
        both: (0, 7) (1, 6) (2, 5) (3, 4) (15, 8) (14, 9) (13, 10) (12, 11);
        both: (16, 23) (17, 22) (18, 21) (19, 20) (31, 24) (30, 25) (29, 26) (28, 27);
        turn_over: (27, 4, 48) (26, 5, 48) (25, 6, 48) (24, 7, 48);
        turn_over: (23, 8, 112) (22, 9, 112) (21, 10, 112) (20, 11, 112);
        both: (0, 15) (1, 14) (2, 13) (3, 12) (4, 11) (5, 10) (6, 9) (7, 8);
        both: (31, 16) (30, 17) (29, 18) (28, 19) (27, 20) (26, 21) (25, 22) (24, 23);
        turn_over: (23, 8, 32) (22, 9, 32) (21, 10, 32) (20, 11, 32);
        turn_over: (19, 12, 32) (18, 13, 32) (17, 14, 32) (16, 15, 32);
    }
    with_odd!(cosine_32(evens(x)), t, 64, 32)
}

// The sine transforms (7.13.2.6 to 7.13.2.8).
#[inline(always)]
fn sine_4<T: Eight>(x: [T; 4]) -> [T; 4] {
    const A: i16 = 1321;
    const B: i16 = 2482;
    const C: i16 = 3344;
    const D: i16 = 3803;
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
fn sine_8<T: Eight>(x: [T; 8]) -> [T; 8] {
    let mut t = [x[7], x[0], x[5], x[2], x[3], x[4], x[1], x[6]];
    steps! { t;
        turn_over: (0, 1, 60) (2, 3, 44) (4, 5, 28) (6, 7, 12);
        both: (0, 4) (1, 5) (2, 6) (3, 7);
        turn_over: (4, 5, 48) (7, 6, 16);
        both: (0, 2) (4, 6) (1, 3) (5, 7);
        turn_over: (2, 3, 32) (6, 7, 32);
    }
    let [a, b, c, d, e, f, g, h] = t;
    let neg = |v: T| v.less(v).less(v);
    [a, neg(e), g, neg(c), d, neg(h), f, neg(b)]
}
#[inline(always)]
fn sine_16<T: Eight>(x: [T; 16]) -> [T; 16] {
    let mut t = [
        x[15], x[0], x[13], x[2], x[11], x[4], x[9], x[6], x[7], x[8], x[5], x[10], x[3], x[12],
        x[1], x[14],
    ];
    steps! { t;
        turn_over: (0, 1, 62) (2, 3, 54) (4, 5, 46) (6, 7, 38);
        turn_over: (8, 9, 30) (10, 11, 22) (12, 13, 14) (14, 15, 6);
        both: (0, 8) (1, 9) (2, 10) (3, 11) (4, 12) (5, 13) (6, 14) (7, 15);
        turn_over: (8, 9, 56) (13, 12, 8) (10, 11, 24) (15, 14, 40);
        both: (0, 4) (1, 5) (2, 6) (3, 7) (8, 12) (9, 13) (10, 14) (11, 15);
        turn_over: (4, 5, 48) (7, 6, 16) (12, 13, 48) (15, 14, 16);
        both: (0, 2) (1, 3) (4, 6) (5, 7) (8, 10) (9, 11) (12, 14) (13, 15);
        turn_over: (2, 3, 32) (6, 7, 32) (10, 11, 32) (14, 15, 32);
    }
    let neg = |i: usize| t[i].less(t[i]).less(t[i]);
    [
        t[0],
        neg(8),
        t[12],
        neg(4),
        t[6],
        neg(14),
        t[10],
        neg(2),
        t[3],
        neg(11),
        t[15],
        neg(7),
        t[5],
        neg(13),
        t[9],
        neg(1),
    ]
}

/// The ways of one dimension: cosine, sine, and as it is.
const COSINE: u8 = 0;
const SINE: u8 = 1;
const PLAIN: u8 = 2;
/// One dimension of `N` places, divided by `2^down` and rounded.
#[inline(always)]
fn dimension<T: Eight, const N: usize, const WAY: u8>(x: [T; N], down: u32) -> [T; N] {
    macro_rules! by {
        ($n:literal: $way:ident) => {{
            let mut own = [x[0]; $n];
            own[..N].copy_from_slice(&x);
            let made = $way(own);
            for_each_of!(N, x[0], |i| made[i].rounded(down))
        }};
    }
    match (N, WAY) {
        // (Times 1.4, 2, 2.8 and 4.)
        (4, PLAIN) => for_each_of!(N, x[0], |i| x[i].scaled(AS_IS_4, down)),
        (8, PLAIN) if down == 0 => for_each_of!(N, x[0], |i| x[i].plus(x[i])),
        (8, PLAIN) => for_each_of!(N, x[0], |i| x[i].rounded(down - 1)),
        (16, PLAIN) => for_each_of!(N, x[0], |i| x[i].scaled(AS_IS_16, down)),
        (_, PLAIN) => for_each_of!(N, x[0], |i| match down {
            0 => x[i].plus(x[i]).plus(x[i].plus(x[i])),
            1 => x[i].plus(x[i]),
            _ => x[i].rounded(down - 2),
        }),
        (4, SINE) => by!(4: sine_4),
        (8, SINE) => by!(8: sine_8),
        (16, SINE) => by!(16: sine_16),
        (4, _) => by!(4: cosine_4),
        (8, _) => by!(8: cosine_8),
        (16, _) => by!(16: cosine_16),
        (32, _) => by!(32: cosine_32),
        _ => by!(64: cosine_64),
    }
}

/// What is asked of the rows of a transform: how many columns and rows have something, how far apart
/// the columns lie, and how much is taken off at the end.
#[derive(Clone, Copy)]
struct Rows {
    columns: usize,
    rows: usize,
    stride: usize,
    down: u32,
    /// One side is twice as long as the other.
    oblong: bool,
    /// The last one comes first.
    flipped: bool,
}
/// The numbers of eight rows or columns, `stride` apart: from `there` on there are none. `MOST`: nor
/// from there on, which is known beforehand: so the compiler leaves out what they would have made. (Of
/// fewer than all of them `MOST` are always read: zeros, where there are none.)
#[inline(always)]
fn load<T: Eight, const N: usize, const MOST: usize>(
    from: &[T::One],
    stride: usize,
    at: usize,
    there: usize,
) -> [T; N] {
    let none = T::of(&[T::One::default(); 8]);
    let one = |i: usize| -> T {
        if MOST == N && i >= there {
            return none;
        }
        let line = &from[i * stride..];
        if stride == 4 {
            let mut four = [T::One::default(); 8];
            four[..4].copy_from_slice(&line[..4]);
            return T::of(&four);
        }
        T::of(line[at..].first_chunk().expect("eight of them"))
    };
    let mut out = [none; N];
    if N == 4 {
        for (i, out) in out.iter_mut().enumerate() {
            *out = one(i);
        }
    }
    // (Eight by eight: such short loops are written out, and only then is it known what is nothing.)
    for (e, out) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
        let at = e * 8;
        if at < MOST {
            *out = [
                one(at),
                one(at + 1),
                one(at + 2),
                one(at + 3),
                one(at + 4),
                one(at + 5),
                one(at + 6),
                one(at + 7),
            ];
        }
    }
    out
}
/// The rows of a block, whose columns `c` has one after the other, of which only the first `MOST` have
/// something. What comes out stands row by row.
#[inline(always)]
fn rows<T: Across, H: Between, const N: usize, const MOST: usize, const WAY: u8>(
    c: &[T::One],
    of: Rows,
    out: &mut [H],
) {
    let none = T::of(&[T::One::default(); 8]);
    // (Four rows are read with four that are nobody's.)
    for y in (0..of.rows).step_by(8) {
        let mut x = load::<T, N, MOST>(c, of.stride, y, of.columns);
        if of.oblong {
            for x in &mut x[..MOST] {
                *x = x.scaled(HALF, 0);
            }
        }
        let mut made = dimension::<T, N, WAY>(x, of.down);
        if of.flipped {
            made.reverse();
        }
        if N == 4 {
            let turned = T::turned([made[0], made[1], made[2], made[3], none, none, none, none]);
            for (out, line) in out[y * 4..].chunks_exact_mut(4).zip(turned) {
                out.copy_from_slice(&line.keep::<H>()[..4]);
            }
            continue;
        }
        let out = &mut out[y * N..(y + 8) * N];
        for (i, tile) in made.as_chunks::<8>().0.iter().enumerate() {
            for (out, line) in out.chunks_exact_mut(N).zip(T::turned(*tile)) {
                if let Some(out) = out.as_chunks_mut::<8>().0.get_mut(i) {
                    *out = line.keep();
                }
            }
        }
    }
}
/// And its columns, `wide` of them, of whose `N` numbers the first `rows` are not zero, onto the
/// picture.
#[inline(always)]
fn columns<H: Between, S: Sample, const N: usize, const MOST: usize, const WAY: u8>(
    half: &[H],
    (wide, rows): (usize, usize),
    flipped: bool,
    to: &mut To<S>,
) {
    for from in (0..wide).step_by(8) {
        let x = load::<H::Down, N, MOST>(half, wide, from, rows);
        let mut made = dimension::<H::Down, N, WAY>(x, 0);
        if flipped {
            made.reverse();
        }
        if wide == 4 {
            for (line, more) in RowsMut::<S, 4>::new(to.out, to.stride, N).zip(made) {
                let mut eight = [S::default(); 8];
                eight[..4].copy_from_slice(line);
                line.copy_from_slice(&H::onto(more, &eight, to.top)[..4]);
            }
            return;
        }
        for (line, more) in RowsMut::<S, 8>::new(&mut to.out[from..], to.stride, N).zip(made) {
            *line = H::onto(more, line, to.top);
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
    half: [i16; 2048],
    /// The same for numbers that 16 bits do not hold.
    deep: [i32; 1024],
    deep_half: [i32; 2048],
}
impl Default for Work {
    fn default() -> Self {
        Self {
            c: [0; 1024],
            half: [0; 2048],
            deep: [0; 1024],
            deep_half: [0; 2048],
        }
    }
}

/// Adds a transform to the picture. `list`: its coefficients, each with its place in the lower ten
/// bits; `last`: the last column and row that have one.
pub(super) fn add<S: Sample>(
    work: &mut Work,
    (tx, kind): (u8, u8),
    list: &[u32],
    last: [u8; 2],
    depth: u32,
    mut to: To<S>,
) {
    let place = |v: u32| v as usize & 1023;
    if let ([one], 0) = (list, kind) {
        if place(*one) == 0 {
            return flat(tx, *one as i32 >> 10, depth, &mut to);
        }
    }
    let mut all = 0;
    for v in list {
        let one = *v as i32 >> 10;
        work.c[place(*v)] = one as i16;
        all += if S::SMALL { 0 } else { one.unsigned_abs() };
    }
    let Work {
        c,
        half,
        deep,
        deep_half,
    } = work;
    // (What is on the way is never larger than all of them together, but for what rounding adds, and
    // for the kinds that leave numbers as they are: these make them up to four times as large, which
    // matters where columns may have more than 16 bits.)
    if all <= if depth > 10 { 8_000 } else { 32_000 } {
        both_ways::<I16x8, i16, S>(tx, kind, c, half, last, &mut to);
    } else {
        list.iter().for_each(|v| deep[place(*v)] = *v as i32 >> 10);
        if depth > 10 {
            both_ways::<Deep<20>, i32, S>(tx, kind, deep, deep_half, last, &mut to);
        } else {
            both_ways::<Deep<18>, i16, S>(tx, kind, deep, half, last, &mut to);
        }
        list.iter().for_each(|v| deep[place(*v)] = 0);
    }
    list.iter().for_each(|v| c[place(*v)] = 0);
}
/// By how much rows are divided, as a power of two (`Transform_Row_Shift`).
const ROW_DOWN: [u8; 19] = [0, 1, 2, 2, 2, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2];
/// For each kind the ways of its columns and of its rows, and that these are the other way round.
const WAYS: [([u8; 2], [bool; 2]); 16] = {
    const NOT: [bool; 2] = [false; 2];
    [
        ([COSINE, COSINE], NOT),
        ([SINE, COSINE], NOT),
        ([COSINE, SINE], NOT),
        ([SINE, SINE], NOT),
        ([SINE, COSINE], [true, false]),
        ([COSINE, SINE], [false, true]),
        ([SINE, SINE], [true, true]),
        ([SINE, SINE], [false, true]),
        ([SINE, SINE], [true, false]),
        ([PLAIN, PLAIN], NOT),
        ([COSINE, PLAIN], NOT),
        ([PLAIN, COSINE], NOT),
        ([SINE, PLAIN], NOT),
        ([PLAIN, SINE], NOT),
        ([SINE, PLAIN], [true, false]),
        ([PLAIN, SINE], [false, true]),
    ]
};
#[inline(always)]
fn both_ways<T: Across, H: Between, S: Sample>(
    tx: u8,
    kind: u8,
    c: &[T::One],
    half: &mut [H],
    last: [u8; 2],
    to: &mut To<S>,
) {
    /// (Each by itself: together they would be one very large function.)
    #[inline(never)]
    fn across<T: Across, H: Between, const N: usize, const MOST: usize, const WAY: u8>(
        c: &[T::One],
        of: Rows,
        half: &mut [H],
    ) {
        widest(
            #[inline(always)]
            || rows::<T, H, N, MOST, WAY>(c, of, half),
        );
    }
    #[inline(never)]
    fn down<H: Between, S: Sample, const N: usize, const MOST: usize, const WAY: u8>(
        half: &[H],
        size: (usize, usize),
        flipped: bool,
        to: &mut To<S>,
    ) {
        widest(
            #[inline(always)]
            || columns::<H, S, N, MOST, WAY>(half, size, flipped, to),
        );
    }
    let t = usize::from(tx);
    let (wide, high) = (usize::from(TX_WIDE[t]) * 4, usize::from(TX_HIGH[t]) * 4);
    let ([column_way, row_way], [flip_down, flip_across]) = WAYS[usize::from(kind & 15)];
    let [columns, rows] = last.map(|last| usize::from(last) + 1);
    // (Whole eights of rows are made, or four where there are no more.)
    let rows = rows.next_multiple_of(8).min(high);
    let of = Rows {
        columns,
        rows,
        stride: high.min(32),
        down: u32::from(ROW_DOWN[t]),
        oblong: wide == 2 * high || high == 2 * wide,
        flipped: flip_across,
    };
    macro_rules! across {
        ($n:literal, $most:literal, $way:expr) => {
            across::<T, H, $n, $most, { $way }>(c, of, half)
        };
    }
    let short = T::SHORT;
    match (wide, row_way) {
        (4, COSINE) => across!(4, 4, COSINE),
        (4, SINE) => across!(4, 4, SINE),
        (4, _) => across!(4, 4, PLAIN),
        (8, COSINE) => across!(8, 8, COSINE),
        (8, SINE) => across!(8, 8, SINE),
        (8, _) => across!(8, 8, PLAIN),
        (16, COSINE) if short && columns <= 8 => across!(16, 8, COSINE),
        (16, COSINE) => across!(16, 16, COSINE),
        (16, SINE) => across!(16, 16, SINE),
        (16, _) => across!(16, 16, PLAIN),
        (32, PLAIN) => across!(32, 32, PLAIN),
        (32, _) if short && columns <= 8 => across!(32, 8, COSINE),
        (32, _) if short && columns <= 16 => across!(32, 16, COSINE),
        (32, _) => across!(32, 32, COSINE),
        _ if short && columns <= 8 => across!(64, 8, COSINE),
        _ if short && columns <= 16 => across!(64, 16, COSINE),
        _ => across!(64, 32, COSINE),
    }
    let short = H::Down::SHORT;
    if high == 64 && (rows == 24 || rows < 24 && !short) {
        // (32 of them are read.)
        half[rows * wide..32 * wide].fill(H::default());
    }
    let size = (wide, rows);
    macro_rules! down {
        ($n:literal, $most:literal, $way:expr) => {
            down::<H, S, $n, $most, { $way }>(half, size, flip_down, to)
        };
    }
    match (high, column_way) {
        (4, COSINE) => down!(4, 4, COSINE),
        (4, SINE) => down!(4, 4, SINE),
        (4, _) => down!(4, 4, PLAIN),
        (8, COSINE) => down!(8, 8, COSINE),
        (8, SINE) => down!(8, 8, SINE),
        (8, _) => down!(8, 8, PLAIN),
        (16, COSINE) if short && rows <= 8 => down!(16, 8, COSINE),
        (16, COSINE) => down!(16, 16, COSINE),
        (16, SINE) => down!(16, 16, SINE),
        (16, _) => down!(16, 16, PLAIN),
        (32, PLAIN) => down!(32, 32, PLAIN),
        (32, _) if short && rows <= 8 => down!(32, 8, COSINE),
        (32, _) if short && rows <= 16 => down!(32, 16, COSINE),
        (32, _) => down!(32, 32, COSINE),
        _ if short && rows <= 8 => down!(64, 8, COSINE),
        _ if short && rows <= 16 => down!(64, 16, COSINE),
        _ => down!(64, 32, COSINE),
    }
}
/// The first coefficient alone adds the same everywhere.
fn flat<S: Sample>(tx: u8, v: i32, depth: u32, to: &mut To<S>) {
    let t = usize::from(tx);
    let (wide, high) = (usize::from(TX_WIDE[t]) * 4, usize::from(TX_HIGH[t]) * 4);
    let halved = |v: i32| ((i64::from(v) * i64::from(HALF) + (1 << 11)) >> 12) as i32;
    let rounded = |v: i32, down: u32| (v + (1 << down >> 1)) >> down;
    let v = if wide == 2 * high || high == 2 * wide {
        halved(v)
    } else {
        v
    };
    let most = 1 << (depth.max(10) + 5);
    let v = rounded(halved(v), u32::from(ROW_DOWN[t])).clamp(-most, most - 1);
    let v = rounded(halved(v), 4);
    if wide == 4 {
        for line in RowsMut::<S, 4>::new(to.out, to.stride, high) {
            *line = line.map(|one| S::of((one.get() + v).clamp(0, to.top)));
        }
        return;
    }
    #[inline(always)]
    fn with<S: Sample, const N: usize>(v: i32, high: usize, to: &mut To<S>) {
        // (No sample moves further than from one end to the other.)
        let more = I16x8::all(v.clamp(-4096, 4096) as i16);
        let (none, top) = (I16x8::all(0), I16x8::all(to.top as i16));
        for line in RowsMut::<S, N>::new(to.out, to.stride, high) {
            for eight in line.as_chunks_mut::<8>().0 {
                let sum = S::lanes(eight).add(more);
                *eight = match S::SMALL {
                    true => S::of_lanes(sum),
                    false => S::of_lanes(sum.within(none, top)),
                };
            }
        }
    }
    match wide {
        8 => with::<S, 8>(v, high, to),
        16 => with::<S, 16>(v, high, to),
        32 => with::<S, 32>(v, high, to),
        _ => with::<S, 64>(v, high, to),
    }
}

/// The transform of pictures that lose nothing (7.13.2.10).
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
// (As the standard writes its loops.)
#[allow(clippy::needless_range_loop)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The transforms as the standard tells them (7.13.2), step by step; `1`: the range `H` cuts off at.
    struct Book(Vec<i64>, u32);
    impl Book {
        fn b(&mut self, a: usize, b: usize, angle: usize, flip: bool) {
            let (c, s) = (i64::from(cos(angle)), i64::from(sin(angle)));
            let (x, y) = (self.0[a], self.0[b]);
            self.0[a] = (x * c - y * s + 2048) >> 12;
            self.0[b] = (x * s + y * c + 2048) >> 12;
            if flip {
                self.0.swap(a, b);
            }
        }
        fn h(&mut self, a: usize, b: usize, flip: usize) {
            let (a, b) = if flip == 1 { (b, a) } else { (a, b) };
            let (x, y) = (self.0[a], self.0[b]);
            let most = 1 << (self.1 - 1);
            self.0[a] = (x + y).clamp(-most, most - 1);
            self.0[b] = (x - y).clamp(-most, most - 1);
        }
        fn brev(bits: u32, v: usize) -> usize {
            (0..bits).map(|i| (v >> i & 1) << (bits - 1 - i)).sum()
        }
        fn cosine(&mut self, n: u32) {
            let old = self.0.clone();
            for i in 0..1 << n {
                self.0[i] = old[Self::brev(n, i)];
            }
            let brev = Self::brev;
            let two = |a: usize, b: usize| (0..a).flat_map(move |i| (0..b).map(move |j| (i, j)));
            if n == 6 {
                (0..16).for_each(|i| self.b(32 + i, 63 - i, 63 - 4 * brev(4, i), false));
            }
            if n >= 5 {
                (0..8).for_each(|i| self.b(16 + i, 31 - i, 6 + (brev(3, 7 - i) << 3), false));
            }
            if n == 6 {
                (0..16).for_each(|i| self.h(32 + i * 2, 33 + i * 2, i & 1));
            }
            if n >= 4 {
                (0..4).for_each(|i| self.b(8 + i, 15 - i, 12 + (brev(2, 3 - i) << 4), false));
            }
            if n >= 5 {
                (0..8).for_each(|i| self.h(16 + 2 * i, 17 + 2 * i, i & 1));
            }
            if n == 6 {
                for (i, j) in two(4, 2) {
                    let angle = 60 - 16 * brev(2, i) + 64 * j;
                    self.b(62 - i * 4 - j, 33 + i * 4 + j, angle, true);
                }
            }
            if n >= 3 {
                (0..2).for_each(|i| self.b(4 + i, 7 - i, 56 - 32 * i, false));
            }
            if n >= 4 {
                (0..4).for_each(|i| self.h(8 + 2 * i, 9 + 2 * i, i & 1));
            }
            if n >= 5 {
                for (i, j) in two(2, 2) {
                    let angle = 24 + (j << 6) + ((1 - i) << 5);
                    self.b(30 - 4 * i - j, 17 + 4 * i + j, angle, true);
                }
            }
            if n == 6 {
                two(8, 2).for_each(|(i, j)| self.h(32 + i * 4 + j, 35 + i * 4 - j, i & 1));
            }
            (0..2).for_each(|i| self.b(2 * i, 2 * i + 1, 32 + 16 * i, i == 0));
            if n >= 3 {
                (0..2).for_each(|i| self.h(4 + 2 * i, 5 + 2 * i, i));
            }
            if n >= 4 {
                (0..2).for_each(|i| self.b(14 - i, 9 + i, 48 + 64 * i, true));
            }
            if n >= 5 {
                two(4, 2).for_each(|(i, j)| self.h(16 + 4 * i + j, 19 + 4 * i - j, i & 1));
            }
            if n == 6 {
                for (i, j) in two(2, 4) {
                    let angle = 56 - i * 32 + (j >> 1) * 64;
                    self.b(61 - i * 8 - j, 34 + i * 8 + j, angle, true);
                }
            }
            (0..2).for_each(|i| self.h(i, 3 - i, 0));
            if n >= 3 {
                self.b(6, 5, 32, true);
            }
            if n >= 4 {
                two(2, 2).for_each(|(i, j)| self.h(8 + 4 * i + j, 11 + 4 * i - j, i));
            }
            if n >= 5 {
                (0..4).for_each(|i| self.b(29 - i, 18 + i, 48 + (i >> 1) * 64, true));
            }
            if n == 6 {
                two(4, 4).for_each(|(i, j)| self.h(32 + 8 * i + j, 39 + 8 * i - j, i & 1));
            }
            if n >= 3 {
                (0..4).for_each(|i| self.h(i, 7 - i, 0));
            }
            if n >= 4 {
                (0..2).for_each(|i| self.b(13 - i, 10 + i, 32, true));
            }
            if n >= 5 {
                two(2, 4).for_each(|(i, j)| self.h(16 + i * 8 + j, 23 + i * 8 - j, i));
            }
            if n == 6 {
                let angle = |i: usize| if i < 4 { 48 } else { 112 };
                (0..8).for_each(|i| self.b(59 - i, 36 + i, angle(i), true));
            }
            if n >= 4 {
                (0..8).for_each(|i| self.h(i, 15 - i, 0));
            }
            if n >= 5 {
                (0..4).for_each(|i| self.b(27 - i, 20 + i, 32, true));
            }
            if n == 6 {
                (0..8).for_each(|i| {
                    self.h(32 + i, 47 - i, 0);
                    self.h(48 + i, 63 - i, 1);
                });
            }
            if n >= 5 {
                (0..16).for_each(|i| self.h(i, 31 - i, 0));
            }
            if n == 6 {
                (0..8).for_each(|i| self.b(55 - i, 40 + i, 32, true));
                (0..32).for_each(|i| self.h(i, 63 - i, 0));
            }
        }
        fn sine(&mut self, n: u32) {
            let old = self.0.clone();
            if n == 2 {
                let [a, b, c, d] = [old[0], old[1], old[2], old[3]];
                let mut s = [
                    1321 * a,
                    2482 * a,
                    3344 * b,
                    3803 * c,
                    1321 * c,
                    2482 * d,
                    3803 * d,
                ];
                s[0] += s[3];
                s[1] -= s[4];
                s[3] = s[2];
                s[2] = 3344 * (a - c + d);
                s[0] += s[5];
                s[1] -= s[6];
                let x = [s[0] + s[3], s[1] + s[3], s[2], s[0] + s[1] - s[3]];
                self.0 = x.map(|v| (v + 2048) >> 12).to_vec();
                return;
            }
            let all = 1usize << n;
            for i in 0..all {
                self.0[i] = old[if i & 1 == 1 { i - 1 } else { all - i - 1 }];
            }
            if n == 3 {
                (0..4).for_each(|i| self.b(2 * i, 2 * i + 1, 60 - 16 * i, true));
                (0..4).for_each(|i| self.h(i, 4 + i, 0));
                (0..2).for_each(|i| self.b(4 + 3 * i, 5 + i, 48 - 32 * i, true));
                for (i, j) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    self.h(4 * j + i, 2 + 4 * j + i, 0);
                }
                (0..2).for_each(|i| self.b(2 + 4 * i, 3 + 4 * i, 32, true));
            } else {
                (0..8).for_each(|i| self.b(2 * i, 2 * i + 1, 62 - 8 * i, true));
                (0..8).for_each(|i| self.h(i, 8 + i, 0));
                for i in 0..2 {
                    self.b(8 + 2 * i, 9 + 2 * i, 56 - 32 * i, true);
                    self.b(13 + 2 * i, 12 + 2 * i, 8 + 32 * i, true);
                }
                for (i, j) in (0..4).flat_map(|i| [(i, 0), (i, 1)]) {
                    self.h(8 * j + i, 4 + 8 * j + i, 0);
                }
                for (i, j) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                    self.b(4 + 8 * j + 3 * i, 5 + 8 * j + i, 48 - 32 * i, true);
                }
                for (i, j) in (0..2).flat_map(|i| (0..4).map(move |j| (i, j))) {
                    self.h(4 * j + i, 2 + 4 * j + i, 0);
                }
                (0..4).for_each(|i| self.b(2 + 4 * i, 3 + 4 * i, 32, true));
            }
            let old = self.0.clone();
            for i in 0..all {
                let bit = |k: usize| i >> k & 1;
                let (a, b, c, d) = (bit(3), bit(2) ^ bit(3), bit(1) ^ bit(2), bit(0) ^ bit(1));
                let from = (d << 3 | c << 2 | b << 1 | a) >> (4 - n);
                self.0[i] = if i & 1 == 1 { -old[from] } else { old[from] };
            }
        }
        fn plain(&mut self, n: u32) {
            for v in &mut self.0 {
                *v = match n {
                    2 => (*v * 5793 + 2048) >> 12,
                    3 => *v * 2,
                    4 => (*v * 11586 + 2048) >> 12,
                    _ => *v * 4,
                };
            }
        }
    }
    /// What a transform adds, row by row (7.13.3 and the flips of 7.12.3).
    fn book(tx: u8, kind: u8, list: &[u32], depth: u32) -> Vec<i64> {
        let t = usize::from(tx);
        let (w, h) = (usize::from(TX_WIDE[t]) * 4, usize::from(TX_HIGH[t]) * 4);
        let ([down, across], [flip_down, flip_across]) = WAYS[usize::from(kind)];
        let own = h.min(32);
        let mut c = vec![vec![0i64; w]; h];
        for v in list {
            let at = *v as usize & 1023;
            c[at % own][at / own] = i64::from(*v as i32 >> 10);
        }
        let way = |book: &mut Book, way: u8| {
            let n = book.0.len().ilog2();
            match way {
                COSINE => book.cosine(n),
                SINE => book.sine(n),
                _ => book.plain(n),
            }
        };
        let round = |v: i64, by: u32| (v + (1 << by >> 1)) >> by;
        let most = 1i64 << ((depth + 6).max(16) - 1);
        for row in &mut c {
            if w == 2 * h || h == 2 * w {
                row.iter_mut().for_each(|v| *v = round(*v * 2896, 12));
            }
            let mut book = Book(std::mem::take(row), depth + 8);
            way(&mut book, across);
            let cut = |v: i64| round(v, u32::from(ROW_DOWN[t])).clamp(-most, most - 1);
            *row = book.0.into_iter().map(cut).collect();
        }
        let mut out = vec![0; w * h];
        for x in 0..w {
            let mut book = Book((0..h).map(|y| c[y][x]).collect(), (depth + 6).max(16));
            way(&mut book, down);
            for (y, v) in book.0.into_iter().enumerate() {
                let at_x = if flip_across { w - 1 - x } else { x };
                let at_y = if flip_down { h - 1 - y } else { y };
                out[at_y * w + at_x] = round(v, 4);
            }
        }
        out
    }
    fn transforms<S: Sample>(depth: u32) {
        let mut rng = Rng(9);
        let mut work = Work::default();
        let top = (1 << depth) - 1;
        for round in 0..19 * 16 * 24 {
            let (tx, kind) = ((round % 19) as u8, (round / 19 % 16) as u8);
            let t = usize::from(tx);
            let (w, h) = (usize::from(TX_WIDE[t]) * 4, usize::from(TX_HIGH[t]) * 4);
            // (The largest have only the first kind, those of 32 and the one that leaves all as it is.)
            let most = w.max(h);
            if most == 64 && kind > 0 || most == 32 && !matches!(kind, 0 | 9) {
                continue;
            }
            let (own_w, own_h) = (w.min(32), h.min(32));
            let reach = [1 + rng.below(own_w), 1 + rng.below(own_h)];
            let many = [1, 3, 20, 400][rng.below(4)];
            let many = 1 + rng.below(many);
            let large = [4, 60, 700, 12000, 1 << (depth + 7)][rng.below(5)];
            // Real ones hold no more than the bits they are given: so do these, most of the time.
            let large = (large / many as i32).max(1);
            let mut all = vec![0i32; own_w * own_h];
            for _ in 0..many {
                let (x, y) = (rng.below(reach[0]), rng.below(reach[1]));
                all[x * own_h + y] = rng.below(2 * large as usize + 1) as i32 - large;
            }
            let list: Vec<u32> = (all.iter().enumerate())
                .filter(|(_, v)| **v != 0)
                .map(|(at, v)| (*v as u32) << 10 | at as u32)
                .collect();
            let places = || list.iter().map(|v| *v as usize & 1023);
            let last = [
                places().map(|at| at / own_h).max().unwrap_or(0) as u8,
                places().map(|at| at % own_h).max().unwrap_or(0) as u8,
            ];
            let right = book(tx, kind, &list, depth);
            let stride = w + 8;
            let before: Vec<S> = (0..stride * h)
                .map(|_| S::of(rng.below(1 << depth) as i32))
                .collect();
            let mut out = before.clone();
            let to = To {
                out: &mut out,
                stride,
                top,
            };
            add(&mut work, (tx, kind), &list, last, depth, to);
            for y in 0..h {
                for x in 0..w {
                    let sum = i64::from(before[y * stride + x].get()) + right[y * w + x];
                    let sum = sum.clamp(0, i64::from(top));
                    let own = i64::from(out[y * stride + x].get());
                    assert_eq!(
                        own, sum,
                        "size {tx} kind {kind} at {x}, {y}: {list:?} of {depth}"
                    );
                }
            }
        }
    }
    #[test]
    fn transforms_are_those_of_the_book() {
        transforms::<u8>(8);
        transforms::<u16>(10);
        transforms::<u16>(12);
    }
    #[test]
    fn exact_ones_lose_nothing() {
        // (The first coefficient is sixteen times the mean of all samples.)
        let mut out = [100u8; 16];
        let list = [(64u32) << 10];
        let to = To {
            out: &mut out,
            stride: 4,
            top: 255,
        };
        add_exact(&list, to);
        assert_eq!(out, [104; 16]);
    }
}
