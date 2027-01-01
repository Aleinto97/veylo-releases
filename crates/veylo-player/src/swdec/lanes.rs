//! Eight numbers of 16 bits worked on at once, or four of 32, by the processor's own instructions
//! where it has them (always on ARM and 64-bit x86) and one after the other elsewhere, which the
//! compiler makes of them what it can.
//!
//! It is for what the compiler does not find by itself: rows turned into columns, sums of products in
//! pairs, and choices without a branch. Everything else in the decoders is plain loops.

/// Eight numbers of 16 bits.
#[derive(Clone, Copy)]
pub(super) struct I16x8(imp::I16x8);
/// Four of 32.
#[derive(Clone, Copy)]
pub(super) struct I32x4(imp::I32x4);
/// Two numbers that two rows are multiplied with, as the processor wants them: made once for all the
/// rows of a block.
#[derive(Clone, Copy)]
pub(super) struct Pair(imp::Pair);
/// A number that bytes are multiplied with.
#[derive(Clone, Copy)]
pub(super) struct Times(imp::Times);
/// Eight weights of bytes that come to 128 together.
#[derive(Clone, Copy)]
pub(super) struct Taps(imp::Taps);
/// Sixteen bytes that are weighed several times, as the processor wants them for that.
#[derive(Clone, Copy)]
pub(super) struct Weighed(imp::Weighed);
/// What they are weighed with, one of some weights with a sign that come to 64 together.
#[derive(Clone, Copy)]
pub(super) struct Tap(imp::Tap);
/// Sixteen bytes.
#[derive(Clone, Copy)]
pub(super) struct U8x16(imp::U8x16);

/// So many of what is made for each place, written out. (What a closure does that is given to
/// `array::from_fn` or `map` becomes a function of its own where it takes many instructions: that costs
/// more than the work.)
macro_rules! for_each_of {
    ($many:expr, $none:expr, |$i:ident| $of:expr) => {{
        let mut out = [$none; $many];
        for ($i, out) in out.iter_mut().enumerate() {
            *out = $of;
        }
        out
    }};
}
pub(super) use for_each_of;

macro_rules! two {
    ($($(#[$doc:meta])* $name:ident),+ $(,)?) => {$(
        $(#[$doc])*
        #[inline(always)]
        pub fn $name(self, other: Self) -> Self {
            Self(imp::$name(self.0, other.0))
        }
    )+};
}
impl Pair {
    #[inline(always)]
    pub fn of(by: [i16; 2]) -> Self {
        Self(imp::pair(by))
    }
}
impl Times {
    #[inline(always)]
    pub fn of(by: u8) -> Self {
        Self(imp::times(by))
    }
}
impl Taps {
    /// (None of them is above 127.)
    #[inline(always)]
    pub fn of(by: &[i16; 8]) -> Self {
        Self(imp::taps(by))
    }
    /// Sums of eight bytes, each times its weight, divided by 128 and rounded: the nearest bytes. Of
    /// eight lines, one below the other.
    #[inline(always)]
    pub fn down(self, lines: &[Weighed; 8]) -> [u8; 16] {
        imp::tapped(lines.map(|line| line.0), self.0)
    }
    /// The same for the first eight places alone.
    #[inline(always)]
    pub fn down_half(self, lines: &[Weighed; 8]) -> [u8; 8] {
        imp::tapped_half(lines.map(|line| line.0), self.0)
    }
    /// And of eight bytes in a row, from each place on.
    #[inline(always)]
    pub fn along(self, line: &[u8; 24]) -> [u8; 16] {
        imp::tapped_along(line, self.0)
    }
    #[inline(always)]
    pub fn along_half(self, line: &[u8; 16]) -> [u8; 8] {
        imp::tapped_along_half(line, self.0)
    }
}
impl Weighed {
    #[inline(always)]
    pub fn of(v: [u8; 16]) -> Self {
        Self(imp::weighed(v))
    }
    /// From each of the first eight places on, eight bytes in a row, each times its own weight; less
    /// 128 for each byte. (Weights that come to 128, and no sums are farther from it than 16 bits.)
    #[inline(always)]
    pub fn own_sums(line: &[u8; 16], by: [&[i8; 8]; 8]) -> I16x8 {
        I16x8(imp::own_sums(line, by))
    }
    /// Sixteen in a row from each of the first eight places on.
    #[inline(always)]
    pub fn places(line: &[u8; 24]) -> [Self; 8] {
        imp::places(line).map(Self)
    }
    /// Eight, and whatever.
    #[inline(always)]
    pub fn places_half(line: &[u8; 16]) -> [Self; 8] {
        imp::places_half(line).map(Self)
    }
    /// Sums of `N` bytes, each times its weight, less 8192: so 16 bits hold them.
    #[inline(always)]
    pub fn sums<const N: usize>(from: [Self; N], by: &[Tap; N]) -> [I16x8; 2] {
        imp::sums(from.map(|v| v.0), by.map(|by| by.0)).map(I16x8)
    }
    /// The same for the first eight places alone.
    #[inline(always)]
    pub fn sums_half<const N: usize>(from: [Self; N], by: &[Tap; N]) -> I16x8 {
        I16x8(imp::sums_half(from.map(|v| v.0), by.map(|by| by.0)))
    }
}
impl Tap {
    #[inline(always)]
    pub fn of(by: i8) -> Self {
        Self(imp::tap(by))
    }
}
impl I16x8 {
    /// The same one eight times.
    #[inline(always)]
    pub fn all(v: i16) -> Self {
        Self(imp::all(v))
    }
    #[inline(always)]
    pub fn of(v: [i16; 8]) -> Self {
        Self(imp::of(v))
    }
    #[inline(always)]
    pub fn get(self) -> [i16; 8] {
        imp::get(self.0)
    }
    /// Of eight bytes.
    #[inline(always)]
    pub fn of_bytes(v: [u8; 8]) -> Self {
        Self(imp::of_bytes(v))
    }
    /// The nearest byte to each.
    #[inline(always)]
    pub fn bytes(self) -> [u8; 8] {
        imp::bytes(self.0)
    }
    two! {
        add,
        sub,
        /// What does not fit is the nearest number that does.
        add_most,
        sub_most,
        mul,
        min,
        max,
        /// The mean, rounded up, of numbers that are not below zero.
        mean,
        /// How much more the first is, nothing where it is less; of numbers that are not below zero.
        above,
        /// How far they are from each other. (Not farther than the largest number.)
        away,
        /// All ones where the first is not above the other, zeros elsewhere.
        not_above,
        /// All ones where the first is less than the other, zeros elsewhere.
        less,
        and,
        /// The lower halves mixed, one by one, and the upper ones.
        mix_low,
        mix_high,
        /// The same by pairs, and by fours.
        mix_low_2,
        mix_high_2,
        mix_low_4,
        mix_high_4,
    }
    #[inline(always)]
    pub fn abs(self) -> Self {
        Self(imp::abs(self.0))
    }
    #[inline(always)]
    pub fn neg(self) -> Self {
        Self::all(0).sub(self)
    }
    /// `2^N` times as much; what does not fit is lost at the top.
    #[inline(always)]
    pub fn up<const N: i32>(self) -> Self {
        Self(imp::up::<N>(self.0))
    }
    /// Divided by `2^N`, rounded down.
    #[inline(always)]
    pub fn down<const N: i32>(self) -> Self {
        Self(imp::down::<N>(self.0))
    }
    /// The same by a number that is not known beforehand.
    #[inline(always)]
    pub fn down_by(self, by: u32) -> Self {
        Self(imp::down_by(self.0, by))
    }
    /// The last `N` of this and the first of the other.
    #[inline(always)]
    pub fn slide<const N: i32>(self, other: Self) -> Self {
        Self(imp::slide::<N>(self.0, other.0))
    }
    /// The same of numbers without a sign.
    #[inline(always)]
    pub fn down_unsigned<const N: i32>(self) -> Self {
        Self(imp::down_unsigned::<N>(self.0))
    }
    /// Not below the first and not above the second.
    #[inline(always)]
    pub fn within(self, low: Self, high: Self) -> Self {
        self.max(low).min(high)
    }
    /// The first of every four in the place of all four.
    #[inline(always)]
    pub fn first_of_four(self) -> Self {
        Self(imp::first_of_four(self.0))
    }
    /// Every four of them the other way round.
    #[inline(always)]
    pub fn turned_in_four(self) -> Self {
        Self(imp::turned_in_four(self.0))
    }
    /// Whether any of them is not zero.
    #[inline(always)]
    pub fn any(self) -> bool {
        imp::any(self.0)
    }
    /// Where `self` is all ones the first, elsewhere the other.
    #[inline(always)]
    pub fn choose(self, one: Self, other: Self) -> Self {
        Self(imp::choose(self.0, one.0, other.0))
    }
    /// The products of the two with two numbers, summed up: of the lower halves, and of the upper.
    #[inline(always)]
    pub fn products(self, other: Self, by: Pair) -> [I32x4; 2] {
        imp::products(self.0, other.0, by.0).map(I32x4)
    }
    /// From each of the first eight places on, eight numbers in a row, each times its own weight.
    #[inline(always)]
    pub fn own_sums(line: &[i16; 16], by: [&[i8; 8]; 8]) -> [I32x4; 2] {
        imp::own_sums_16(line, by).map(I32x4)
    }
    /// In each of eight places the numbers one below the other, each times its own weight.
    #[inline(always)]
    pub fn own_sums_down(rows: [Self; 8], by: [&[i8; 8]; 8]) -> [I32x4; 2] {
        imp::own_sums_down(rows.map(|row| row.0), by).map(I32x4)
    }
    /// Products with other eight numbers, and of two others added to each.
    #[inline(always)]
    pub fn each_by(self, by: Self, other: Self, rest: Self) -> [I32x4; 2] {
        imp::each_by(self.0, by.0, other.0, rest.0).map(I32x4)
    }
    /// The same added to other sums.
    #[inline(always)]
    pub fn more_products(self, other: Self, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] {
        imp::more_products(self.0, other.0, by.0, sums.map(|sum| sum.0)).map(I32x4)
    }
    /// The same two for weights that stay in registers from one line to the next. (Of numbers that are
    /// known beforehand, as those of a transform are, the others are made better.)
    #[inline(always)]
    pub fn weighed(self, other: Self, by: Pair) -> [I32x4; 2] {
        imp::weighed_16(self.0, other.0, by.0).map(I32x4)
    }
    #[inline(always)]
    pub fn more_weighed(self, other: Self, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] {
        imp::more_weighed_16(self.0, other.0, by.0, sums.map(|sum| sum.0)).map(I32x4)
    }
    /// The same two for the lower halves alone.
    #[inline(always)]
    pub fn few_weighed(self, other: Self, by: Pair) -> I32x4 {
        I32x4(imp::few_weighed(self.0, other.0, by.0))
    }
    #[inline(always)]
    pub fn more_few_weighed(self, other: Self, by: Pair, sum: I32x4) -> I32x4 {
        I32x4(imp::more_few_weighed(self.0, other.0, by.0, sum.0))
    }
    /// Eight bytes times a number, added; what does not fit is lost at the top, and comes back when
    /// as much is taken away.
    #[inline(always)]
    pub fn add_bytes(self, v: [u8; 8], by: Times) -> Self {
        Self(imp::add_bytes(self.0, v, by.0))
    }
    /// Taken away.
    #[inline(always)]
    pub fn sub_bytes(self, v: [u8; 8], by: Times) -> Self {
        Self(imp::sub_bytes(self.0, v, by.0))
    }
    /// The same with sixteen bytes at once.
    #[inline(always)]
    pub fn add_bytes_twice(sums: [Self; 2], v: [u8; 16], by: Times) -> [Self; 2] {
        imp::add_bytes_twice(sums.map(|sum| sum.0), v, by.0).map(Self)
    }
    #[inline(always)]
    pub fn sub_bytes_twice(sums: [Self; 2], v: [u8; 16], by: Times) -> [Self; 2] {
        imp::sub_bytes_twice(sums.map(|sum| sum.0), v, by.0).map(Self)
    }
    /// The upper 16 bits of `BY` times each, which is below `2^16`, and an even one from `2^15` on.
    #[inline(always)]
    pub fn upper<const BY: i32>(self) -> Self {
        Self(imp::upper::<BY>(self.0))
    }
    /// Divided by `2^N` and rounded. (None of them is next to the largest number.)
    #[inline(always)]
    pub fn rounded_by<const N: i32>(self) -> Self {
        Self(imp::rounded_by::<N>(self.0))
    }
    /// Divided by `2^N` and rounded, and 128 more: the nearest bytes. (Such are the sums of bytes less
    /// 128 each, times weights that come to `2^N`.)
    #[inline(always)]
    pub fn settled<const N: i32>(sums: [Self; 2]) -> [u8; 16] {
        imp::settled_by::<N>(sums.map(|sum| sum.0))
    }
    /// 128 more: the nearest bytes.
    #[inline(always)]
    pub fn moved_up(both: [Self; 2]) -> [u8; 16] {
        imp::moved_up(both.map(|v| v.0))
    }
    /// Divided by `2^N` and rounded: the nearest byte to each.
    #[inline(always)]
    pub fn rounded_bytes<const N: i32>(self) -> [u8; 8] {
        imp::rounded_bytes::<N>(self.0)
    }
    /// The same of two together.
    #[inline(always)]
    pub fn both_rounded<const N: i32>(both: [Self; 2]) -> [u8; 16] {
        imp::both_rounded::<N>(both.map(|v| v.0))
    }
    /// Divided by `2^by` and rounded. (Of those next to the largest number the last bit is not said.)
    #[inline(always)]
    pub fn rounded(self, by: u32) -> Self {
        Self(imp::rounded(self.0, by))
    }
    /// The same to the last bit of every number.
    #[inline(always)]
    pub fn rounded_up(self, by: u32) -> Self {
        Self(imp::rounded_up(self.0, by))
    }
}
impl U8x16 {
    /// As numbers: the first eight, and the others.
    #[inline(always)]
    pub fn wide(self) -> [I16x8; 2] {
        imp::wide(self.0).map(I16x8)
    }
    /// The sums of each two.
    #[inline(always)]
    pub fn wide_sums(self, other: Self) -> [I16x8; 2] {
        imp::wide_sums(self.0, other.0).map(I16x8)
    }
    #[inline(always)]
    pub fn all(v: u8) -> Self {
        Self(imp::all_8(v))
    }
    /// Of two times eight.
    #[inline(always)]
    pub fn halves(v: [&[u8; 8]; 2]) -> Self {
        Self(imp::halves_8(v))
    }
    #[inline(always)]
    pub fn of(v: [u8; 16]) -> Self {
        Self(imp::of_8(v))
    }
    #[inline(always)]
    pub fn get(self) -> [u8; 16] {
        imp::get_8(self.0)
    }
    two! {
        /// How far they are from each other.
        apart,
        max_8,
        min_8,
        /// How much more the first is, nothing where it is less.
        above_8,
        /// Those bits that differ.
        unlike_8,
        /// 255 where there is more than that.
        add_most_8,
        /// All ones where the first is not above the other, zeros elsewhere.
        up_to,
        and_8,
        /// Those of the first where there are none of the other.
        and_not,
        /// The lower halves mixed, one by one, and the upper ones.
        mix_low_8,
        mix_high_8,
        /// Every other one of both, from the first on, and from the second.
        evens,
        odds,
        /// As bytes with a sign; what does not fit is the nearest that does.
        add_signed,
        sub_signed,
        /// With a sign or without one; what does not fit is lost at the top.
        add_8,
        sub_8,
        /// Half the sum of two with a sign, rounded down.
        half_sum,
        /// The mean of two without one, rounded up, or down.
        mean_8,
        mean_down_8,
    }
    /// Bytes without a sign as such with one, by their distance from 128, and back.
    #[inline(always)]
    pub fn around_half(self) -> Self {
        Self(imp::around_half(self.0))
    }
    #[inline(always)]
    pub fn half(self) -> Self {
        Self(imp::half_8(self.0))
    }
    /// Divided by `2^by`, rounded down.
    #[inline(always)]
    pub fn down_by(self, by: u32) -> Self {
        Self(imp::down_by_8(self.0, by))
    }
    /// Those with a sign divided by `2^N`, rounded down.
    #[inline(always)]
    pub fn down_signed<const N: i32>(self) -> Self {
        Self(imp::down_signed::<N>(self.0))
    }
    /// Whether there are any, where each is all ones or zero.
    #[inline(always)]
    pub fn any(self) -> bool {
        imp::any_8(self.0)
    }
    /// Where `self` is all ones the first, elsewhere the other.
    #[inline(always)]
    pub fn choose(self, one: Self, other: Self) -> Self {
        Self(imp::choose_8(self.0, one.0, other.0))
    }
}
/// Asks the memory for what lies there, for somebody who comes to it a little later. (On PCs: others
/// foresee by themselves what is wanted.)
#[inline(always)]
pub(super) fn fetch<T>(from: &T) {
    // SAFETY: nothing is read, and where the address leads makes no difference.
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::{_mm_prefetch, _MM_HINT_T0};
        _mm_prefetch::<_MM_HINT_T0>(std::ptr::from_ref(from).cast());
    }
    let _ = from;
}
/// Of eight odds of a symbol, each above the one after it: where each part of the range ends
/// (`((range >> 8) * (odds >> 6) >> 1) + least`), and which of these are above `value`: all ones.
#[inline(always)]
pub(super) fn parts_of_range(
    odds: &[u16; 8],
    range: u16,
    value: u16,
    least: &[u16; 8],
) -> ([u16; 8], I16x8) {
    let (parts, above) = imp::parts_of_range(odds, range, value, least);
    (parts, I16x8(above))
}
/// How many of the first ones are chosen: those after them are not.
#[inline(always)]
pub(super) fn first_chosen(which: I16x8) -> usize {
    imp::first_chosen(which.0)
}
/// Odds that follow what came: those chosen go up by a part of what they lack of 32768, the others down
/// by a part of what they are, `1 / 2^rate` of it.
#[inline(always)]
pub(super) fn followed(odds: &[u16; 8], which: I16x8, rate: u32) -> [u16; 8] {
    imp::followed(odds, which.0, rate)
}
/// The same with four, of which the first `up` go up.
#[inline(always)]
pub(super) fn four_followed(odds: &[u16; 4], up: usize, rate: u32) -> [u16; 4] {
    imp::four_followed(odds, up, rate)
}
/// The means of two times eight bytes, rounded up.
#[inline(always)]
pub(super) fn means_of_bytes(one: [u8; 8], other: [u8; 8]) -> [u8; 8] {
    imp::means(one, other)
}
/// The columns of sixteen rows of eight bytes.
#[inline(always)]
pub(super) fn columns_of(rows: [[u8; 8]; 16]) -> [U8x16; 8] {
    if cfg!(target_arch = "aarch64") {
        // Two rows to each; every step leaves away half the columns and has twice as many rows. (Where there is an
        // instruction for that, it takes the fewest.)
        let two = |i: usize| U8x16::halves([&rows[2 * i], &rows[2 * i + 1]]);
        let two = [
            two(0),
            two(1),
            two(2),
            two(3),
            two(4),
            two(5),
            two(6),
            two(7),
        ];
        let half = |v: [U8x16; 8]| {
            [
                v[0].evens(v[1]),
                v[2].evens(v[3]),
                v[4].evens(v[5]),
                v[6].evens(v[7]),
                v[0].odds(v[1]),
                v[2].odds(v[3]),
                v[4].odds(v[5]),
                v[6].odds(v[7]),
            ]
        };
        return half(half(half(two)));
    }
    let rows = for_each_of!(16, U8x16::all(0), |i| U8x16::halves([&rows[i], &[0; 8]]));
    // Every step puts twice as many rows of half as many columns into each.
    let two = |i: usize| rows[i].mix_low_8(rows[i + 8]);
    // (Written out: as a closure's work it became a function of its own.)
    let two = [
        two(0),
        two(1),
        two(2),
        two(3),
        two(4),
        two(5),
        two(6),
        two(7),
    ];
    let four = |i: usize| [two[i].mix_low_8(two[i + 4]), two[i].mix_high_8(two[i + 4])];
    let four = [four(0), four(1), four(2), four(3)];
    let pair = |h: usize| {
        let eight = |i: usize| {
            let (one, other) = (four[i][h], four[i + 2][h]);
            [one.mix_low_8(other), one.mix_high_8(other)]
        };
        let ([a, b], [c, d]) = (eight(0), eight(1));
        [
            a.mix_low_8(c),
            a.mix_high_8(c),
            b.mix_low_8(d),
            b.mix_high_8(d),
        ]
    };
    let ([a, b, c, d], [e, f, g, h]) = (pair(0), pair(1));
    [a, b, c, d, e, f, g, h]
}
/// The columns of sixteen rows of four bytes.
#[inline(always)]
pub(super) fn few_columns_of(rows: [[u8; 4]; 16]) -> [U8x16; 4] {
    // (Each row as one number: a processor takes it at once then.)
    let row = |i: usize| u32::from_ne_bytes(rows[i]);
    let four = |i: usize| {
        let (one, two) = (
            [row(4 * i), row(4 * i + 1)],
            [row(4 * i + 2), row(4 * i + 3)],
        );
        U8x16(imp::of_words([one[0], one[1], two[0], two[1]]))
    };
    let (a, b, c, d) = (four(0), four(1), four(2), four(3));
    // The first and the third column, and the other two.
    let (one, other) = ([a.evens(b), c.evens(d)], [a.odds(b), c.odds(d)]);
    [
        one[0].evens(one[1]),
        other[0].evens(other[1]),
        one[0].odds(one[1]),
        other[0].odds(other[1]),
    ]
}
/// And the way back.
#[inline(always)]
pub(super) fn few_rows_of([a, b, c, d]: [U8x16; 4]) -> [[u8; 4]; 16] {
    let (low, high) = (
        [a.mix_low_8(c), b.mix_low_8(d)],
        [a.mix_high_8(c), b.mix_high_8(d)],
    );
    let fours = [
        low[0].mix_low_8(low[1]),
        low[0].mix_high_8(low[1]),
        high[0].mix_low_8(high[1]),
        high[0].mix_high_8(high[1]),
    ];
    let fours = fours.map(|v| imp::words(v.0));
    std::array::from_fn(|i| fours[i / 4][i % 4].to_ne_bytes())
}
/// Rows of two bytes, of their columns.
#[inline(always)]
pub(super) fn pairs_of([a, b]: [U8x16; 2]) -> [[u8; 2]; 16] {
    let halves = [a.mix_low_8(b), a.mix_high_8(b)].map(|v| imp::twos(v.0));
    std::array::from_fn(|i| halves[i / 8][i % 8].to_ne_bytes())
}
/// Rows of three bytes, of their columns.
#[inline(always)]
pub(super) fn threes_of([a, b, c]: [U8x16; 3]) -> [u8; 48] {
    #[cfg(all(target_arch = "aarch64", target_endian = "little"))]
    return imp::threes(a.0, b.0, c.0);
    #[cfg(not(all(target_arch = "aarch64", target_endian = "little")))]
    {
        // (A fourth one goes where the next row begins.)
        let mut out = [0; 48];
        let rows = few_rows_of([a, b, c, U8x16::all(0)]);
        for (i, row) in rows[..15].iter().enumerate() {
            out[3 * i..3 * i + 4].copy_from_slice(row);
        }
        out[45..].copy_from_slice(&rows[15][..3]);
        out
    }
}
/// And the way back of rows of eight.
#[inline(always)]
pub(super) fn rows_of(columns: [U8x16; 8]) -> [[u8; 8]; 16] {
    let c = columns;
    let two = |i: usize| [c[i].mix_low_8(c[i + 4]), c[i].mix_high_8(c[i + 4])];
    let two = [two(0), two(1), two(2), two(3)];
    let mut out = [[0; 8]; 16];
    for h in 0..2 {
        let four = |i: usize| {
            let (one, other) = (two[i][h], two[i + 2][h]);
            [one.mix_low_8(other), one.mix_high_8(other)]
        };
        let ([a, b], [c, d]) = (four(0), four(1));
        let eight = [
            a.mix_low_8(c),
            a.mix_high_8(c),
            b.mix_low_8(d),
            b.mix_high_8(d),
        ];
        for (i, both) in eight.into_iter().enumerate() {
            let both = both.get();
            let at = h * 8 + i * 2;
            out[at].copy_from_slice(&both[..8]);
            out[at + 1].copy_from_slice(&both[8..]);
        }
    }
    out
}
impl I32x4 {
    #[inline(always)]
    pub fn all(v: i32) -> Self {
        Self(imp::all_32(v))
    }
    #[inline(always)]
    pub fn add(self, other: Self) -> Self {
        Self(imp::add_32(self.0, other.0))
    }
    #[inline(always)]
    pub fn sub(self, other: Self) -> Self {
        Self(imp::sub_32(self.0, other.0))
    }
    /// Divided by `2^by`, rounded down.
    #[inline(always)]
    pub fn down(self, by: u32) -> Self {
        Self(imp::down_32(self.0, by))
    }
    /// Each times a number of its own.
    #[inline(always)]
    pub fn times(self, by: [i32; 4]) -> Self {
        let mut all = imp::get_32(self.0);
        for (v, by) in all.iter_mut().zip(by) {
            *v = v.wrapping_mul(by);
        }
        Self(imp::of_32(all))
    }
    #[inline(always)]
    pub fn of(v: [i32; 4]) -> Self {
        Self(imp::of_32(v))
    }
    /// Rows for columns.
    #[inline(always)]
    pub fn turned([a, b, c, d]: [Self; 4]) -> [Self; 4] {
        let [a, b, c, d] = imp::turned_32([a.0, b.0, c.0, d.0]);
        [Self(a), Self(b), Self(c), Self(d)]
    }
    /// The sum of each.
    #[inline(always)]
    pub fn sums_of([a, b, c, d]: [Self; 4]) -> [i32; 4] {
        imp::get_32(imp::sums_32([a.0, b.0, c.0, d.0]))
    }
    /// Two of them as numbers of 16 bits, or the nearest ones that fit.
    #[inline(always)]
    pub fn narrow(self, other: Self) -> I16x8 {
        I16x8(imp::narrow(self.0, other.0))
    }
    /// The same after they are divided by `2^N` and rounded.
    #[inline(always)]
    pub fn narrow_rounded<const N: i32>(self, other: Self) -> I16x8 {
        I16x8(imp::narrow_rounded::<N>(self.0, other.0))
    }
    /// Divided by `2^N`, which is `2^16` or more, and rounded down.
    #[inline(always)]
    pub fn narrow_down<const N: i32>(self, other: Self) -> I16x8 {
        I16x8(imp::narrow_down::<N>(self.0, other.0))
    }
    /// The first four of the next.
    #[inline(always)]
    pub fn few_within<const N: i32>(self, top: I16x8) -> I16x8 {
        I16x8(imp::few_within::<N>(self.0, top.0))
    }
    /// The same, not below zero and not above `top`.
    #[inline(always)]
    pub fn narrow_within<const N: i32>(self, other: Self, top: I16x8) -> I16x8 {
        I16x8(imp::narrow_within::<N>(self.0, other.0, top.0))
    }
}

/// Sixteen bytes, each moved by one of five numbers: the first where it is less than both others in
/// its place, the second where it is less than one of them and like the other, and so on to where it
/// is more than both. (In the middle, where it is neither, it stays.) Cut off at 0 and 255.
#[inline(always)]
pub(super) fn moved_bytes(v: [u8; 16], others: [[u8; 16]; 2], by: [i8; 4]) -> [u8; 16] {
    imp::moved_bytes(v, others, by)
}
/// The same for eight numbers of 16 bits, of which 15 count, cut off at 0 and `top`.
#[inline(always)]
pub(super) fn moved(v: I16x8, others: [I16x8; 2], by: [i16; 4], top: i16) -> I16x8 {
    let more = I16x8(imp::by_place(v.0, others.map(|other| other.0), by));
    v.add(more).within(I16x8::all(0), I16x8::all(top))
}

/// Rows for columns.
#[inline(always)]
pub(super) fn turned(rows: [I16x8; 8]) -> [I16x8; 8] {
    let [a, b, c, d, e, f, g, h] = rows;
    let (ab, cd) = ([a.mix_low(b), a.mix_high(b)], [c.mix_low(d), c.mix_high(d)]);
    let (ef, gh) = ([e.mix_low(f), e.mix_high(f)], [g.mix_low(h), g.mix_high(h)]);
    let half = |i: usize| {
        let up = [ab[i].mix_low_2(cd[i]), ab[i].mix_high_2(cd[i])];
        let low = [ef[i].mix_low_2(gh[i]), ef[i].mix_high_2(gh[i])];
        [
            up[0].mix_low_4(low[0]),
            up[0].mix_high_4(low[0]),
            up[1].mix_low_4(low[1]),
            up[1].mix_high_4(low[1]),
        ]
    };
    let ([a, b, c, d], [e, f, g, h]) = (half(0), half(1));
    [a, b, c, d, e, f, g, h]
}

/// How each of them is written for a processor. (Every instruction used is one of those the target
/// always has, and works on registers alone: that is all their `unsafe` asks for. Some need none.)
#[cfg(any(
    all(target_arch = "aarch64", target_endian = "little"),
    all(target_arch = "arm", target_endian = "little"),
    target_arch = "x86_64"
))]
macro_rules! instructions {
    ($($name:ident $(<const $n:ident>)? ($($arg:ident: $of:ty),*) -> $out:ty = $body:expr;)+) => {$(
        #[inline(always)]
        #[allow(unused_unsafe)]
        pub(super) fn $name $(<const $n: i32>)? ($($arg: $of),*) -> $out {
            // SAFETY: NEON on 64-bit ARM and SSE2 on x86-64 are part of every such processor, and NEON of
            // every one with 32 bits that Veylo is built for; the values are plain numbers of the same size, of which any bits are valid; and what is
            // read lies behind references.
            unsafe { $body }
        }
    )+};
}

#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod imp {
    use std::arch::aarch64::*;
    use std::mem::transmute;

    pub(super) type I16x8 = int16x8_t;
    pub(super) type I32x4 = int32x4_t;
    pub(super) type Pair = [int16x8_t; 2];
    pub(super) type Times = uint8x16_t;
    pub(super) type Taps = [int8x16_t; 8];
    pub(super) type U8x16 = uint8x16_t;
    pub(super) type Weighed = int8x16_t;
    pub(super) type Tap = int8x16_t;
    #[inline(always)]
    pub(super) fn sums<const N: usize>(from: [Weighed; N], by: [Tap; N]) -> [I16x8; 2] {
        let mut high = products_high_8(from[0], by[0]);
        for k in 1..N {
            high = add_products_high(high, from[k], by[k]);
        }
        [sums_half(from, by), high]
    }
    #[inline(always)]
    pub(super) fn sums_half<const N: usize>(from: [Weighed; N], by: [Tap; N]) -> I16x8 {
        let mut low = products_low_8(from[0], by[0]);
        for k in 1..N {
            low = add_products_low(low, from[k], by[k]);
        }
        low
    }
    instructions! {
        tap(by: i8) -> Tap = vdupq_n_s8(by);
        products_low_8(a: Weighed, b: Weighed) -> I16x8 = vmull_s8(vget_low_s8(a), vget_low_s8(b));
        add_products_low(sum: I16x8, a: Weighed, b: Weighed) -> I16x8 =
            vmlal_s8(sum, vget_low_s8(a), vget_low_s8(b));
        rounded_by<const N>(v: I16x8) -> I16x8 = vrshrq_n_s16::<N>(v);
        // (It gives those of twice the product.)
        upper<const BY>(v: I16x8) -> I16x8 = match BY % 2 {
            0 => vqdmulhq_n_s16(v, (BY / 2) as i16),
            _ => vshrq_n_s16::<1>(vqdmulhq_n_s16(v, BY as i16)),
        };
        own_sums(line: &[u8; 16], by: [&[i8; 8]; 8]) -> I16x8 = {
            let places = places_half(line);
            let one = |i: usize| vmull_s8(vget_low_s8(places[i]), vld1_s8(by[i].as_ptr()));
            let two = |i: usize| vpaddq_s16(one(i), one(i + 1));
            vpaddq_s16(vpaddq_s16(two(0), two(2)), vpaddq_s16(two(4), two(6)))
        };
        own_sums_16(line: &[i16; 16], by: [&[i8; 8]; 8]) -> [I32x4; 2] = {
            let (a, b) = (vld1q_s16(line.as_ptr()), vld1q_s16(line[8..].as_ptr()));
            let places = [
                a,
                vextq_s16::<1>(a, b),
                vextq_s16::<2>(a, b),
                vextq_s16::<3>(a, b),
                vextq_s16::<4>(a, b),
                vextq_s16::<5>(a, b),
                vextq_s16::<6>(a, b),
                vextq_s16::<7>(a, b),
            ];
            let one = |i: usize| {
                let by = vmovl_s8(vld1_s8(by[i].as_ptr()));
                vmlal_high_s16(vmull_s16(vget_low_s16(places[i]), vget_low_s16(by)), places[i], by)
            };
            let two = |i: usize| vpaddq_s32(one(i), one(i + 1));
            [vpaddq_s32(two(0), two(2)), vpaddq_s32(two(4), two(6))]
        };
        own_sums_down(rows: [I16x8; 8], by: [&[i8; 8]; 8]) -> [I32x4; 2] = {
            // The weights turned: those of all places for each line.
            let two = |i: usize| vcombine_s8(vld1_s8(by[i].as_ptr()), vld1_s8(by[i + 4].as_ptr()));
            let (a, b, c, d) = (two(0), two(1), two(2), two(3));
            let [ab, ab2] = [vtrn1q_s8(a, b), vtrn2q_s8(a, b)].map(|v| vreinterpretq_s16_s8(v));
            let [cd, cd2] = [vtrn1q_s8(c, d), vtrn2q_s8(c, d)].map(|v| vreinterpretq_s16_s8(v));
            let [e, f, g, h] = [
                vtrn1q_s16(ab, cd),
                vtrn1q_s16(ab2, cd2),
                vtrn2q_s16(ab, cd),
                vtrn2q_s16(ab2, cd2),
            ]
            .map(|v| vreinterpretq_s32_s16(v));
            // (Each holds the weights of the line `i` and of the one four after it, in fours.)
            let pair = |v: int32x4_t| {
                let both = vreinterpretq_s8_s32(vuzp1q_s32(v, v));
                let rest = vreinterpretq_s8_s32(vuzp2q_s32(v, v));
                [vmovl_s8(vget_low_s8(both)), vmovl_s8(vget_low_s8(rest))]
            };
            let [[w0, w4], [w1, w5], [w2, w6], [w3, w7]] = [e, f, g, h].map(pair);
            let by = [w0, w1, w2, w3, w4, w5, w6, w7];
            let mut low = vmull_s16(vget_low_s16(rows[0]), vget_low_s16(by[0]));
            let mut high = products_high_16(rows[0], by[0]);
            for i in 1..8 {
                low = vmlal_s16(low, vget_low_s16(rows[i]), vget_low_s16(by[i]));
                high = add_products_high_16(high, rows[i], by[i]);
            }
            [low, high]
        };
        parts_of_range(odds: &[u16; 8], range: u16, value: u16, least: &[u16; 8]) -> ([u16; 8], I16x8) = {
            let odds = vshrq_n_u16::<6>(vld1q_u16(odds.as_ptr()));
            let range = vdupq_n_u16(range >> 8);
            let low = vmull_u16(vget_low_u16(odds), vget_low_u16(range));
            let high = vmull_high_u16(odds, range);
            let parts = vshrn_high_n_u32::<1>(vshrn_n_u32::<1>(low), high);
            let parts = vaddq_u16(parts, vld1q_u16(least.as_ptr()));
            let above = vcgtq_u16(parts, vdupq_n_u16(value));
            (transmute::<uint16x8_t, [u16; 8]>(parts), vreinterpretq_s16_u16(above))
        };
        first_chosen(which: I16x8) -> usize = {
            let some = vshrn_n_u16::<4>(vreinterpretq_u16_s16(which));
            vget_lane_u64::<0>(vreinterpret_u64_u8(some)).trailing_ones() as usize / 8
        };
        followed(odds: &[u16; 8], which: I16x8, rate: u32) -> [u16; 8] = {
            // (How far each is from where it goes: that is what grows less.)
            let to = vandq_u16(vreinterpretq_u16_s16(which), vdupq_n_u16(1 << 15));
            let far = vabdq_u16(vld1q_u16(odds.as_ptr()), to);
            let far = vsubq_u16(far, vshlq_u16(far, vdupq_n_s16(-(rate as i16))));
            transmute::<uint16x8_t, [u16; 8]>(vabdq_u16(far, to))
        };
        four_followed(odds: &[u16; 4], up: usize, rate: u32) -> [u16; 4] = {
            const TO: [[u16; 4]; 4] = [
                [0; 4],
                [1 << 15, 0, 0, 0],
                [1 << 15, 1 << 15, 0, 0],
                [1 << 15, 1 << 15, 1 << 15, 0],
            ];
            let to = vld1_u16(TO[up & 3].as_ptr());
            let far = vabd_u16(vld1_u16(odds.as_ptr()), to);
            let far = vsub_u16(far, vshl_u16(far, vdup_n_s16(-(rate as i16))));
            transmute::<uint16x4_t, [u16; 4]>(vabd_u16(far, to))
        };
        moved_up(both: [I16x8; 2]) -> [u8; 16] = {
            let v = vqmovn_high_s16(vqmovn_s16(both[0]), both[1]);
            transmute::<uint8x16_t, [u8; 16]>(veorq_u8(vreinterpretq_u8_s8(v), vdupq_n_u8(128)))
        };
        settled_by<const N>(sums: [I16x8; 2]) -> [u8; 16] = {
            let sum = vqrshrn_high_n_s16::<N>(vqrshrn_n_s16::<N>(sums[0]), sums[1]);
            transmute::<uint8x16_t, [u8; 16]>(veorq_u8(vreinterpretq_u8_s8(sum), vdupq_n_u8(128)))
        };
        means(a: [u8; 8], b: [u8; 8]) -> [u8; 8] = {
            let [a, b] = [a, b].map(|v| transmute::<[u8; 8], uint8x8_t>(v));
            transmute::<uint8x8_t, [u8; 8]>(vrhadd_u8(a, b))
        };
        all_8(v: u8) -> U8x16 = vdupq_n_u8(v);
        halves_8(v: [&[u8; 8]; 2]) -> U8x16 =
            vcombine_u8(vld1_u8(v[0].as_ptr()), vld1_u8(v[1].as_ptr()));
        of_8(v: [u8; 16]) -> U8x16 = transmute::<[u8; 16], U8x16>(v);
        get_8(v: U8x16) -> [u8; 16] = transmute::<U8x16, [u8; 16]>(v);
        of_words(v: [u32; 4]) -> U8x16 = transmute::<[u32; 4], U8x16>(v);
        words(v: U8x16) -> [u32; 4] = transmute::<U8x16, [u32; 4]>(v);
        twos(v: U8x16) -> [u16; 8] = transmute::<U8x16, [u16; 8]>(v);
        wide(v: U8x16) -> [I16x8; 2] = [
            vreinterpretq_s16_u16(vmovl_u8(vget_low_u8(v))),
            vreinterpretq_s16_u16(vmovl_high_u8(v)),
        ];
        wide_sums(a: U8x16, b: U8x16) -> [I16x8; 2] = [
            vreinterpretq_s16_u16(vaddl_u8(vget_low_u8(a), vget_low_u8(b))),
            vreinterpretq_s16_u16(vaddl_high_u8(a, b)),
        ];
        apart(a: U8x16, b: U8x16) -> U8x16 = vabdq_u8(a, b);
        max_8(a: U8x16, b: U8x16) -> U8x16 = vmaxq_u8(a, b);
        min_8(a: U8x16, b: U8x16) -> U8x16 = vminq_u8(a, b);
        above_8(a: U8x16, b: U8x16) -> U8x16 = vqsubq_u8(a, b);
        unlike_8(a: U8x16, b: U8x16) -> U8x16 = veorq_u8(a, b);
        down_by_8(v: U8x16, by: u32) -> U8x16 = vshlq_u8(v, vdupq_n_s8(-(by as i8)));
        add_most_8(a: U8x16, b: U8x16) -> U8x16 = vqaddq_u8(a, b);
        up_to(a: U8x16, b: U8x16) -> U8x16 = vcleq_u8(a, b);
        and_8(a: U8x16, b: U8x16) -> U8x16 = vandq_u8(a, b);
        and_not(a: U8x16, b: U8x16) -> U8x16 = vbicq_u8(a, b);
        mix_low_8(a: U8x16, b: U8x16) -> U8x16 = vzip1q_u8(a, b);
        mix_high_8(a: U8x16, b: U8x16) -> U8x16 = vzip2q_u8(a, b);
        evens(a: U8x16, b: U8x16) -> U8x16 = vuzp1q_u8(a, b);
        odds(a: U8x16, b: U8x16) -> U8x16 = vuzp2q_u8(a, b);
        add_signed(a: U8x16, b: U8x16) -> U8x16 =
            vreinterpretq_u8_s8(vqaddq_s8(vreinterpretq_s8_u8(a), vreinterpretq_s8_u8(b)));
        sub_signed(a: U8x16, b: U8x16) -> U8x16 =
            vreinterpretq_u8_s8(vqsubq_s8(vreinterpretq_s8_u8(a), vreinterpretq_s8_u8(b)));
        add_8(a: U8x16, b: U8x16) -> U8x16 = vaddq_u8(a, b);
        sub_8(a: U8x16, b: U8x16) -> U8x16 = vsubq_u8(a, b);
        half_sum(a: U8x16, b: U8x16) -> U8x16 =
            vreinterpretq_u8_s8(vhaddq_s8(vreinterpretq_s8_u8(a), vreinterpretq_s8_u8(b)));
        mean_8(a: U8x16, b: U8x16) -> U8x16 = vrhaddq_u8(a, b);
        mean_down_8(a: U8x16, b: U8x16) -> U8x16 = vhaddq_u8(a, b);
        around_half(v: U8x16) -> U8x16 = veorq_u8(v, vdupq_n_u8(128));
        half_8(v: U8x16) -> U8x16 = vshrq_n_u8::<1>(v);
        down_signed<const N>(v: U8x16) -> U8x16 =
            vreinterpretq_u8_s8(vshrq_n_s8::<N>(vreinterpretq_s8_u8(v)));
        any_8(v: U8x16) -> bool = {
            // (Four bits of each byte: enough to see one.)
            let some = vshrn_n_u16::<4>(vreinterpretq_u16_u8(v));
            vget_lane_u64::<0>(vreinterpret_u64_u8(some)) != 0
        };
        choose_8(which: U8x16, a: U8x16, b: U8x16) -> U8x16 = vbslq_u8(which, a, b);
        all(v: i16) -> I16x8 = vdupq_n_s16(v);
        of(v: [i16; 8]) -> I16x8 = transmute::<[i16; 8], I16x8>(v);
        get(v: I16x8) -> [i16; 8] = transmute::<I16x8, [i16; 8]>(v);
        of_bytes(v: [u8; 8]) -> I16x8 =
            vreinterpretq_s16_u16(vmovl_u8(transmute::<[u8; 8], uint8x8_t>(v)));
        bytes(v: I16x8) -> [u8; 8] = transmute::<uint8x8_t, [u8; 8]>(vqmovun_s16(v));
        threes(a: U8x16, b: U8x16, c: U8x16) -> [u8; 48] = {
            let mut out = [0; 48];
            vst3q_u8(out.as_mut_ptr(), uint8x16x3_t(a, b, c));
            out
        };
        add(a: I16x8, b: I16x8) -> I16x8 = vaddq_s16(a, b);
        sub(a: I16x8, b: I16x8) -> I16x8 = vsubq_s16(a, b);
        add_most(a: I16x8, b: I16x8) -> I16x8 = vqaddq_s16(a, b);
        sub_most(a: I16x8, b: I16x8) -> I16x8 = vqsubq_s16(a, b);
        mul(a: I16x8, b: I16x8) -> I16x8 = vmulq_s16(a, b);
        min(a: I16x8, b: I16x8) -> I16x8 = vminq_s16(a, b);
        max(a: I16x8, b: I16x8) -> I16x8 = vmaxq_s16(a, b);
        mean(a: I16x8, b: I16x8) -> I16x8 = vrhaddq_s16(a, b);
        above(a: I16x8, b: I16x8) -> I16x8 = vreinterpretq_s16_u16(vqsubq_u16(
            vreinterpretq_u16_s16(a),
            vreinterpretq_u16_s16(b),
        ));
        away(a: I16x8, b: I16x8) -> I16x8 = vabdq_s16(a, b);
        not_above(a: I16x8, b: I16x8) -> I16x8 = vreinterpretq_s16_u16(vcleq_s16(a, b));
        less(a: I16x8, b: I16x8) -> I16x8 = vreinterpretq_s16_u16(vcltq_s16(a, b));
        and(a: I16x8, b: I16x8) -> I16x8 = vandq_s16(a, b);
        abs(v: I16x8) -> I16x8 = vabsq_s16(v);
        up<const N>(v: I16x8) -> I16x8 = vshlq_n_s16::<N>(v);
        down<const N>(v: I16x8) -> I16x8 = vshrq_n_s16::<N>(v);
        down_by(v: I16x8, by: u32) -> I16x8 = vshlq_s16(v, vdupq_n_s16(-(by as i16)));
        // (The instruction counts from the first on.)
        slide<const N>(a: I16x8, b: I16x8) -> I16x8 = match N {
            1 => vextq_s16::<7>(a, b),
            2 => vextq_s16::<6>(a, b),
            3 => vextq_s16::<5>(a, b),
            4 => vextq_s16::<4>(a, b),
            5 => vextq_s16::<3>(a, b),
            6 => vextq_s16::<2>(a, b),
            _ => vextq_s16::<1>(a, b),
        };
        down_unsigned<const N>(v: I16x8) -> I16x8 =
            vreinterpretq_s16_u16(vshrq_n_u16::<N>(vreinterpretq_u16_s16(v)));
        choose(which: I16x8, a: I16x8, b: I16x8) -> I16x8 =
            vbslq_s16(vreinterpretq_u16_s16(which), a, b);
        mix_low(a: I16x8, b: I16x8) -> I16x8 = vzip1q_s16(a, b);
        mix_high(a: I16x8, b: I16x8) -> I16x8 = vzip2q_s16(a, b);
        mix_low_2(a: I16x8, b: I16x8) -> I16x8 =
            transmute::<int32x4_t, I16x8>(vzip1q_s32(transmute::<I16x8, int32x4_t>(a), transmute::<I16x8, int32x4_t>(b)));
        mix_high_2(a: I16x8, b: I16x8) -> I16x8 =
            transmute::<int32x4_t, I16x8>(vzip2q_s32(transmute::<I16x8, int32x4_t>(a), transmute::<I16x8, int32x4_t>(b)));
        mix_low_4(a: I16x8, b: I16x8) -> I16x8 =
            transmute::<int64x2_t, I16x8>(vzip1q_s64(transmute::<I16x8, int64x2_t>(a), transmute::<I16x8, int64x2_t>(b)));
        mix_high_4(a: I16x8, b: I16x8) -> I16x8 =
            transmute::<int64x2_t, I16x8>(vzip2q_s64(transmute::<I16x8, int64x2_t>(a), transmute::<I16x8, int64x2_t>(b)));
        first_of_four(v: I16x8) -> I16x8 = {
            let twice = transmute::<I16x8, int32x4_t>(vtrn1q_s16(v, v));
            transmute::<int32x4_t, I16x8>(vtrn1q_s32(twice, twice))
        };
        turned_in_four(v: I16x8) -> I16x8 = vrev64q_s16(v);
        any(v: I16x8) -> bool = {
            let halves = transmute::<I16x8, uint64x2_t>(v);
            vgetq_lane_u64::<0>(halves) | vgetq_lane_u64::<1>(halves) != 0
        };
        pair(by: [i16; 2]) -> Pair = [vdupq_n_s16(by[0]), vdupq_n_s16(by[1])];
        times(by: u8) -> Times = vdupq_n_u8(by);
        products(a: I16x8, b: I16x8, by: Pair) -> [I32x4; 2] = {
            let low = vmull_s16(vget_low_s16(a), vget_low_s16(by[0]));
            let high = vmull_high_s16(a, by[0]);
            [
                vmlal_s16(low, vget_low_s16(b), vget_low_s16(by[1])),
                vmlal_high_s16(high, b, by[1]),
            ]
        };
        each_by(a: I16x8, by: I16x8, b: I16x8, rest: I16x8) -> [I32x4; 2] = [
            vmlal_s16(
                vmull_s16(vget_low_s16(a), vget_low_s16(by)),
                vget_low_s16(b),
                vget_low_s16(rest),
            ),
            vmlal_high_s16(vmull_high_s16(a, by), b, rest),
        ];
        more_products(a: I16x8, b: I16x8, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] = {
            let low = vmlal_s16(sums[0], vget_low_s16(a), vget_low_s16(by[0]));
            let high = vmlal_high_s16(sums[1], a, by[0]);
            [
                vmlal_s16(low, vget_low_s16(b), vget_low_s16(by[1])),
                vmlal_high_s16(high, b, by[1]),
            ]
        };
        // (See `add_products_high`.)
        add_products_high_16(sum: int32x4_t, a: I16x8, b: I16x8) -> int32x4_t = {
            let mut sum = sum;
            std::arch::asm!(
                "smlal2 {sum:v}.4s, {a:v}.8h, {b:v}.8h",
                sum = inout(vreg) sum, a = in(vreg) a, b = in(vreg) b,
                options(pure, nomem, nostack, preserves_flags),
            );
            sum
        };
        products_high_16(a: I16x8, b: I16x8) -> int32x4_t = {
            let out: int32x4_t;
            std::arch::asm!(
                "smull2 {out:v}.4s, {a:v}.8h, {b:v}.8h",
                out = lateout(vreg) out, a = in(vreg) a, b = in(vreg) b,
                options(pure, nomem, nostack, preserves_flags),
            );
            out
        };
        weighed_16(a: I16x8, b: I16x8, by: Pair) -> [I32x4; 2] = {
            let low = vmull_s16(vget_low_s16(a), vget_low_s16(by[0]));
            [
                vmlal_s16(low, vget_low_s16(b), vget_low_s16(by[1])),
                add_products_high_16(products_high_16(a, by[0]), b, by[1]),
            ]
        };
        more_weighed_16(a: I16x8, b: I16x8, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] = {
            let low = vmlal_s16(sums[0], vget_low_s16(a), vget_low_s16(by[0]));
            [
                vmlal_s16(low, vget_low_s16(b), vget_low_s16(by[1])),
                add_products_high_16(add_products_high_16(sums[1], a, by[0]), b, by[1]),
            ]
        };
        few_weighed(a: I16x8, b: I16x8, by: Pair) -> I32x4 =
            vmlal_s16(
                vmull_s16(vget_low_s16(a), vget_low_s16(by[0])),
                vget_low_s16(b),
                vget_low_s16(by[1]),
            );
        more_few_weighed(a: I16x8, b: I16x8, by: Pair, sum: I32x4) -> I32x4 =
            vmlal_s16(
                vmlal_s16(sum, vget_low_s16(a), vget_low_s16(by[0])),
                vget_low_s16(b),
                vget_low_s16(by[1]),
            );
        add_bytes(sum: I16x8, v: [u8; 8], by: Times) -> I16x8 = {
            let v = transmute::<[u8; 8], uint8x8_t>(v);
            vreinterpretq_s16_u16(vmlal_u8(vreinterpretq_u16_s16(sum), v, vget_low_u8(by)))
        };
        sub_bytes(sum: I16x8, v: [u8; 8], by: Times) -> I16x8 = {
            let v = transmute::<[u8; 8], uint8x8_t>(v);
            vreinterpretq_s16_u16(vmlsl_u8(vreinterpretq_u16_s16(sum), v, vget_low_u8(by)))
        };
        add_bytes_twice(sums: [I16x8; 2], v: [u8; 16], by: Times) -> [I16x8; 2] = {
            let v = transmute::<[u8; 16], uint8x16_t>(v);
            let [low, high] = [sums[0], sums[1]].map(|sum| vreinterpretq_u16_s16(sum));
            [
                vreinterpretq_s16_u16(vmlal_u8(low, vget_low_u8(v), vget_low_u8(by))),
                vreinterpretq_s16_u16(vmlal_high_u8(high, v, by)),
            ]
        };
        sub_bytes_twice(sums: [I16x8; 2], v: [u8; 16], by: Times) -> [I16x8; 2] = {
            let v = transmute::<[u8; 16], uint8x16_t>(v);
            let [low, high] = [sums[0], sums[1]].map(|sum| vreinterpretq_u16_s16(sum));
            [
                vreinterpretq_s16_u16(vmlsl_u8(low, vget_low_u8(v), vget_low_u8(by))),
                vreinterpretq_s16_u16(vmlsl_high_u8(high, v, by)),
            ]
        };
        rounded_bytes<const N>(v: I16x8) -> [u8; 8] =
            transmute::<uint8x8_t, [u8; 8]>(vqrshrun_n_s16::<N>(v));
        both_rounded<const N>(both: [I16x8; 2]) -> [u8; 16] =
            get_8(vqrshrun_high_n_s16::<N>(vqrshrun_n_s16::<N>(both[0]), both[1]));
        rounded(v: I16x8, by: u32) -> I16x8 = vrshlq_s16(v, vdupq_n_s16(-(by as i16)));
        rounded_up(v: I16x8, by: u32) -> I16x8 = rounded(v, by);
        moved_bytes(v: [u8; 16], others: [[u8; 16]; 2], by: [i8; 4]) -> [u8; 16] = {
            let [v, a, b] = [v, others[0], others[1]].map(|v| transmute::<[u8; 16], uint8x16_t>(v));
            // (All ones is one less than nothing.)
            let sign = |a, b| vsubq_u8(vcltq_u8(v, a), vcgtq_u8(v, b));
            let place = vaddq_u8(vaddq_u8(sign(a, a), sign(b, b)), vdupq_n_u8(2));
            let [low, lower, higher, high] = by;
            let table = [low, lower, 0, higher, high, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            let more = vqtbl1q_s8(transmute::<[i8; 16], int8x16_t>(table), place);
            transmute::<uint8x16_t, [u8; 16]>(vsqaddq_u8(v, more))
        };
        by_place(v: I16x8, others: [I16x8; 2], by: [i16; 4]) -> I16x8 = {
            let sign = |other| vsubq_s16(less(v, other), less(other, v));
            let place = vaddq_s16(sign(others[0]), sign(others[1]));
            // The bytes of the number in that place of the table.
            let bytes = vmlaq_n_s16(vdupq_n_s16(0x0504), place, 0x0202);
            let [low, lower, higher, high] = by;
            let table = transmute::<[i16; 8], uint8x16_t>([low, lower, 0, higher, high, 0, 0, 0]);
            transmute::<uint8x16_t, I16x8>(vqtbl1q_u8(table, transmute::<I16x8, uint8x16_t>(bytes)))
        };
        all_32(v: i32) -> I32x4 = vdupq_n_s32(v);
        of_32(v: [i32; 4]) -> I32x4 = transmute::<[i32; 4], I32x4>(v);
        get_32(v: I32x4) -> [i32; 4] = transmute::<I32x4, [i32; 4]>(v);
        sums_32(v: [I32x4; 4]) -> I32x4 = vpaddq_s32(vpaddq_s32(v[0], v[1]), vpaddq_s32(v[2], v[3]));
        turned_32(v: [I32x4; 4]) -> [I32x4; 4] = {
            let (a, b) = (vtrn1q_s32(v[0], v[1]), vtrn2q_s32(v[0], v[1]));
            let (c, d) = (vtrn1q_s32(v[2], v[3]), vtrn2q_s32(v[2], v[3]));
            let [a, b, c, d] = [
                vreinterpretq_s64_s32(a),
                vreinterpretq_s64_s32(b),
                vreinterpretq_s64_s32(c),
                vreinterpretq_s64_s32(d),
            ];
            transmute::<[int64x2_t; 4], [I32x4; 4]>([
                vtrn1q_s64(a, c),
                vtrn1q_s64(b, d),
                vtrn2q_s64(a, c),
                vtrn2q_s64(b, d),
            ])
        };
        add_32(a: I32x4, b: I32x4) -> I32x4 = vaddq_s32(a, b);
        sub_32(a: I32x4, b: I32x4) -> I32x4 = vsubq_s32(a, b);
        down_32(v: I32x4, by: u32) -> I32x4 = vshlq_s32(v, vdupq_n_s32(-(by as i32)));
        narrow(a: I32x4, b: I32x4) -> I16x8 = vqmovn_high_s32(vqmovn_s32(a), b);
        few_within<const N>(a: I32x4, top: I16x8) -> I16x8 = {
            let v = vmin_u16(vqrshrun_n_s32::<N>(a), vget_low_u16(vreinterpretq_u16_s16(top)));
            vreinterpretq_s16_u16(vcombine_u16(v, vdup_n_u16(0)))
        };
        narrow_within<const N>(a: I32x4, b: I32x4, top: I16x8) -> I16x8 = {
            let v = vqrshrun_high_n_s32::<N>(vqrshrun_n_s32::<N>(a), b);
            vreinterpretq_s16_u16(vminq_u16(v, vreinterpretq_u16_s16(top)))
        };
        narrow_down<const N>(a: I32x4, b: I32x4) -> I16x8 = {
            // (The upper halves of all, and what is left to go.)
            let v = vuzp2q_s16(vreinterpretq_s16_s32(a), vreinterpretq_s16_s32(b));
            vshlq_s16(v, vdupq_n_s16((16 - N) as i16))
        };
        narrow_rounded<const N>(a: I32x4, b: I32x4) -> I16x8 =
            vqrshrn_high_n_s32::<N>(vqrshrn_n_s32::<N>(a), b);
        // (They are best kept in a table: a compiler that sees each to be sixteen times the same keeps
        // half of them, and lacks the other for the instructions that work on the upper halves.)
        taps(by: &[i16; 8]) -> Taps = by.map(|by| vdupq_n_s8(by as i8));
        // Bytes less 128 are signed ones, and so 16 bits hold their sums: that is 128 less, too.
        weighed(v: [u8; 16]) -> Weighed =
            vreinterpretq_s8_u8(veorq_u8(transmute::<[u8; 16], uint8x16_t>(v), vdupq_n_u8(128)));
        // (Written out: from `vmlal_high_s8` the compiler makes this only when it has no choice, and
        // elsewhere takes the halves apart, for which there are not registers enough.)
        add_products_high(sum: int16x8_t, a: Weighed, b: Weighed) -> int16x8_t = {
            let mut sum = sum;
            std::arch::asm!(
                "smlal2 {sum:v}.8h, {a:v}.16b, {b:v}.16b",
                sum = inout(vreg) sum, a = in(vreg) a, b = in(vreg) b,
                options(pure, nomem, nostack, preserves_flags),
            );
            sum
        };
        products_high_8(a: Weighed, b: Weighed) -> int16x8_t = {
            let out: int16x8_t;
            std::arch::asm!(
                "smull2 {out:v}.8h, {a:v}.16b, {b:v}.16b",
                out = lateout(vreg) out, a = in(vreg) a, b = in(vreg) b,
                options(pure, nomem, nostack, preserves_flags),
            );
            out
        };
        sums_low(v: [Weighed; 8], by: Taps) -> int16x8_t = {
            let mut sum = vmull_s8(vget_low_s8(v[0]), vget_low_s8(by[0]));
            for i in 1..8 {
                sum = vmlal_s8(sum, vget_low_s8(v[i]), vget_low_s8(by[i]));
            }
            sum
        };
        sums_high(v: [Weighed; 8], by: Taps) -> int16x8_t = {
            let mut sum = products_high_8(v[0], by[0]);
            for i in 1..8 {
                sum = add_products_high(sum, v[i], by[i]);
            }
            sum
        };
        tapped(v: [Weighed; 8], by: Taps) -> [u8; 16] = {
            let (low, high) = (sums_low(v, by), sums_high(v, by));
            let sum = vqrshrn_high_n_s16::<7>(vqrshrn_n_s16::<7>(low), high);
            transmute::<uint8x16_t, [u8; 16]>(veorq_u8(vreinterpretq_u8_s8(sum), vdupq_n_u8(128)))
        };
        tapped_half(v: [Weighed; 8], by: Taps) -> [u8; 8] = {
            let sum = vreinterpret_u8_s8(vqrshrn_n_s16::<7>(sums_low(v, by)));
            transmute::<uint8x8_t, [u8; 8]>(veor_u8(sum, vdup_n_u8(128)))
        };
        each_place(a: Weighed, b: Weighed) -> [Weighed; 8] = [
            a,
            vextq_s8::<1>(a, b),
            vextq_s8::<2>(a, b),
            vextq_s8::<3>(a, b),
            vextq_s8::<4>(a, b),
            vextq_s8::<5>(a, b),
            vextq_s8::<6>(a, b),
            vextq_s8::<7>(a, b),
        ];
        places(v: &[u8; 24]) -> [Weighed; 8] = {
            let half = vdupq_n_u8(128);
            let first = veorq_u8(vld1q_u8(v.as_ptr()), half);
            let rest = veor_u8(vld1_u8(v[16..].as_ptr()), vdup_n_u8(128));
            let rest = vcombine_u8(rest, rest);
            let [first, rest] = [first, rest].map(|v| vreinterpretq_s8_u8(v));
            each_place(first, rest)
        };
        places_half(v: &[u8; 16]) -> [Weighed; 8] = {
            let v = weighed(*v);
            each_place(v, v)
        };
        tapped_along(v: &[u8; 24], by: Taps) -> [u8; 16] = tapped(places(v), by);
        tapped_along_half(v: &[u8; 16], by: Taps) -> [u8; 8] = tapped_half(places_half(v), by);
    }
}

#[cfg(target_arch = "x86_64")]
mod imp {
    use std::arch::x86_64::*;
    use std::mem::transmute;

    pub(super) type I16x8 = __m128i;
    pub(super) type I32x4 = __m128i;
    pub(super) type Pair = __m128i;
    pub(super) type Times = __m128i;
    pub(super) type Taps = [__m128i; 8];
    pub(super) type U8x16 = __m128i;
    pub(super) type Weighed = [__m128i; 2];
    pub(super) type Tap = __m128i;
    #[inline(always)]
    pub(super) fn sums<const N: usize>(from: [Weighed; N], by: [Tap; N]) -> [I16x8; 2] {
        [0, 1].map(|h| {
            let mut sum = all(-8192);
            for k in 0..N {
                sum = add(sum, mul(from[k][h], by[k]));
            }
            sum
        })
    }
    #[inline(always)]
    pub(super) fn sums_half<const N: usize>(from: [Weighed; N], by: [Tap; N]) -> I16x8 {
        let mut sum = all(-8192);
        for k in 0..N {
            sum = add(sum, mul(from[k][0], by[k]));
        }
        sum
    }
    instructions! {
        tap(by: i8) -> Tap = _mm_set1_epi16(i16::from(by));
        // (From `2^15` on it takes the number for one below zero, which is `2^16` less.)
        upper<const BY>(v: I16x8) -> I16x8 = {
            let upper = _mm_mulhi_epi16(v, _mm_set1_epi16(BY as i16));
            if BY < 1 << 15 { upper } else { _mm_add_epi16(upper, v) }
        };
        rounded_by<const N>(v: I16x8) -> I16x8 =
            _mm_srai_epi16::<N>(_mm_add_epi16(v, _mm_set1_epi16(1 << (N - 1))));
        weights(by: &[i8; 8]) -> __m128i = {
            // (Each byte twice, of which the lower one goes: so its sign stays.)
            let v = _mm_loadl_epi64(by.as_ptr().cast());
            _mm_srai_epi16::<8>(_mm_unpacklo_epi8(v, v))
        };
        // The sums of the four numbers in each.
        sums_of_four(v: [__m128i; 4]) -> __m128i = {
            let two = |a, b| _mm_add_epi32(_mm_unpacklo_epi32(a, b), _mm_unpackhi_epi32(a, b));
            let (one, other) = (two(v[0], v[1]), two(v[2], v[3]));
            _mm_add_epi32(_mm_unpacklo_epi64(one, other), _mm_unpackhi_epi64(one, other))
        };
        own_sums(line: &[u8; 16], by: [&[i8; 8]; 8]) -> I16x8 = {
            let line = std::array::from_fn(|i| i16::from(line[i]));
            let [low, high] = own_sums_16(&line, by);
            _mm_packs_epi32(
                _mm_sub_epi32(low, _mm_set1_epi32(128 * 128)),
                _mm_sub_epi32(high, _mm_set1_epi32(128 * 128)),
            )
        };
        own_sums_16(line: &[i16; 16], by: [&[i8; 8]; 8]) -> [I32x4; 2] = {
            let one = |i: usize| {
                _mm_madd_epi16(_mm_loadu_si128(line[i..i + 8].as_ptr().cast()), weights(by[i]))
            };
            [0, 4].map(|i| sums_of_four([one(i), one(i + 1), one(i + 2), one(i + 3)]))
        };
        own_sums_down(rows: [I16x8; 8], by: [&[i8; 8]; 8]) -> [I32x4; 2] = {
            // The weights turned: two of each place for every two lines.
            let load = |i: usize| _mm_loadl_epi64(by[i].as_ptr().cast());
            let two = |i: usize| _mm_unpacklo_epi16(load(i), load(i + 1));
            let four = |i: usize| {
                let (a, b) = (two(i), two(i + 2));
                [_mm_unpacklo_epi32(a, b), _mm_unpackhi_epi32(a, b)]
            };
            let ([a, b], [c, d]) = (four(0), four(4));
            let by = [
                _mm_unpacklo_epi64(a, c),
                _mm_unpackhi_epi64(a, c),
                _mm_unpacklo_epi64(b, d),
                _mm_unpackhi_epi64(b, d),
            ];
            let mut sums = [_mm_setzero_si128(); 2];
            for (i, by) in by.into_iter().enumerate() {
                let (one, other) = (rows[i * 2], rows[i * 2 + 1]);
                let low = _mm_srai_epi16::<8>(_mm_unpacklo_epi8(by, by));
                let high = _mm_srai_epi16::<8>(_mm_unpackhi_epi8(by, by));
                let low = _mm_madd_epi16(_mm_unpacklo_epi16(one, other), low);
                let high = _mm_madd_epi16(_mm_unpackhi_epi16(one, other), high);
                sums = [_mm_add_epi32(sums[0], low), _mm_add_epi32(sums[1], high)];
            }
            sums
        };
        parts_of_range(odds: &[u16; 8], range: u16, value: u16, least: &[u16; 8]) -> ([u16; 8], I16x8) = {
            // (The upper half of a product that is `2^15` times too large.)
            let odds = _mm_loadu_si128(odds.as_ptr().cast());
            let odds = _mm_slli_epi16::<1>(_mm_and_si128(odds, all(!63)));
            let parts = _mm_mulhi_epu16(odds, all((range & 0xff00) as i16));
            let parts = _mm_add_epi16(parts, _mm_loadu_si128(least.as_ptr().cast()));
            let above = _mm_subs_epu16(parts, all(value as i16));
            let none = _mm_cmpeq_epi16(above, _mm_setzero_si128());
            (transmute::<__m128i, [u16; 8]>(parts), _mm_xor_si128(none, all(-1)))
        };
        first_chosen(which: I16x8) -> usize =
            (_mm_movemask_epi8(which) as u32).trailing_ones() as usize / 2;
        followed(odds: &[u16; 8], which: I16x8, rate: u32) -> [u16; 8] = {
            let to = _mm_and_si128(which, all(i16::MIN));
            let odds = _mm_loadu_si128(odds.as_ptr().cast());
            transmute::<__m128i, [u16; 8]>(nearer(odds, to, rate))
        };
        // How far each is from where it goes: that is what grows less.
        nearer(v: __m128i, to: __m128i, rate: u32) -> __m128i = {
            let apart = |a, b| _mm_or_si128(_mm_subs_epu16(a, b), _mm_subs_epu16(b, a));
            let far = apart(v, to);
            let far = _mm_sub_epi16(far, _mm_srl_epi16(far, _mm_cvtsi32_si128(rate as i32)));
            apart(far, to)
        };
        four_followed(odds: &[u16; 4], up: usize, rate: u32) -> [u16; 4] = {
            const TO: [[u16; 4]; 4] = [
                [0; 4],
                [1 << 15, 0, 0, 0],
                [1 << 15, 1 << 15, 0, 0],
                [1 << 15, 1 << 15, 1 << 15, 0],
            ];
            let of = |v: &[u16; 4]| _mm_loadl_epi64(v.as_ptr().cast());
            let v = _mm_cvtsi128_si64(nearer(of(odds), of(&TO[up & 3]), rate));
            transmute::<i64, [u16; 4]>(v)
        };
        moved_up(both: [I16x8; 2]) -> [u8; 16] = {
            let [low, high] = both.map(|v| _mm_adds_epi16(v, all(128)));
            get_8(_mm_packus_epi16(low, high))
        };
        settled_by<const N>(sums: [I16x8; 2]) -> [u8; 16] = {
            let more = all((128 << N) + (1 << N >> 1));
            let [low, high] = sums.map(|sum| _mm_srai_epi16::<N>(_mm_adds_epi16(sum, more)));
            get_8(_mm_packus_epi16(low, high))
        };
        means(a: [u8; 8], b: [u8; 8]) -> [u8; 8] = {
            let [a, b] = [a, b].map(|v| _mm_cvtsi64_si128(i64::from_le_bytes(v)));
            _mm_cvtsi128_si64(_mm_avg_epu8(a, b)).to_le_bytes()
        };
        all_8(v: u8) -> U8x16 = _mm_set1_epi8(v as i8);
        halves_8(v: [&[u8; 8]; 2]) -> U8x16 = {
            let [one, other] = v.map(|v| _mm_cvtsi64_si128(i64::from_le_bytes(*v)));
            _mm_unpacklo_epi64(one, other)
        };
        of_8(v: [u8; 16]) -> U8x16 = transmute::<[u8; 16], U8x16>(v);
        get_8(v: U8x16) -> [u8; 16] = transmute::<U8x16, [u8; 16]>(v);
        of_words(v: [u32; 4]) -> U8x16 = transmute::<[u32; 4], U8x16>(v);
        words(v: U8x16) -> [u32; 4] = transmute::<U8x16, [u32; 4]>(v);
        twos(v: U8x16) -> [u16; 8] = transmute::<U8x16, [u16; 8]>(v);
        apart(a: U8x16, b: U8x16) -> U8x16 =
            _mm_or_si128(_mm_subs_epu8(a, b), _mm_subs_epu8(b, a));
        max_8(a: U8x16, b: U8x16) -> U8x16 = _mm_max_epu8(a, b);
        min_8(a: U8x16, b: U8x16) -> U8x16 = _mm_min_epu8(a, b);
        above_8(a: U8x16, b: U8x16) -> U8x16 = _mm_subs_epu8(a, b);
        unlike_8(a: U8x16, b: U8x16) -> U8x16 = _mm_xor_si128(a, b);
        down_by_8(v: U8x16, by: u32) -> U8x16 =
            _mm_and_si128(_mm_srl_epi16(v, _mm_cvtsi32_si128(by as i32)), all_8((255u32 >> by) as u8));
        add_most_8(a: U8x16, b: U8x16) -> U8x16 = _mm_adds_epu8(a, b);
        up_to(a: U8x16, b: U8x16) -> U8x16 =
            _mm_cmpeq_epi8(_mm_subs_epu8(a, b), _mm_setzero_si128());
        and_8(a: U8x16, b: U8x16) -> U8x16 = _mm_and_si128(a, b);
        and_not(a: U8x16, b: U8x16) -> U8x16 = _mm_andnot_si128(b, a);
        mix_low_8(a: U8x16, b: U8x16) -> U8x16 = _mm_unpacklo_epi8(a, b);
        mix_high_8(a: U8x16, b: U8x16) -> U8x16 = _mm_unpackhi_epi8(a, b);
        evens(a: U8x16, b: U8x16) -> U8x16 = {
            let low = _mm_set1_epi16(255);
            _mm_packus_epi16(_mm_and_si128(a, low), _mm_and_si128(b, low))
        };
        odds(a: U8x16, b: U8x16) -> U8x16 =
            _mm_packus_epi16(_mm_srli_epi16::<8>(a), _mm_srli_epi16::<8>(b));
        add_signed(a: U8x16, b: U8x16) -> U8x16 = _mm_adds_epi8(a, b);
        sub_signed(a: U8x16, b: U8x16) -> U8x16 = _mm_subs_epi8(a, b);
        add_8(a: U8x16, b: U8x16) -> U8x16 = _mm_add_epi8(a, b);
        sub_8(a: U8x16, b: U8x16) -> U8x16 = _mm_sub_epi8(a, b);
        half_sum(a: U8x16, b: U8x16) -> U8x16 =
            around_half(mean_down_8(around_half(a), around_half(b)));
        mean_8(a: U8x16, b: U8x16) -> U8x16 = _mm_avg_epu8(a, b);
        mean_down_8(a: U8x16, b: U8x16) -> U8x16 = {
            // (There is only the one rounded up.)
            let odd = _mm_and_si128(_mm_xor_si128(a, b), _mm_set1_epi8(1));
            _mm_sub_epi8(_mm_avg_epu8(a, b), odd)
        };
        around_half(v: U8x16) -> U8x16 = _mm_xor_si128(v, _mm_set1_epi8(-128));
        half_8(v: U8x16) -> U8x16 = _mm_and_si128(_mm_srli_epi16::<1>(v), _mm_set1_epi8(127));
        down_signed<const N>(v: U8x16) -> U8x16 = {
            // (There is no such step for bytes: as if none had a sign, and less what that adds.)
            let v = _mm_srl_epi16(around_half(v), _mm_cvtsi32_si128(N));
            let v = _mm_and_si128(v, all_8(255 >> N));
            _mm_sub_epi8(v, all_8(128 >> N))
        };
        any_8(v: U8x16) -> bool = _mm_movemask_epi8(_mm_cmpeq_epi8(v, _mm_setzero_si128())) != 0xffff;
        choose_8(which: U8x16, a: U8x16, b: U8x16) -> U8x16 =
            _mm_or_si128(_mm_and_si128(which, a), _mm_andnot_si128(which, b));
        wide(v: U8x16) -> [I16x8; 2] = [
            _mm_unpacklo_epi8(v, _mm_setzero_si128()),
            _mm_unpackhi_epi8(v, _mm_setzero_si128()),
        ];
        wide_sums(a: U8x16, b: U8x16) -> [I16x8; 2] = {
            let ([a, c], [b, d]) = (wide(a), wide(b));
            [_mm_add_epi16(a, b), _mm_add_epi16(c, d)]
        };
        all(v: i16) -> I16x8 = _mm_set1_epi16(v);
        of(v: [i16; 8]) -> I16x8 = transmute::<[i16; 8], I16x8>(v);
        get(v: I16x8) -> [i16; 8] = transmute::<I16x8, [i16; 8]>(v);
        of_bytes(v: [u8; 8]) -> I16x8 =
            _mm_unpacklo_epi8(_mm_cvtsi64_si128(i64::from_le_bytes(v)), _mm_setzero_si128());
        bytes(v: I16x8) -> [u8; 8] = _mm_cvtsi128_si64(_mm_packus_epi16(v, v)).to_le_bytes();
        add(a: I16x8, b: I16x8) -> I16x8 = _mm_add_epi16(a, b);
        sub(a: I16x8, b: I16x8) -> I16x8 = _mm_sub_epi16(a, b);
        add_most(a: I16x8, b: I16x8) -> I16x8 = _mm_adds_epi16(a, b);
        sub_most(a: I16x8, b: I16x8) -> I16x8 = _mm_subs_epi16(a, b);
        mul(a: I16x8, b: I16x8) -> I16x8 = _mm_mullo_epi16(a, b);
        min(a: I16x8, b: I16x8) -> I16x8 = _mm_min_epi16(a, b);
        max(a: I16x8, b: I16x8) -> I16x8 = _mm_max_epi16(a, b);
        mean(a: I16x8, b: I16x8) -> I16x8 = _mm_avg_epu16(a, b);
        above(a: I16x8, b: I16x8) -> I16x8 = _mm_subs_epu16(a, b);
        away(a: I16x8, b: I16x8) -> I16x8 = _mm_sub_epi16(_mm_max_epi16(a, b), _mm_min_epi16(a, b));
        not_above(a: I16x8, b: I16x8) -> I16x8 =
            _mm_xor_si128(_mm_cmpgt_epi16(a, b), _mm_set1_epi16(-1));
        less(a: I16x8, b: I16x8) -> I16x8 = _mm_cmplt_epi16(a, b);
        and(a: I16x8, b: I16x8) -> I16x8 = _mm_and_si128(a, b);
        abs(v: I16x8) -> I16x8 = _mm_max_epi16(v, _mm_sub_epi16(_mm_setzero_si128(), v));
        up<const N>(v: I16x8) -> I16x8 = _mm_slli_epi16::<N>(v);
        down<const N>(v: I16x8) -> I16x8 = _mm_srai_epi16::<N>(v);
        down_by(v: I16x8, by: u32) -> I16x8 = _mm_sra_epi16(v, _mm_cvtsi32_si128(by as i32));
        slide<const N>(a: I16x8, b: I16x8) -> I16x8 = match N {
            1 => _mm_or_si128(_mm_srli_si128::<14>(a), _mm_slli_si128::<2>(b)),
            2 => _mm_or_si128(_mm_srli_si128::<12>(a), _mm_slli_si128::<4>(b)),
            3 => _mm_or_si128(_mm_srli_si128::<10>(a), _mm_slli_si128::<6>(b)),
            4 => _mm_or_si128(_mm_srli_si128::<8>(a), _mm_slli_si128::<8>(b)),
            5 => _mm_or_si128(_mm_srli_si128::<6>(a), _mm_slli_si128::<10>(b)),
            6 => _mm_or_si128(_mm_srli_si128::<4>(a), _mm_slli_si128::<12>(b)),
            _ => _mm_or_si128(_mm_srli_si128::<2>(a), _mm_slli_si128::<14>(b)),
        };
        down_unsigned<const N>(v: I16x8) -> I16x8 = _mm_srli_epi16::<N>(v);
        choose(which: I16x8, a: I16x8, b: I16x8) -> I16x8 =
            _mm_or_si128(_mm_and_si128(which, a), _mm_andnot_si128(which, b));
        mix_low(a: I16x8, b: I16x8) -> I16x8 = _mm_unpacklo_epi16(a, b);
        mix_high(a: I16x8, b: I16x8) -> I16x8 = _mm_unpackhi_epi16(a, b);
        mix_low_2(a: I16x8, b: I16x8) -> I16x8 = _mm_unpacklo_epi32(a, b);
        mix_high_2(a: I16x8, b: I16x8) -> I16x8 = _mm_unpackhi_epi32(a, b);
        mix_low_4(a: I16x8, b: I16x8) -> I16x8 = _mm_unpacklo_epi64(a, b);
        mix_high_4(a: I16x8, b: I16x8) -> I16x8 = _mm_unpackhi_epi64(a, b);
        first_of_four(v: I16x8) -> I16x8 = _mm_shufflehi_epi16::<0>(_mm_shufflelo_epi16::<0>(v));
        turned_in_four(v: I16x8) -> I16x8 =
            _mm_shufflehi_epi16::<0b00_01_10_11>(_mm_shufflelo_epi16::<0b00_01_10_11>(v));
        any(v: I16x8) -> bool = _mm_movemask_epi8(_mm_cmpeq_epi16(v, _mm_setzero_si128())) != 0xffff;
        pair(by: [i16; 2]) -> Pair =
            _mm_set1_epi32(i32::from(by[1]) << 16 | i32::from(by[0] as u16));
        times(by: u8) -> Times = _mm_set1_epi16(i16::from(by));
        products(a: I16x8, b: I16x8, by: Pair) -> [I32x4; 2] = [
            _mm_madd_epi16(_mm_unpacklo_epi16(a, b), by),
            _mm_madd_epi16(_mm_unpackhi_epi16(a, b), by),
        ];
        each_by(a: I16x8, by: I16x8, b: I16x8, rest: I16x8) -> [I32x4; 2] = [
            _mm_madd_epi16(_mm_unpacklo_epi16(a, b), _mm_unpacklo_epi16(by, rest)),
            _mm_madd_epi16(_mm_unpackhi_epi16(a, b), _mm_unpackhi_epi16(by, rest)),
        ];
        more_products(a: I16x8, b: I16x8, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] = {
            let [low, high] = products(a, b, by);
            [_mm_add_epi32(sums[0], low), _mm_add_epi32(sums[1], high)]
        };
        weighed_16(a: I16x8, b: I16x8, by: Pair) -> [I32x4; 2] = products(a, b, by);
        more_weighed_16(a: I16x8, b: I16x8, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] =
            more_products(a, b, by, sums);
        few_weighed(a: I16x8, b: I16x8, by: Pair) -> I32x4 =
            _mm_madd_epi16(_mm_unpacklo_epi16(a, b), by);
        more_few_weighed(a: I16x8, b: I16x8, by: Pair, sum: I32x4) -> I32x4 =
            _mm_add_epi32(sum, few_weighed(a, b, by));
        add_bytes(sum: I16x8, v: [u8; 8], by: Times) -> I16x8 =
            _mm_add_epi16(sum, _mm_mullo_epi16(of_bytes(v), by));
        sub_bytes(sum: I16x8, v: [u8; 8], by: Times) -> I16x8 =
            _mm_sub_epi16(sum, _mm_mullo_epi16(of_bytes(v), by));
        both_halves(v: [u8; 16], by: Times) -> [I16x8; 2] = {
            let (v, zero) = (transmute::<[u8; 16], __m128i>(v), _mm_setzero_si128());
            [
                _mm_mullo_epi16(_mm_unpacklo_epi8(v, zero), by),
                _mm_mullo_epi16(_mm_unpackhi_epi8(v, zero), by),
            ]
        };
        add_bytes_twice(sums: [I16x8; 2], v: [u8; 16], by: Times) -> [I16x8; 2] = {
            let [low, high] = both_halves(v, by);
            [_mm_add_epi16(sums[0], low), _mm_add_epi16(sums[1], high)]
        };
        sub_bytes_twice(sums: [I16x8; 2], v: [u8; 16], by: Times) -> [I16x8; 2] = {
            let [low, high] = both_halves(v, by);
            [_mm_sub_epi16(sums[0], low), _mm_sub_epi16(sums[1], high)]
        };
        rounded_bytes<const N>(v: I16x8) -> [u8; 8] =
            bytes(_mm_srai_epi16::<N>(_mm_adds_epi16(v, _mm_set1_epi16(1 << (N - 1)))));
        both_rounded<const N>(both: [I16x8; 2]) -> [u8; 16] = {
            let more = _mm_set1_epi16(1 << (N - 1));
            let [low, high] = both.map(|v| _mm_srai_epi16::<N>(_mm_adds_epi16(v, more)));
            get_8(_mm_packus_epi16(low, high))
        };
        rounded(v: I16x8, by: u32) -> I16x8 =
            _mm_sra_epi16(_mm_adds_epi16(v, all(1 << by >> 1)), _mm_cvtsi32_si128(by as i32));
        rounded_up(v: I16x8, by: u32) -> I16x8 = {
            if by == 0 {
                return v;
            }
            // (Divided by half as much first: then no sum is too large.)
            let v = _mm_sra_epi16(v, _mm_cvtsi32_si128(by as i32 - 1));
            _mm_add_epi16(_mm_srai_epi16::<1>(v), _mm_and_si128(v, all(1)))
        };
        moved_bytes(v: [u8; 16], others: [[u8; 16]; 2], by: [i8; 4]) -> [u8; 16] = {
            let [v, a, b] = [v, others[0], others[1]].map(|v| transmute::<[u8; 16], __m128i>(v));
            // (Bytes compare as signed ones: both are moved for that.)
            let half = _mm_set1_epi8(-128);
            let [w, a, b] = [v, a, b].map(|v| _mm_xor_si128(v, half));
            let sign = |other| _mm_sub_epi8(_mm_cmplt_epi8(w, other), _mm_cmpgt_epi8(w, other));
            let sum = _mm_add_epi8(sign(a), sign(b));
            let at = |place, by| _mm_and_si128(_mm_cmpeq_epi8(sum, _mm_set1_epi8(place)), _mm_set1_epi8(by));
            let [low, lower, higher, high] = by;
            let more = _mm_or_si128(
                _mm_or_si128(at(-2, low), at(-1, lower)),
                _mm_or_si128(at(1, higher), at(2, high)),
            );
            // (So cut off, the signed sum is that of the bytes cut off at theirs.)
            transmute::<__m128i, [u8; 16]>(_mm_xor_si128(_mm_adds_epi8(w, more), half))
        };
        by_place(v: I16x8, others: [I16x8; 2], by: [i16; 4]) -> I16x8 = {
            let sign = |other| _mm_sub_epi16(less(v, other), less(other, v));
            let sum = _mm_add_epi16(sign(others[0]), sign(others[1]));
            let at = |place, by| _mm_and_si128(_mm_cmpeq_epi16(sum, all(place)), all(by));
            let [low, lower, higher, high] = by;
            _mm_or_si128(
                _mm_or_si128(at(-2, low), at(-1, lower)),
                _mm_or_si128(at(1, higher), at(2, high)),
            )
        };
        all_32(v: i32) -> I32x4 = _mm_set1_epi32(v);
        of_32(v: [i32; 4]) -> I32x4 = transmute::<[i32; 4], I32x4>(v);
        get_32(v: I32x4) -> [i32; 4] = transmute::<I32x4, [i32; 4]>(v);
        sums_32(v: [I32x4; 4]) -> I32x4 = sums_of_four(v);
        turned_32(v: [I32x4; 4]) -> [I32x4; 4] = {
            let (a, b) = (_mm_unpacklo_epi32(v[0], v[1]), _mm_unpackhi_epi32(v[0], v[1]));
            let (c, d) = (_mm_unpacklo_epi32(v[2], v[3]), _mm_unpackhi_epi32(v[2], v[3]));
            [
                _mm_unpacklo_epi64(a, c),
                _mm_unpackhi_epi64(a, c),
                _mm_unpacklo_epi64(b, d),
                _mm_unpackhi_epi64(b, d),
            ]
        };
        add_32(a: I32x4, b: I32x4) -> I32x4 = _mm_add_epi32(a, b);
        sub_32(a: I32x4, b: I32x4) -> I32x4 = _mm_sub_epi32(a, b);
        down_32(v: I32x4, by: u32) -> I32x4 = _mm_sra_epi32(v, _mm_cvtsi32_si128(by as i32));
        narrow(a: I32x4, b: I32x4) -> I16x8 = _mm_packs_epi32(a, b);
        few_within<const N>(a: I32x4, top: I16x8) -> I16x8 = narrow_within::<N>(a, a, top);
        narrow_within<const N>(a: I32x4, b: I32x4, top: I16x8) -> I16x8 = {
            let v = narrow_rounded::<N>(a, b);
            _mm_min_epi16(_mm_max_epi16(v, _mm_setzero_si128()), top)
        };
        narrow_down<const N>(a: I32x4, b: I32x4) -> I16x8 =
            _mm_packs_epi32(_mm_srai_epi32::<N>(a), _mm_srai_epi32::<N>(b));
        narrow_rounded<const N>(a: I32x4, b: I32x4) -> I16x8 = {
            let [a, b] = [a, b].map(|v| _mm_add_epi32(v, _mm_set1_epi32(1 << (N - 1))));
            _mm_packs_epi32(_mm_srai_epi32::<N>(a), _mm_srai_epi32::<N>(b))
        };
        taps(by: &[i16; 8]) -> Taps = by.map(|by| _mm_set1_epi16(by));
        // Sums that 16 bits hold if they are of bytes less 128 each, which makes them 128 less.
        settled(sum: __m128i) -> __m128i = {
            let sum = _mm_sub_epi16(sum, _mm_set1_epi16(128 * 128 - 64));
            _mm_add_epi16(_mm_srai_epi16::<7>(sum), _mm_set1_epi16(128))
        };
        weighed(v: [u8; 16]) -> Weighed = wide(of_8(v));
        tapped(v: [Weighed; 8], by: Taps) -> [u8; 16] = {
            let sum = |h: usize| {
                let mut sum = _mm_mullo_epi16(v[0][h], by[0]);
                for i in 1..8 {
                    sum = _mm_add_epi16(sum, _mm_mullo_epi16(v[i][h], by[i]));
                }
                settled(sum)
            };
            get_8(_mm_packus_epi16(sum(0), sum(1)))
        };
        tapped_half(v: [Weighed; 8], by: Taps) -> [u8; 8] = {
            let mut sum = _mm_mullo_epi16(v[0][0], by[0]);
            for i in 1..8 {
                sum = _mm_add_epi16(sum, _mm_mullo_epi16(v[i][0], by[i]));
            }
            bytes(settled(sum))
        };
        places(v: &[u8; 24]) -> [Weighed; 8] = [0, 1, 2, 3, 4, 5, 6, 7]
            .map(|i: usize| wide(_mm_loadu_si128(v[i..i + 16].as_ptr().cast())));
        places_half(v: &[u8; 16]) -> [Weighed; 8] = {
            let zero = _mm_setzero_si128();
            [0, 1, 2, 3, 4, 5, 6, 7].map(|i: usize| {
                let v = _mm_loadl_epi64(v[i..i + 8].as_ptr().cast());
                [_mm_unpacklo_epi8(v, zero), zero]
            })
        };
        tapped_along(v: &[u8; 24], by: Taps) -> [u8; 16] = tapped(places(v), by);
        tapped_along_half(v: &[u8; 16], by: Taps) -> [u8; 8] = tapped_half(places_half(v), by);
    }
}

#[cfg(all(target_arch = "arm", target_endian = "little"))]
mod arm;
#[cfg(all(target_arch = "arm", target_endian = "little"))]
use arm as imp;
#[cfg(not(any(
    all(target_arch = "aarch64", target_endian = "little"),
    all(target_arch = "arm", target_endian = "little"),
    target_arch = "x86_64"
)))]
use plain as imp;

/// One number after the other: what the instructions above are to give, too.
#[cfg_attr(
    any(
        all(target_arch = "aarch64", target_endian = "little"),
        all(target_arch = "arm", target_endian = "little"),
        target_arch = "x86_64"
    ),
    cfg(test),
    // (Some are the same as others here, and need no test of their own.)
    allow(dead_code)
)]
mod plain {
    pub(super) type I16x8 = [i16; 8];
    pub(super) type I32x4 = [i32; 4];
    pub(super) type Pair = [i16; 2];
    pub(super) type Times = u8;
    pub(super) type Taps = [i16; 8];
    pub(super) type U8x16 = [u8; 16];
    pub(super) type Weighed = [u8; 16];
    pub(super) type Tap = i16;

    #[inline(always)]
    pub(super) fn tap(by: i8) -> Tap {
        i16::from(by)
    }
    #[inline(always)]
    pub(super) fn sums<const N: usize>(from: [Weighed; N], by: [Tap; N]) -> [I16x8; 2] {
        let other = from.map(|v| std::array::from_fn(|i| v[(i + 8) % 16]));
        [sums_half(from, by), sums_half(other, by)]
    }
    #[inline(always)]
    pub(super) fn sums_half<const N: usize>(from: [Weighed; N], by: [Tap; N]) -> I16x8 {
        let mut sums = [-8192i16; 8];
        for (v, by) in from.iter().zip(by) {
            for (sum, v) in sums.iter_mut().zip(v) {
                *sum = sum.wrapping_add(i16::from(*v).wrapping_mul(by));
            }
        }
        sums
    }
    #[inline(always)]
    pub(super) fn upper<const BY: i32>(v: I16x8) -> I16x8 {
        v.map(|v| ((i32::from(v) * BY) >> 16) as i16)
    }
    #[inline(always)]
    pub(super) fn rounded_by<const N: i32>(v: I16x8) -> I16x8 {
        v.map(|v| v.wrapping_add(1 << (N - 1)) >> N)
    }
    #[inline(always)]
    pub(super) fn wide(v: U8x16) -> [I16x8; 2] {
        [0, 8].map(|from| std::array::from_fn(|i| i16::from(v[from + i])))
    }
    #[inline(always)]
    pub(super) fn wide_sums(a: U8x16, b: U8x16) -> [I16x8; 2] {
        let (a, b) = (wide(a), wide(b));
        [0, 1].map(|half| std::array::from_fn(|i| a[half][i] + b[half][i]))
    }
    #[inline(always)]
    pub(super) fn own_sums(line: &[u8; 16], by: [&[i8; 8]; 8]) -> I16x8 {
        std::array::from_fn(|i| {
            let each = line[i..i + 8].iter().zip(by[i]);
            let sum: i32 = each.map(|(v, by)| i32::from(*v) * i32::from(*by)).sum();
            (sum - 128 * 128) as i16
        })
    }
    #[inline(always)]
    pub(super) fn own_sums_16(line: &[i16; 16], by: [&[i8; 8]; 8]) -> [I32x4; 2] {
        [0, 4].map(|from| {
            std::array::from_fn(|i| {
                let i = from + i;
                let each = line[i..i + 8].iter().zip(by[i]);
                each.map(|(v, by)| i32::from(*v) * i32::from(*by)).sum()
            })
        })
    }
    #[inline(always)]
    pub(super) fn own_sums_down(rows: [I16x8; 8], by: [&[i8; 8]; 8]) -> [I32x4; 2] {
        [0, 4].map(|from| {
            std::array::from_fn(|i| {
                let i = from + i;
                let each = rows.iter().zip(by[i]);
                each.map(|(row, by)| i32::from(row[i]) * i32::from(*by))
                    .sum()
            })
        })
    }
    #[inline(always)]
    pub(super) fn parts_of_range(
        odds: &[u16; 8],
        range: u16,
        value: u16,
        least: &[u16; 8],
    ) -> ([u16; 8], I16x8) {
        let one = |i: usize| {
            let part = (u32::from(range >> 8) * u32::from(odds[i] >> 6)) >> 1;
            part as u16 + least[i]
        };
        let parts = std::array::from_fn(one);
        (parts, parts.map(|part| -i16::from(part > value)))
    }
    #[inline(always)]
    pub(super) fn first_chosen(which: I16x8) -> usize {
        which.iter().take_while(|v| **v != 0).count()
    }
    #[inline(always)]
    pub(super) fn followed(odds: &[u16; 8], which: I16x8, rate: u32) -> [u16; 8] {
        std::array::from_fn(|i| match which[i] {
            0 => odds[i] - (odds[i] >> rate),
            _ => odds[i] + ((32768 - odds[i]) >> rate),
        })
    }
    #[inline(always)]
    pub(super) fn four_followed(odds: &[u16; 4], up: usize, rate: u32) -> [u16; 4] {
        std::array::from_fn(|i| match i < up & 3 {
            false => odds[i] - (odds[i] >> rate),
            true => odds[i] + ((32768 - odds[i]) >> rate),
        })
    }
    #[inline(always)]
    pub(super) fn moved_up(both: [I16x8; 2]) -> [u8; 16] {
        std::array::from_fn(|i| both[i / 8][i % 8].saturating_add(128).clamp(0, 255) as u8)
    }
    #[inline(always)]
    pub(super) fn settled_by<const N: i32>(sums: [I16x8; 2]) -> [u8; 16] {
        let more = (128 << N) + (1 << N >> 1);
        std::array::from_fn(|i| (sums[i / 8][i % 8].saturating_add(more) >> N).clamp(0, 255) as u8)
    }
    #[inline(always)]
    fn each<A: Copy, B: Copy + Default, const N: usize>(
        a: [A; N],
        b: [A; N],
        of: impl Fn(A, A) -> B,
    ) -> [B; N] {
        let mut out = [B::default(); N];
        for i in 0..N {
            out[i] = of(a[i], b[i]);
        }
        out
    }
    /// The numbers of both that stand at the places.
    #[inline(always)]
    fn mix(a: I16x8, b: I16x8, from: [usize; 8]) -> I16x8 {
        from.map(|i| if i < 8 { a[i] } else { b[i - 8] })
    }
    macro_rules! plain {
        ($($name:ident ($($arg:ident: $of:ty),*) -> $out:ty = $body:expr;)+) => {$(
            #[inline(always)]
            pub(super) fn $name($($arg: $of),*) -> $out {
                $body
            }
        )+};
    }
    plain! {
        all(v: i16) -> I16x8 = [v; 8];
        of(v: [i16; 8]) -> I16x8 = v;
        get(v: I16x8) -> [i16; 8] = v;
        of_bytes(v: [u8; 8]) -> I16x8 = v.map(i16::from);
        bytes(v: I16x8) -> [u8; 8] = v.map(|v| v.clamp(0, 255) as u8);
        add(a: I16x8, b: I16x8) -> I16x8 = each(a, b, i16::wrapping_add);
        sub(a: I16x8, b: I16x8) -> I16x8 = each(a, b, i16::wrapping_sub);
        add_most(a: I16x8, b: I16x8) -> I16x8 = each(a, b, i16::saturating_add);
        sub_most(a: I16x8, b: I16x8) -> I16x8 = each(a, b, i16::saturating_sub);
        mul(a: I16x8, b: I16x8) -> I16x8 = each(a, b, i16::wrapping_mul);
        min(a: I16x8, b: I16x8) -> I16x8 = each(a, b, |a, b| if a < b { a } else { b });
        max(a: I16x8, b: I16x8) -> I16x8 = each(a, b, |a, b| if a > b { a } else { b });
        mean(a: I16x8, b: I16x8) -> I16x8 =
            each(a, b, |a, b| ((i32::from(a) + i32::from(b) + 1) >> 1) as i16);
        above(a: I16x8, b: I16x8) -> I16x8 =
            each(a, b, |a, b| (a as u16).saturating_sub(b as u16) as i16);
        away(a: I16x8, b: I16x8) -> I16x8 = each(a, b, |a, b| a.abs_diff(b) as i16);
        not_above(a: I16x8, b: I16x8) -> I16x8 = each(a, b, |a, b| -i16::from(a <= b));
        less(a: I16x8, b: I16x8) -> I16x8 = each(a, b, |a, b| -i16::from(a < b));
        and(a: I16x8, b: I16x8) -> I16x8 = each(a, b, |a, b| a & b);
        abs(v: I16x8) -> I16x8 = v.map(i16::wrapping_abs);
        choose(which: I16x8, a: I16x8, b: I16x8) -> I16x8 = {
            let (a, b) = (and(which, a), each(which, b, |w, b| !w & b));
            let mut out = [0; 8];
            for i in 0..8 {
                out[i] = a[i] | b[i];
            }
            out
        };
        mix_low(a: I16x8, b: I16x8) -> I16x8 = mix(a, b, [0, 8, 1, 9, 2, 10, 3, 11]);
        mix_high(a: I16x8, b: I16x8) -> I16x8 = mix(a, b, [4, 12, 5, 13, 6, 14, 7, 15]);
        mix_low_2(a: I16x8, b: I16x8) -> I16x8 = mix(a, b, [0, 1, 8, 9, 2, 3, 10, 11]);
        mix_high_2(a: I16x8, b: I16x8) -> I16x8 = mix(a, b, [4, 5, 12, 13, 6, 7, 14, 15]);
        mix_low_4(a: I16x8, b: I16x8) -> I16x8 = mix(a, b, [0, 1, 2, 3, 8, 9, 10, 11]);
        mix_high_4(a: I16x8, b: I16x8) -> I16x8 = mix(a, b, [4, 5, 6, 7, 12, 13, 14, 15]);
        first_of_four(v: I16x8) -> I16x8 = [v[0], v[0], v[0], v[0], v[4], v[4], v[4], v[4]];
        turned_in_four(v: I16x8) -> I16x8 = [v[3], v[2], v[1], v[0], v[7], v[6], v[5], v[4]];
        any(v: I16x8) -> bool = v.iter().fold(0, |any, v| any | v) != 0;
        pair(by: [i16; 2]) -> Pair = by;
        times(by: u8) -> Times = by;
        products(a: I16x8, b: I16x8, by: Pair) -> [I32x4; 2] = [0, 4].map(|from| {
            let mut out = [0; 4];
            for i in 0..4 {
                let one = i32::from(a[from + i]) * i32::from(by[0]);
                out[i] = one.wrapping_add(i32::from(b[from + i]) * i32::from(by[1]));
            }
            out
        });
        each_by(a: I16x8, by: I16x8, b: I16x8, rest: I16x8) -> [I32x4; 2] = [0, 4].map(|from| {
            std::array::from_fn(|i| {
                let i = from + i;
                i32::from(a[i]) * i32::from(by[i]) + i32::from(b[i]) * i32::from(rest[i])
            })
        });
        more_products(a: I16x8, b: I16x8, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] = {
            let [low, high] = products(a, b, by);
            [add_32(sums[0], low), add_32(sums[1], high)]
        };
        weighed_16(a: I16x8, b: I16x8, by: Pair) -> [I32x4; 2] = products(a, b, by);
        more_weighed_16(a: I16x8, b: I16x8, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] =
            more_products(a, b, by, sums);
        few_weighed(a: I16x8, b: I16x8, by: Pair) -> I32x4 = products(a, b, by)[0];
        more_few_weighed(a: I16x8, b: I16x8, by: Pair, sum: I32x4) -> I32x4 =
            add_32(sum, products(a, b, by)[0]);
        add_bytes(sum: I16x8, v: [u8; 8], by: Times) -> I16x8 =
            add(sum, v.map(|v| (u16::from(v) * u16::from(by)) as i16));
        sub_bytes(sum: I16x8, v: [u8; 8], by: Times) -> I16x8 =
            sub(sum, v.map(|v| (u16::from(v) * u16::from(by)) as i16));
        halves(v: [u8; 16]) -> [[u8; 8]; 2] =
            [std::array::from_fn(|i| v[i]), std::array::from_fn(|i| v[i + 8])];
        add_bytes_twice(sums: [I16x8; 2], v: [u8; 16], by: Times) -> [I16x8; 2] = {
            let [low, high] = halves(v);
            [add_bytes(sums[0], low, by), add_bytes(sums[1], high, by)]
        };
        sub_bytes_twice(sums: [I16x8; 2], v: [u8; 16], by: Times) -> [I16x8; 2] = {
            let [low, high] = halves(v);
            [sub_bytes(sums[0], low, by), sub_bytes(sums[1], high, by)]
        };
        rounded_up(v: I16x8, by: u32) -> I16x8 =
            v.map(|v| ((i32::from(v) + (1 << by >> 1)) >> by) as i16);
        rounded(v: I16x8, by: u32) -> I16x8 =
            v.map(|v| ((i32::from(v) + (1 << by >> 1)) >> by) as i16);
        moved_bytes(v: [u8; 16], others: [[u8; 16]; 2], by: [i8; 4]) -> [u8; 16] = {
            let mut out = v;
            for i in 0..16 {
                let sign = |other: u8| i16::from(v[i] > other) - i16::from(v[i] < other);
                let more = of_place(sign(others[0][i]) + sign(others[1][i]), by.map(i16::from));
                out[i] = (i16::from(v[i]) + more).clamp(0, 255) as u8;
            }
            out
        };
        by_place(v: I16x8, others: [I16x8; 2], by: [i16; 4]) -> I16x8 = {
            let mut out = [0; 8];
            for i in 0..8 {
                let sign = |other: i16| i16::from(v[i] > other) - i16::from(v[i] < other);
                out[i] = of_place(sign(others[0][i]) + sign(others[1][i]), by);
            }
            out
        };
        of_place(place: i16, by: [i16; 4]) -> i16 = {
            // (Without a table: so the compiler finds its way.)
            let at = |k: i16, by: i16| if place == k { by } else { 0 };
            at(-2, by[0]) | at(-1, by[1]) | at(1, by[2]) | at(2, by[3])
        };
        all_32(v: i32) -> I32x4 = [v; 4];
        of_32(v: [i32; 4]) -> I32x4 = v;
        get_32(v: I32x4) -> [i32; 4] = v;
        sums_32(v: [I32x4; 4]) -> I32x4 = v.map(|v| v.into_iter().fold(0, i32::wrapping_add));
        turned_32(v: [I32x4; 4]) -> [I32x4; 4] =
            std::array::from_fn(|y| std::array::from_fn(|x| v[x][y]));
        add_32(a: I32x4, b: I32x4) -> I32x4 = each(a, b, i32::wrapping_add);
        sub_32(a: I32x4, b: I32x4) -> I32x4 = each(a, b, i32::wrapping_sub);
        down_32(v: I32x4, by: u32) -> I32x4 = v.map(|v| v >> by);
        narrow(a: I32x4, b: I32x4) -> I16x8 = {
            let mut out = [0; 8];
            for i in 0..4 {
                (out[i], out[i + 4]) = (nearest(a[i]), nearest(b[i]));
            }
            out
        };
    }
    /// The same as numbers with a sign.
    #[inline(always)]
    fn signed(a: U8x16, b: U8x16, of: impl Fn(i8, i8) -> i8) -> U8x16 {
        each(a, b, |a, b| of(a as i8, b as i8) as u8)
    }
    plain! {
        means(a: [u8; 8], b: [u8; 8]) -> [u8; 8] =
            each(a, b, |a, b| ((u16::from(a) + u16::from(b) + 1) >> 1) as u8);
        all_8(v: u8) -> U8x16 = [v; 16];
        halves_8(v: [&[u8; 8]; 2]) -> U8x16 = std::array::from_fn(|i| v[i / 8][i % 8]);
        of_8(v: [u8; 16]) -> U8x16 = v;
        get_8(v: U8x16) -> [u8; 16] = v;
        of_words(v: [u32; 4]) -> U8x16 = {
            let bytes = v.map(u32::to_ne_bytes);
            std::array::from_fn(|i| bytes[i / 4][i % 4])
        };
        words(v: U8x16) -> [u32; 4] =
            std::array::from_fn(|i| u32::from_ne_bytes(std::array::from_fn(|k| v[4 * i + k])));
        twos(v: U8x16) -> [u16; 8] =
            std::array::from_fn(|i| u16::from_ne_bytes([v[2 * i], v[2 * i + 1]]));
        apart(a: U8x16, b: U8x16) -> U8x16 = each(a, b, u8::abs_diff);
        max_8(a: U8x16, b: U8x16) -> U8x16 = each(a, b, |a, b| if a > b { a } else { b });
        min_8(a: U8x16, b: U8x16) -> U8x16 = each(a, b, |a, b| if a < b { a } else { b });
        above_8(a: U8x16, b: U8x16) -> U8x16 = each(a, b, u8::saturating_sub);
        unlike_8(a: U8x16, b: U8x16) -> U8x16 = each(a, b, |a, b| a ^ b);
        down_by_8(v: U8x16, by: u32) -> U8x16 = v.map(|v| v >> by);
        down_by(v: I16x8, by: u32) -> I16x8 = v.map(|v| v >> by);
        add_most_8(a: U8x16, b: U8x16) -> U8x16 = each(a, b, u8::saturating_add);
        up_to(a: U8x16, b: U8x16) -> U8x16 = each(a, b, |a, b| u8::from(a <= b).wrapping_neg());
        and_8(a: U8x16, b: U8x16) -> U8x16 = each(a, b, |a, b| a & b);
        and_not(a: U8x16, b: U8x16) -> U8x16 = each(a, b, |a, b| a & !b);
        mix_low_8(a: U8x16, b: U8x16) -> U8x16 =
            std::array::from_fn(|i| if i % 2 == 0 { a[i / 2] } else { b[i / 2] });
        mix_high_8(a: U8x16, b: U8x16) -> U8x16 =
            std::array::from_fn(|i| if i % 2 == 0 { a[8 + i / 2] } else { b[8 + i / 2] });
        evens(a: U8x16, b: U8x16) -> U8x16 =
            std::array::from_fn(|i| if i < 8 { a[2 * i] } else { b[2 * i - 16] });
        odds(a: U8x16, b: U8x16) -> U8x16 =
            std::array::from_fn(|i| if i < 8 { a[2 * i + 1] } else { b[2 * i - 15] });
        add_signed(a: U8x16, b: U8x16) -> U8x16 = signed(a, b, i8::saturating_add);
        sub_signed(a: U8x16, b: U8x16) -> U8x16 = signed(a, b, i8::saturating_sub);
        add_8(a: U8x16, b: U8x16) -> U8x16 = each(a, b, u8::wrapping_add);
        sub_8(a: U8x16, b: U8x16) -> U8x16 = each(a, b, u8::wrapping_sub);
        half_sum(a: U8x16, b: U8x16) -> U8x16 =
            signed(a, b, |a, b| ((i16::from(a) + i16::from(b)) >> 1) as i8);
        mean_8(a: U8x16, b: U8x16) -> U8x16 =
            each(a, b, |a, b| ((u16::from(a) + u16::from(b) + 1) >> 1) as u8);
        mean_down_8(a: U8x16, b: U8x16) -> U8x16 =
            each(a, b, |a, b| ((u16::from(a) + u16::from(b)) >> 1) as u8);
        around_half(v: U8x16) -> U8x16 = v.map(|v| v ^ 128);
        half_8(v: U8x16) -> U8x16 = v.map(|v| v >> 1);
        any_8(v: U8x16) -> bool = v.iter().fold(0, |any, v| any | v) != 0;
        choose_8(which: U8x16, a: U8x16, b: U8x16) -> U8x16 = {
            let (a, b) = (and_8(which, a), and_not(b, which));
            each(a, b, |a, b| a | b)
        };
    }
    #[inline(always)]
    pub(super) fn down_signed<const N: i32>(v: U8x16) -> U8x16 {
        v.map(|v| (v as i8 >> N) as u8)
    }
    #[inline(always)]
    pub(super) fn few_within<const N: i32>(a: I32x4, top: I16x8) -> I16x8 {
        narrow_within::<N>(a, a, top)
    }
    #[inline(always)]
    pub(super) fn narrow_within<const N: i32>(a: I32x4, b: I32x4, top: I16x8) -> I16x8 {
        min(max(narrow_rounded::<N>(a, b), [0; 8]), top)
    }
    pub(super) fn narrow_down<const N: i32>(a: I32x4, b: I32x4) -> I16x8 {
        narrow(a.map(|v| v >> N), b.map(|v| v >> N))
    }
    #[inline(always)]
    pub(super) fn narrow_rounded<const N: i32>(a: I32x4, b: I32x4) -> I16x8 {
        let [a, b] = [a, b].map(|v| v.map(|v| v.wrapping_add(1 << (N - 1)) >> N));
        narrow(a, b)
    }
    #[inline(always)]
    pub(super) fn taps(by: &[i16; 8]) -> Taps {
        *by
    }
    #[inline(always)]
    pub(super) fn weighed(v: [u8; 16]) -> Weighed {
        v
    }
    #[inline(always)]
    pub(super) fn tapped_half(v: [Weighed; 8], by: Taps) -> [u8; 8] {
        // (Less 128 for each byte, as 16 bits hold it.)
        let mut sums = [64 - 128 * 128; 8];
        for (v, by) in v.iter().zip(by) {
            for (sum, v) in sums.iter_mut().zip(v) {
                *sum = i16::wrapping_add(*sum, i16::from(*v).wrapping_mul(by));
            }
        }
        sums.map(|sum| ((sum >> 7) + 128).clamp(0, 255) as u8)
    }
    #[inline(always)]
    pub(super) fn tapped(v: [Weighed; 8], by: Taps) -> [u8; 16] {
        let mut out = [0; 16];
        out[..8].copy_from_slice(&tapped_half(v, by));
        let rest = v.map(|v| std::array::from_fn(|i| v[(i + 8) % 16]));
        out[8..].copy_from_slice(&tapped_half(rest, by));
        out
    }
    #[inline(always)]
    pub(super) fn places(v: &[u8; 24]) -> [Weighed; 8] {
        std::array::from_fn(|k| std::array::from_fn(|i| v[k + i]))
    }
    #[inline(always)]
    pub(super) fn places_half(v: &[u8; 16]) -> [Weighed; 8] {
        std::array::from_fn(|k| std::array::from_fn(|i| v[(k + i) % 16]))
    }
    #[inline(always)]
    pub(super) fn tapped_along(v: &[u8; 24], by: Taps) -> [u8; 16] {
        tapped(places(v), by)
    }
    #[inline(always)]
    pub(super) fn tapped_along_half(v: &[u8; 16], by: Taps) -> [u8; 8] {
        tapped_half(places_half(v), by)
    }
    #[inline(always)]
    pub(super) fn rounded_bytes<const N: i32>(v: I16x8) -> [u8; 8] {
        v.map(|v| ((i32::from(v) + (1 << (N - 1))) >> N).clamp(0, 255) as u8)
    }
    #[inline(always)]
    pub(super) fn both_rounded<const N: i32>(both: [I16x8; 2]) -> [u8; 16] {
        let [low, high] = both.map(rounded_bytes::<N>);
        std::array::from_fn(|i| if i < 8 { low[i] } else { high[i - 8] })
    }
    #[inline(always)]
    pub(super) fn up<const N: i32>(v: I16x8) -> I16x8 {
        v.map(|v| v << N)
    }
    #[inline(always)]
    pub(super) fn down<const N: i32>(v: I16x8) -> I16x8 {
        v.map(|v| v >> N)
    }
    #[inline(always)]
    pub(super) fn down_unsigned<const N: i32>(v: I16x8) -> I16x8 {
        v.map(|v| (v as u16 >> N) as i16)
    }
    #[inline(always)]
    pub(super) fn slide<const N: i32>(a: I16x8, b: I16x8) -> I16x8 {
        mix(a, b, std::array::from_fn(|i| i + 8 - N as usize))
    }
    #[inline(always)]
    fn nearest(v: i32) -> i16 {
        v.clamp(-32768, 32767) as i16
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The processor's instructions do what is written out beside them.
    #[test]
    fn eight_at_once_are_as_one_by_one() {
        let mut rng = Rng(5);
        for round in 0..2000 {
            // (Often at the ends, where numbers no longer fit.)
            let mut some = || -> [i16; 8] {
                std::array::from_fn(|_| match rng.below(5) {
                    0 => i16::MIN,
                    1 => i16::MAX,
                    2 => rng.below(300) as i16 - 20,
                    _ => rng.next() as i16,
                })
            };
            let (a, b, c) = (some(), some(), some());
            let (va, vb, vc) = (I16x8::of(a), I16x8::of(b), I16x8::of(c));
            assert_eq!(va.get(), plain::get(plain::of(a)));
            assert_eq!(I16x8::all(a[0]).get(), plain::all(a[0]));
            macro_rules! same {
                ($($name:ident)+) => {$(
                    assert_eq!(va.$name(vb).get(), plain::$name(a, b), stringify!($name));
                )+};
            }
            same! { add sub add_most sub_most mul min max above away not_above less and }
            same! { mix_low mix_high mix_low_2 mix_high_2 mix_low_4 mix_high_4 }
            assert_eq!(va.abs().get(), plain::abs(a));
            assert_eq!(va.first_of_four().get(), plain::first_of_four(a));
            assert_eq!(va.turned_in_four().get(), plain::turned_in_four(a));
            assert!(va.any() && plain::any(a));
            let mut one = [0; 8];
            assert!(!I16x8::of(one).any() && !plain::any(one));
            one[a[0] as usize % 8] = b[0];
            assert_eq!(I16x8::of(one).any(), b[0] != 0);
            assert_eq!(va.up::<7>().get(), plain::up::<7>(a));
            assert_eq!(va.upper::<20091>().get(), plain::upper::<20091>(a));
            assert_eq!(va.upper::<35468>().get(), plain::upper::<35468>(a));
            assert_eq!(va.down::<3>().get(), plain::down::<3>(a));
            assert_eq!(va.down_by(5).get(), plain::down_by(a, 5));
            macro_rules! slides {
                ($($by:literal)+) => {$(
                    assert_eq!(va.slide::<$by>(vb).get(), plain::slide::<$by>(a, b), "{}", $by);
                )+};
            }
            slides! { 1 2 3 4 5 6 7 }
            let unsigned = va.down_unsigned::<3>().get();
            assert_eq!(unsigned, plain::down_unsigned::<3>(a));
            assert_eq!(va.bytes(), plain::bytes(a));
            assert_eq!(
                I16x8::of_bytes(plain::bytes(a)).get(),
                plain::of_bytes(plain::bytes(a))
            );
            let [one, other] = [a, b].map(plain::abs).map(|v| plain::max(v, [0; 8]));
            let mean = I16x8::of(one).mean(I16x8::of(other)).get();
            assert_eq!(mean, plain::mean(one, other));
            let which = plain::less(a, b);
            let chosen = I16x8::of(which).choose(vb, vc).get();
            assert_eq!(chosen, plain::choose(which, b, c));
            assert_eq!(va.rounded_bytes::<7>(), plain::rounded_bytes::<7>(a));
            let both = I16x8::both_rounded::<5>([va, vb]);
            assert_eq!(both, plain::both_rounded::<5>([a, b]));
            let least = plain::min(a, [i16::MAX - 16; 8]);
            assert_eq!(I16x8::of(least).rounded(5).get(), plain::rounded(least, 5));
            for by in 0..6 {
                assert_eq!(va.rounded_up(by).get(), plain::rounded_up(a, by), "{by}");
            }
            let by = [c[0], c[1]];
            let pair = Pair::of(by);
            let by = plain::pair(by);
            let (sums, right) = (va.products(vb, pair), plain::products(a, b, by));
            let (twice, both) = (
                vc.more_products(va, pair, sums),
                plain::more_products(c, a, by, right),
            );
            assert_eq!(
                twice[0].narrow(twice[1]).get(),
                plain::narrow(both[0], both[1])
            );
            let twice = vc.more_weighed(va, pair, va.weighed(vb, pair));
            assert_eq!(
                twice[0].narrow(twice[1]).get(),
                plain::narrow(both[0], both[1])
            );
            let few = vc.more_few_weighed(va, pair, va.few_weighed(vb, pair));
            assert_eq!(
                few.narrow(few).get()[..4],
                plain::narrow(both[0], both[0])[..4]
            );
            let bytes: [u8; 16] = std::array::from_fn(|i| b[i / 2].to_ne_bytes()[i % 2]);
            let (half, by) = (plain::halves(bytes)[0], c[3] as u8);
            let (times, by) = (Times::of(by), plain::times(by));
            assert_eq!(
                va.add_bytes(half, times).get(),
                plain::add_bytes(a, half, by)
            );
            assert_eq!(
                va.sub_bytes(half, times).get(),
                plain::sub_bytes(a, half, by)
            );
            let made = I16x8::add_bytes_twice([va, vc], bytes, times).map(I16x8::get);
            assert_eq!(made, plain::add_bytes_twice([a, c], bytes, by));
            let made = I16x8::sub_bytes_twice([va, vc], bytes, times).map(I16x8::get);
            assert_eq!(made, plain::sub_bytes_twice([a, c], bytes, by));
            let quarter = |sums: [I32x4; 2]| sums.map(|sum| sum.down(1));
            let [low, high] = quarter(sums);
            let quarter = right.map(|sum| plain::down_32(sum, 1));
            assert_eq!(
                low.narrow_rounded::<14>(high).get(),
                plain::narrow_rounded::<14>(quarter[0], quarter[1])
            );
            assert_eq!(
                low.narrow_down::<20>(high).get(),
                plain::narrow_down::<20>(quarter[0], quarter[1])
            );
            let top = [1 << (10 + round % 5); 8];
            assert_eq!(
                low.few_within::<7>(I16x8::of(top)).get()[..4],
                plain::few_within::<7>(quarter[0], top)[..4]
            );
            assert_eq!(
                low.narrow_within::<7>(high, I16x8::of(top)).get(),
                plain::narrow_within::<7>(quarter[0], quarter[1], top)
            );
            let four = [low, high, sums[0], sums[1]].map(|v| imp::get_32(v.0));
            let lanes = four.map(I32x4::of);
            assert_eq!(I32x4::sums_of(lanes), plain::sums_32(four));
            let turned = I32x4::turned(lanes).map(|v| imp::get_32(v.0));
            assert_eq!(turned, plain::turned_32(four));
            let times = imp::get_32(lanes[0].times(four[1]).0);
            assert_eq!(
                times,
                std::array::from_fn(|i| four[0][i].wrapping_mul(four[1][i]))
            );
            let more = I32x4::all(i32::from(c[2]));
            for down in [0, 7, 12] {
                let made = sums.map(|sum| sum.add(more).down(down));
                let right = right.map(|sum| {
                    plain::down_32(plain::add_32(sum, plain::all_32(i32::from(c[2]))), down)
                });
                assert_eq!(
                    made[0].narrow(made[1]).get(),
                    plain::narrow(right[0], right[1])
                );
                let less = made[0].sub(made[1]).narrow(made[1]).get();
                assert_eq!(
                    less,
                    plain::narrow(plain::sub_32(right[0], right[1]), right[1])
                );
            }
        }
        for _ in 0..2000 {
            let mut some = || -> [u8; 16] {
                std::array::from_fn(|_| match rng.below(5) {
                    0 => [0, 127, 128, 255][rng.below(4)],
                    1 => 100 + rng.below(3) as u8,
                    _ => rng.next() as u8,
                })
            };
            let (a, b, c) = (some(), some(), some());
            let (va, vb, vc) = (U8x16::of(a), U8x16::of(b), U8x16::of(c));
            macro_rules! same {
                ($($name:ident)+) => {$(
                    assert_eq!(va.$name(vb).get(), plain::$name(a, b), stringify!($name));
                )+};
            }
            same! { apart max_8 min_8 above_8 unlike_8 add_most_8 up_to and_8 and_not }
            same! { mix_low_8 mix_high_8 evens odds }
            same! { add_signed sub_signed add_8 sub_8 half_sum mean_8 mean_down_8 }
            // (Six weights as the filters between samples have them.)
            let by = [[1, -7, 38, 38, -7, 1], [-1, 7, 26, 26, 7, -1]][usize::from(c[0] % 2)];
            let from = [a, b, c, b, a, c];
            let (sums, right) = (
                Weighed::sums(from.map(Weighed::of), &by.map(Tap::of)),
                plain::sums(from, by.map(plain::tap)),
            );
            assert_eq!(sums.map(I16x8::get), right);
            let half = Weighed::sums_half(from.map(Weighed::of), &by.map(Tap::of));
            assert_eq!(half.get(), right[0]);
            assert_eq!(I16x8::settled::<6>(sums), plain::settled_by::<6>(right));
            assert_eq!(I16x8::settled::<5>(sums), plain::settled_by::<5>(right));
            // (Odds as symbols have them: each no larger than the one before.)
            let mut odds: [u16; 8] = std::array::from_fn(|_| rng.next() as u16 >> 1);
            odds.sort_by(|a, b| b.cmp(a));
            let least = [28, 24, 20, 16, 12, 8, 4, 0];
            let (range, value) = (1 << 15 | rng.next() as u16, rng.next() as u16);
            let (parts, above) = parts_of_range(&odds, range, value, &least);
            let (own, which) = plain::parts_of_range(&odds, range, value, &least);
            assert_eq!((parts, above.get()), (own, which));
            assert_eq!(first_chosen(above), plain::first_chosen(which));
            let rate = 4 + u32::from(a[1] % 4);
            assert_eq!(
                followed(&odds, above, rate),
                plain::followed(&odds, which, rate)
            );
            let four = odds.first_chunk().expect("four");
            let up = usize::from(a[0] % 4);
            assert_eq!(
                four_followed(four, up, rate),
                plain::four_followed(four, up, rate)
            );
            // (Weights of a warp's filters, of which no sum of bytes is too large.)
            const OWN: [[i8; 8]; 4] = [
                [-2, 8, -21, 79, 79, -21, 8, -2],
                [0, 0, 0, 1, 127, 0, 0, 0],
                [0, 0, 3, -14, 114, 32, -10, 3],
                [0, 127, 1, 0, 0, 0, 0, 0],
            ];
            let by: [&[i8; 8]; 8] = std::array::from_fn(|i| &OWN[usize::from(c[i] % 4)]);
            assert_eq!(Weighed::own_sums(&a, by).get(), plain::own_sums(&a, by));
            let deep: [i16; 16] = std::array::from_fn(|i| (rng.next() as i16) >> (i % 3));
            let four = |v: [I32x4; 2]| v[0].narrow_rounded::<9>(v[1]).get();
            let plainly = |v: [[i32; 4]; 2]| plain::narrow_rounded::<9>(v[0], v[1]);
            assert_eq!(
                four(I16x8::own_sums(&deep, by)),
                plainly(plain::own_sums_16(&deep, by))
            );
            let rows: [[i16; 8]; 8] =
                std::array::from_fn(|_| std::array::from_fn(|_| rng.next() as i16));
            assert_eq!(
                four(I16x8::own_sums_down(rows.map(I16x8::of), by)),
                plainly(plain::own_sums_down(rows, by))
            );
            let small = right.map(|v| v.map(|v| v >> 5));
            assert_eq!(
                I16x8::moved_up(small.map(I16x8::of)),
                plain::moved_up(small)
            );
            let row: [u8; 24] = std::array::from_fn(|i| if i < 16 { a[i] } else { b[i - 16] });
            for k in 0..8 {
                let one = [Tap::of(64)];
                let from: [u8; 16] = std::array::from_fn(|i| row[k + i]);
                let right = plain::sums([from], [64]);
                assert_eq!(
                    Weighed::sums([Weighed::places(&row)[k]], &one).map(I16x8::get),
                    right
                );
                let half = Weighed::sums_half([Weighed::places_half(&a)[k]], &one).get();
                assert_eq!(half[..8 - k], right[0][..8 - k]);
            }
            assert_eq!(
                sums[0].rounded_by::<2>().get(),
                plain::rounded_by::<2>(right[0])
            );
            assert_eq!(U8x16::all(a[0]).get(), plain::all_8(a[0]));
            assert_eq!(U8x16::of(a).wide().map(I16x8::get), plain::wide(a));
            let sums = U8x16::of(a).wide_sums(U8x16::of(b)).map(I16x8::get);
            assert_eq!(sums, plain::wide_sums(a, b));
            let (one, other) = (plain::halves(a), plain::halves(b));
            let both = [&one[0], &other[1]];
            assert_eq!(
                means_of_bytes(one[0], other[0]),
                plain::means(one[0], other[0])
            );
            assert_eq!(U8x16::halves(both).get(), plain::halves_8(both));
            assert_eq!(va.around_half().get(), plain::around_half(a));
            assert_eq!(va.half().get(), plain::half_8(a));
            assert_eq!(va.down_signed::<3>().get(), plain::down_signed::<3>(a));
            assert_eq!(va.down_signed::<1>().get(), plain::down_signed::<1>(a));
            let mut one = [0; 16];
            assert!(!U8x16::of(one).any() && !plain::any_8(one));
            one[usize::from(a[0]) % 16] = 255;
            assert!(U8x16::of(one).any() && plain::any_8(one));
            let which = plain::up_to(a, b);
            let chosen = U8x16::of(which).choose(vb, vc).get();
            assert_eq!(chosen, plain::choose_8(which, b, c));
            let rows: [[u8; 8]; 16] =
                std::array::from_fn(|y| std::array::from_fn(|x| a[(x + y) % 16] ^ b[y] ^ c[x]));
            let columns = columns_of(rows);
            for (x, column) in columns.iter().enumerate() {
                assert!(column.get().iter().zip(rows).all(|(v, row)| *v == row[x]));
            }
            assert_eq!(rows_of(columns), rows);
            let three = threes_of([columns[0], columns[1], columns[2]]);
            assert!(three
                .chunks(3)
                .zip(rows)
                .all(|(three, row)| *three == row[..3]));
        }
        for _ in 0..2000 {
            // (Often alike, or nearly.)
            let mut some = |ends: bool| -> [u8; 16] {
                std::array::from_fn(|_| match rng.below(4) {
                    0 if ends => 0,
                    1 if ends => 255,
                    _ => 100 + rng.below(3) as u8,
                })
            };
            let (v, others) = (some(true), [some(true), some(false)]);
            let by = [0, 1, 2, 3].map(|_| rng.below(41) as i8 - 20);
            assert_eq!(
                moved_bytes(v, others, by),
                plain::moved_bytes(v, others, by)
            );
            let wide = |v: [u8; 16]| -> [i16; 8] { std::array::from_fn(|i| i16::from(v[i]) << 6) };
            let (v, others, by) = (wide(v), others.map(wide), by.map(|by| i16::from(by) << 4));
            let made = moved(I16x8::of(v), others.map(I16x8::of), by, 16383).get();
            let right = plain::add(v, plain::by_place(v, others, by));
            assert_eq!(made, right.map(|v| v.clamp(0, 16383)));
        }
        for by in [
            [-4, 11, -23, 80, 80, -23, 11, -4],
            [-3, -1, 32, 64, 38, 1, -3, 0],
            [0, 0, 0, 64, 64, 0, 0, 0],
            [0, 1, -3, 8, 127, -7, 3, -1],
        ] {
            let taps = Taps::of(&by);
            for _ in 0..500 {
                // (Often those that make the largest sums, and the least.)
                let kind = rng.below(4);
                let v: [[u8; 16]; 8] = std::array::from_fn(|i| {
                    std::array::from_fn(|_| match (kind, by[i] > 0) {
                        (0, more) => {
                            if more {
                                255
                            } else {
                                0
                            }
                        }
                        (1, more) => {
                            if more {
                                0
                            } else {
                                255
                            }
                        }
                        _ => rng.next() as u8,
                    })
                });
                let right: [u8; 16] = std::array::from_fn(|k| {
                    let each = v.iter().zip(by);
                    let sum: i32 = each.map(|(v, by)| i32::from(v[k]) * i32::from(by)).sum();
                    ((sum + 64) >> 7).clamp(0, 255) as u8
                });
                let lines = v.map(Weighed::of);
                assert_eq!(taps.down(&lines), right);
                assert_eq!(taps.down_half(&lines), right[..8]);
                assert_eq!(plain::tapped(v, plain::taps(&by)), right);
                let line: [u8; 24] = std::array::from_fn(|i| match kind {
                    0 | 1 => v[i % 8][0],
                    _ => rng.next() as u8,
                });
                let right: [u8; 16] = std::array::from_fn(|k| {
                    let each = line[k..].iter().zip(by);
                    let sum: i32 = each.map(|(v, by)| i32::from(*v) * i32::from(by)).sum();
                    ((sum + 64) >> 7).clamp(0, 255) as u8
                });
                assert_eq!(taps.along(&line), right);
                assert_eq!(plain::tapped_along(&line, plain::taps(&by)), right);
                let half = line.first_chunk().unwrap();
                assert_eq!(taps.along_half(half), right[..8]);
                assert_eq!(plain::tapped_along_half(half, plain::taps(&by)), right[..8]);
            }
        }
        let rows: [[i16; 8]; 8] =
            std::array::from_fn(|y| std::array::from_fn(|x| (y * 8 + x) as i16));
        let columns = turned(rows.map(I16x8::of)).map(I16x8::get);
        assert!((0..64).all(|i| columns[i % 8][i / 8] == rows[i / 8][i % 8]));
    }
}
