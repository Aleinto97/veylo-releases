//! How a processor makes the sums that take most of a film's time: those of samples from between the
//! samples of other pictures. Every one makes them eight at a time ([`super::lanes`]); PCs since 2013
//! have registers twice as wide, which a program may use after it has asked for them ([`Avx2`]).

use super::bands::Sample;
use super::lanes::{
    for_each_of, moved, moved_bytes, I16x8, Pair, Tap, Taps, Times, U8x16, Weighed,
};

/// `E` times eight numbers, one or two times.
pub(super) type Eights<T, const E: usize> = [[T; 8]; E];

/// The ways of a processor. Whoever has one of these may go them.
pub(super) trait Kit: Copy + 'static {
    /// Weights of `N` bytes, or of `N` numbers, as the processor wants them: an even number, eight at
    /// most. They are made once for all the lines of a block.
    type OfBytes<const N: usize>: Copy;
    type OfNumbers<const N: usize>: Copy + Send;
    /// The signs take turns, as those of any filter between two samples do: the two weights in the
    /// middle are not below zero, those beside them not above it, and so on.
    fn of_bytes<const N: usize>(self, by: &[i16; N]) -> Self::OfBytes<N>;
    fn of_numbers<const N: usize>(self, by: &[i16; N]) -> Self::OfNumbers<N>;
    /// Sums of `N` bytes, each times its weight, which 16 bits hold.
    fn weigh_bytes<const N: usize, const E: usize>(
        self,
        from: [&Eights<u8, E>; N],
        by: &Self::OfBytes<N>,
    ) -> Eights<i16, E>;
    /// Sums of `N` numbers, each times its weight, divided by `2^down`.
    fn weigh<const N: usize, const E: usize>(
        self,
        from: [Eights<i16, E>; N],
        by: &Self::OfNumbers<N>,
        down: u32,
    ) -> Eights<i16, E>;
    /// The sum of two divided by `2^6` or `2^7` (`down`) and rounded: the nearest byte.
    fn settle_bytes<const E: usize>(
        self,
        v: Eights<i16, E>,
        other: Eights<i16, E>,
        down: u32,
    ) -> Eights<u8, E>;
    /// The same with numbers from 0 to `top`.
    fn settle<const E: usize>(
        self,
        v: Eights<i16, E>,
        other: Eights<i16, E>,
        down: u32,
        top: i16,
    ) -> Eights<i16, E>;
    /// Eight weights of bytes that come to 128 together.
    type Taps: Copy + Send;
    fn taps(self, by: &[i16; 8]) -> Self::Taps;
    /// Sums of eight bytes in a row, each times its weight, divided by 128 and rounded: the nearest
    /// bytes, from each of the first `E` times eight places of the line on. (It has eight more.) `FEW`:
    /// only the first four are asked for; what is in the places of the others is nobody's.
    fn along<const E: usize, const FEW: bool>(self, line: &[u8], by: &Self::Taps) -> Eights<u8, E>;
    /// The same of eight lines one below the other: those before, and each new one with the line that
    /// is made then. `second`: what is left there is the mean of what was there and of this.
    fn down<'a, const E: usize>(
        self,
        before: [&Eights<u8, E>; 7],
        lines: impl Iterator<Item = (&'a Eights<u8, E>, &'a mut Eights<u8, E>)>,
        by: &Self::Taps,
        second: bool,
    );
    /// The same with numbers from 0 to `top`, each from where it lies.
    fn blend<const E: usize, const FEW: bool>(
        self,
        from: [Eights<i16, E>; 8],
        by: &Self::OfNumbers<8>,
        top: i16,
    ) -> Eights<i16, E>;
    /// Weights of `N` bytes that come to 64 together.
    type Halved<const N: usize>: Copy;
    /// A line of bytes that is to be weighed; and the one above it, for processors that take two at
    /// once.
    type Line<const E: usize>: Copy;
    /// Sums of bytes times such weights, as the processor likes to have them.
    type Sums<const E: usize>: Copy;
    /// A line of numbers, like that of bytes.
    type Row<const E: usize>: Copy;
    /// Those of `N` in the middle of eight.
    fn halved<const N: usize>(self, by: &[i8; 8]) -> Self::Halved<N>;
    fn line<const E: usize>(self, above: &Eights<u8, E>, v: &Eights<u8, E>) -> Self::Line<E>;
    fn row<const E: usize>(self, above: &Eights<i16, E>, v: &Eights<i16, E>) -> Self::Row<E>;
    /// Sums of `N` lines, one below the other.
    fn sum_lines<const N: usize, const E: usize>(
        self,
        lines: [Self::Line<E>; N],
        by: &Self::Halved<N>,
    ) -> Self::Sums<E>;
    /// Sums of `N` bytes in a row, the ones in the middle of eight, from each of the first `E` times
    /// eight places of the line on. (It has eight more.) `FEW`: only the first four are asked for.
    fn sum_along<const N: usize, const E: usize, const FEW: bool>(
        self,
        line: &[u8],
        by: &Self::Halved<N>,
    ) -> Self::Sums<E>;
    /// Sums divided by 4 and rounded, less 2048: each is 16 times as much as the byte it stands for,
    /// less 128.
    fn begun<const E: usize>(self, sums: Self::Sums<E>) -> Eights<i16, E>;
    /// Sums divided by 64 and rounded: the nearest bytes.
    fn ended<const E: usize>(self, sums: Self::Sums<E>) -> Eights<u8, E>;
    /// Divided by `2^BY` and rounded, and 128 more: the nearest bytes.
    fn bytes<const E: usize, const BY: i32>(self, v: Eights<i16, E>) -> Eights<u8, E>;
    /// 128 more: the nearest bytes.
    fn whole_bytes<const E: usize>(self, v: Eights<i16, E>) -> Eights<u8, E>;
    /// Both together, or the largest number there is.
    fn sum<const E: usize>(self, v: &Eights<i16, E>, other: &Eights<i16, E>) -> Eights<i16, E>;
    /// Two mixed place by place, the first in so many parts of 64 and the other in what is left of
    /// them, divided by `2^BY` and rounded.
    fn mixed<const E: usize, const BY: i32>(
        self,
        v: &Eights<i16, E>,
        other: &Eights<i16, E>,
        by: &Eights<u8, E>,
    ) -> Eights<i16, E>;
    /// Sums of `N` numbers one below the other, each times its weight, divided by `2^BY` and rounded.
    fn sum_rows<const N: usize, const E: usize, const BY: i32, const FEW: bool>(
        self,
        rows: [Self::Row<E>; N],
        by: &Self::OfNumbers<N>,
    ) -> Eights<i16, E>;
    /// From each of the first eight places of a line on, eight bytes in a row, each times its own
    /// weight; less 128 for each byte ([`Weighed::own_sums`]).
    #[inline(always)]
    fn own_sums(self, line: &[u8; 16], by: [&[i8; 8]; 8]) -> [i16; 8] {
        Weighed::own_sums(line, by).get()
    }
    /// The same of numbers, divided by `2^BY` and rounded.
    #[inline(always)]
    fn own_numbers<const BY: i32>(self, line: &[i16; 16], by: [&[i8; 8]; 8]) -> [i16; 8] {
        let [low, high] = I16x8::own_sums(line, by);
        low.narrow_rounded::<BY>(high).get()
    }
    /// In each of eight places the numbers one below the other, each times its own weight, divided by
    /// `2^BY` and rounded.
    #[inline(always)]
    fn own_down<const BY: i32>(self, rows: [&[i16; 8]; 8], by: [&[i8; 8]; 8]) -> [i16; 8] {
        let [low, high] =
            I16x8::own_sums_down(for_each_of!(8, I16x8::all(0), |i| I16x8::of(*rows[i])), by);
        low.narrow_rounded::<BY>(high).get()
    }
    /// Each of `v` moved by how it lies to the two others in its place ([`moved_bytes`], [`moved`]).
    /// All are as long as `out`.
    fn move_bytes(self, out: &mut [u8], v: &[u8], others: [&[u8]; 2], by: [i8; 4]);
    fn move_numbers(self, out: &mut [u16], v: &[u16], others: [&[u16]; 2], by: [i16; 4], top: i16);

    /// A line of bytes that is one of six in a sum, as the processor likes to have it.
    type Six<const E: usize>: Copy;
    /// Such sums, which 16 bits hold.
    type Sixes<const E: usize>: Copy;
    fn six<const E: usize>(self, line: &Eights<u8, E>) -> Self::Six<E>;
    /// The two in the middle of six twenty times, less five times the two beside them, and the outermost: as H.264
    /// has it between two samples.
    fn sixes<const E: usize>(self, of: [Self::Six<E>; 6]) -> Self::Sixes<E>;
    /// To be kept, and as they were kept.
    fn kept<const E: usize>(self, sums: Self::Sixes<E>) -> Eights<i16, E>;
    fn again<const E: usize>(self, sums: &Eights<i16, E>) -> Self::Sixes<E>;
    /// A 32nd of them, rounded: the nearest bytes.
    fn half_way<const E: usize>(self, sums: Self::Sixes<E>) -> Eights<u8, E>;
    /// The same sum of six of them, and a 1024th of that, rounded.
    fn in_the_middle<const E: usize>(self, of: [Self::Sixes<E>; 6]) -> Eights<u8, E>;
    /// Bytes in so many parts of 64, all together: the sum, rounded.
    fn blended<const N: usize, const E: usize>(
        self,
        of: [Eights<u8, E>; N],
        by: [u8; N],
    ) -> Eights<u8, E>;
    /// The same of two of which one may be less than nothing. (16 bits hold the sum.)
    fn balanced<const E: usize>(self, of: [&Eights<u8, E>; 2], by: [i16; 2]) -> Eights<u8, E>;

    /// The same of samples of up to 10 bits, as lines and sums alike are kept: sums of six are less by [`LESS`], for
    /// 16 bits to hold them, and what comes of them lies between 0 and `top`.
    fn deep_sixes<const E: usize>(self, of: [Self::Sixes<E>; 6]) -> Self::Sixes<E>;
    fn deep_half_way<const E: usize>(self, sums: Self::Sixes<E>, top: i16) -> Eights<i16, E>;
    fn deep_in_the_middle<const E: usize>(
        self,
        of: [Self::Sixes<E>; 6],
        top: i16,
    ) -> Eights<i16, E>;
    fn deep_blended<const N: usize, const E: usize>(
        self,
        of: [Eights<i16, E>; N],
        by: [u8; N],
    ) -> Eights<i16, E>;
}
/// (Sums of samples of 10 bits are kept with so much less.)
const LESS: i16 = 1 << 14;

/// So many numbers of three lines after the other become as many of `out`; the last ones with what is
/// left. (No function: what is made for some processors only cannot be handed to one for all.)
macro_rules! in_steps {
    ($of:ty; $many:literal, $out:ident, $v:ident, $others:ident, |$x:ident, $a:ident, $b:ident| $new:expr) => {{
        let (steps, rest) = $out.as_chunks_mut::<$many>();
        let from = [$v, $others[0], $others[1]].map(|line| line.as_chunks::<$many>());
        let steps = steps
            .iter_mut()
            .zip(from[0].0)
            .zip(from[1].0)
            .zip(from[2].0);
        for (((out, x), a), b) in steps {
            let ($x, $a, $b) = (*x, *a, *b);
            *out = $new;
        }
        if !rest.is_empty() {
            let mut last = [[<$of>::default(); $many]; 3];
            for (last, (_, rest)) in last.iter_mut().zip(from) {
                for (last, v) in last.iter_mut().zip(rest) {
                    *last = *v;
                }
            }
            let [$x, $a, $b] = last;
            let new: [$of; $many] = $new;
            for (out, new) in rest.iter_mut().zip(new) {
                *out = new;
            }
        }
    }};
}

/// Eight at a time.
#[derive(Clone, Copy)]
pub(super) struct Usual;
/// Weights two by two.
#[derive(Clone, Copy)]
pub(super) struct Pairs<const N: usize>([Pair; 4]);
impl Kit for Usual {
    type OfBytes<const N: usize> = [Times; N];
    type OfNumbers<const N: usize> = Pairs<N>;
    #[inline(always)]
    fn of_bytes<const N: usize>(self, by: &[i16; N]) -> [Times; N] {
        by.map(|by| Times::of(by.unsigned_abs() as u8))
    }
    #[inline(always)]
    fn of_numbers<const N: usize>(self, by: &[i16; N]) -> Pairs<N> {
        Pairs(pairs(by).map(Pair::of))
    }
    #[inline(always)]
    fn weigh_bytes<const N: usize, const E: usize>(
        self,
        from: [&Eights<u8, E>; N],
        by: &[Times; N],
    ) -> Eights<i16, E> {
        let mut sums = [I16x8::all(0); E];
        for k in 0..N {
            let (more, by) = ((k % 2 == 1) == (k < N / 2), by[k]);
            if E == 2 {
                let (old, both) = ([sums[0], sums[1]], joined(from[k]));
                let new = match more {
                    true => I16x8::add_bytes_twice(old, both, by),
                    false => I16x8::sub_bytes_twice(old, both, by),
                };
                (sums[0], sums[1]) = (new[0], new[1]);
                continue;
            }
            for (sum, from) in sums.iter_mut().zip(from[k]) {
                *sum = match more {
                    true => sum.add_bytes(*from, by),
                    false => sum.sub_bytes(*from, by),
                };
            }
        }
        for_each_of!(E, [0; 8], |e| sums[e].get())
    }
    #[inline(always)]
    fn weigh<const N: usize, const E: usize>(
        self,
        from: [Eights<i16, E>; N],
        by: &Pairs<N>,
        down: u32,
    ) -> Eights<i16, E> {
        for_each_of!(E, [0; 8], |e| {
            let of = |k: usize| I16x8::of(from[k][e]);
            let mut sums = of(0).weighed(of(1), by.0[0]);
            for k in (2..N).step_by(2) {
                sums = of(k).more_weighed(of(k + 1), by.0[k / 2], sums);
            }
            sums[0].down(down).narrow(sums[1].down(down)).get()
        })
    }
    #[inline(always)]
    fn settle_bytes<const E: usize>(
        self,
        v: Eights<i16, E>,
        other: Eights<i16, E>,
        down: u32,
    ) -> Eights<u8, E> {
        for_each_of!(E, [0; 8], |e| {
            // (Where 16 bits do not hold the sum, it is brighter than any sample.)
            let sum = I16x8::of(v[e]).add_most(I16x8::of(other[e]));
            match down {
                6 => sum.rounded_bytes::<6>(),
                _ => sum.rounded_bytes::<7>(),
            }
        })
    }
    #[inline(always)]
    fn settle<const E: usize>(
        self,
        v: Eights<i16, E>,
        other: Eights<i16, E>,
        down: u32,
        top: i16,
    ) -> Eights<i16, E> {
        for_each_of!(E, [0; 8], |e| {
            let sum = I16x8::of(v[e]).add_most(I16x8::of(other[e]));
            let v = sum.rounded(down);
            v.within(I16x8::all(0), I16x8::all(top)).get()
        })
    }
    type Taps = Taps;
    #[inline(always)]
    fn taps(self, by: &[i16; 8]) -> Taps {
        Taps::of(by)
    }
    #[inline(always)]
    fn along<const E: usize, const FEW: bool>(self, line: &[u8], by: &Taps) -> Eights<u8, E> {
        if E == 2 {
            return apart(by.along(line.first_chunk().expect("as many")));
        }
        [by.along_half(line.first_chunk().expect("as many")); E]
    }
    #[inline(always)]
    fn down<'a, const E: usize>(
        self,
        before: [&Eights<u8, E>; 7],
        lines: impl Iterator<Item = (&'a Eights<u8, E>, &'a mut Eights<u8, E>)>,
        by: &Taps,
        second: bool,
    ) {
        let of = |line: &Eights<u8, E>| Weighed::of(joined(line));
        by_turns!(before, lines, of, |all, out| {
            let made = match E {
                2 => apart(by.down(&all)),
                _ => [by.down_half(&all); E],
            };
            put(out, &made, second);
        });
    }
    #[inline(always)]
    fn blend<const E: usize, const FEW: bool>(
        self,
        from: [Eights<i16, E>; 8],
        by: &Pairs<8>,
        top: i16,
    ) -> Eights<i16, E> {
        for_each_of!(E, [0; 8], |e| {
            let of = |k: usize| I16x8::of(from[k][e]);
            let top = I16x8::all(top);
            if FEW {
                let mut sum = of(0).few_weighed(of(1), by.0[0]);
                for k in [2, 4, 6] {
                    sum = of(k).more_few_weighed(of(k + 1), by.0[k / 2], sum);
                }
                sum.few_within::<7>(top).get()
            } else {
                let mut sums = of(0).weighed(of(1), by.0[0]);
                for k in [2, 4, 6] {
                    sums = of(k).more_weighed(of(k + 1), by.0[k / 2], sums);
                }
                sums[0].narrow_within::<7>(sums[1], top).get()
            }
        })
    }
    type Halved<const N: usize> = [Tap; N];
    type Line<const E: usize> = Weighed;
    type Sums<const E: usize> = [I16x8; 2];
    type Row<const E: usize> = [I16x8; E];
    #[inline(always)]
    fn halved<const N: usize>(self, by: &[i8; 8]) -> [Tap; N] {
        std::array::from_fn(|k| Tap::of(by[4 - N / 2 + k]))
    }
    #[inline(always)]
    fn line<const E: usize>(self, _: &Eights<u8, E>, v: &Eights<u8, E>) -> Weighed {
        Weighed::of(joined(v))
    }
    #[inline(always)]
    fn row<const E: usize>(self, _: &Eights<i16, E>, v: &Eights<i16, E>) -> [I16x8; E] {
        for_each_of!(E, I16x8::all(0), |e| I16x8::of(v[e]))
    }
    #[inline(always)]
    fn sum_lines<const N: usize, const E: usize>(
        self,
        lines: [Weighed; N],
        by: &[Tap; N],
    ) -> [I16x8; 2] {
        match E {
            1 => [Weighed::sums_half(lines, by); 2],
            _ => Weighed::sums(lines, by),
        }
    }
    #[inline(always)]
    fn sum_along<const N: usize, const E: usize, const FEW: bool>(
        self,
        line: &[u8],
        by: &[Tap; N],
    ) -> [I16x8; 2] {
        let places = match E {
            1 => Weighed::places_half(line.first_chunk().expect("as many")),
            _ => Weighed::places(line.first_chunk().expect("as many")),
        };
        let places = for_each_of!(N, places[0], |k| places[4 - N / 2 + k]);
        self.sum_lines::<N, E>(places, by)
    }
    #[inline(always)]
    fn begun<const E: usize>(self, sums: [I16x8; 2]) -> Eights<i16, E> {
        for_each_of!(E, [0; 8], |e| sums[e & 1].rounded_by::<2>().get())
    }
    #[inline(always)]
    fn ended<const E: usize>(self, sums: [I16x8; 2]) -> Eights<u8, E> {
        apart(I16x8::settled::<6>(sums))
    }
    #[inline(always)]
    fn bytes<const E: usize, const BY: i32>(self, v: Eights<i16, E>) -> Eights<u8, E> {
        apart(I16x8::settled::<BY>([I16x8::of(v[0]), I16x8::of(v[E - 1])]))
    }
    #[inline(always)]
    fn whole_bytes<const E: usize>(self, v: Eights<i16, E>) -> Eights<u8, E> {
        apart(I16x8::moved_up([I16x8::of(v[0]), I16x8::of(v[E - 1])]))
    }
    #[inline(always)]
    fn sum<const E: usize>(self, v: &Eights<i16, E>, other: &Eights<i16, E>) -> Eights<i16, E> {
        for_each_of!(E, [0; 8], |e| I16x8::of(v[e])
            .add_most(I16x8::of(other[e]))
            .get())
    }
    #[inline(always)]
    fn mixed<const E: usize, const BY: i32>(
        self,
        v: &Eights<i16, E>,
        other: &Eights<i16, E>,
        by: &Eights<u8, E>,
    ) -> Eights<i16, E> {
        for_each_of!(E, [0; 8], |e| {
            let by = I16x8::of_bytes(by[e]);
            let rest = I16x8::all(64).sub(by);
            let sums = I16x8::of(v[e]).each_by(by, I16x8::of(other[e]), rest);
            sums[0].narrow_rounded::<BY>(sums[1]).get()
        })
    }
    #[inline(always)]
    fn sum_rows<const N: usize, const E: usize, const BY: i32, const FEW: bool>(
        self,
        rows: [[I16x8; E]; N],
        by: &Pairs<N>,
    ) -> Eights<i16, E> {
        for_each_of!(E, [0; 8], |e| {
            if FEW {
                let mut sum = rows[0][e].few_weighed(rows[1][e], by.0[0]);
                for k in (2..N).step_by(2) {
                    sum = rows[k][e].more_few_weighed(rows[k + 1][e], by.0[k / 2], sum);
                }
                sum.narrow_rounded::<BY>(sum).get()
            } else {
                let mut sums = rows[0][e].weighed(rows[1][e], by.0[0]);
                for k in (2..N).step_by(2) {
                    sums = rows[k][e].more_weighed(rows[k + 1][e], by.0[k / 2], sums);
                }
                sums[0].narrow_rounded::<BY>(sums[1]).get()
            }
        })
    }
    #[inline(always)]
    fn move_bytes(self, out: &mut [u8], v: &[u8], others: [&[u8]; 2], by: [i8; 4]) {
        in_steps!(u8; 16, out, v, others, |v, a, b| moved_bytes(v, [a, b], by));
    }
    #[inline(always)]
    fn move_numbers(self, out: &mut [u16], v: &[u16], others: [&[u16]; 2], by: [i16; 4], top: i16) {
        let of = |v: [u16; 8]| I16x8::of(v.map(|v| v as i16));
        in_steps!(u16; 8, out, v, others, |v, a, b| {
            moved(of(v), [of(a), of(b)], by, top).get().map(|v| v as u16)
        });
    }

    type Six<const E: usize> = U8x16;
    type Sixes<const E: usize> = [I16x8; 2];
    #[inline(always)]
    fn six<const E: usize>(self, line: &Eights<u8, E>) -> U8x16 {
        U8x16::of(joined(line))
    }
    #[inline(always)]
    fn sixes<const E: usize>(self, [a, b, c, d, e, f]: [U8x16; 6]) -> [I16x8; 2] {
        let (outer, beside, middle) = (a.wide_sums(f), b.wide_sums(e), c.wide_sums(d));
        let sum = |h: usize| {
            let sum = outer[h].add(middle[h].mul(I16x8::all(20)));
            sum.sub(beside[h].mul(I16x8::all(5)))
        };
        [sum(0), sum(1)]
    }
    #[inline(always)]
    fn kept<const E: usize>(self, sums: [I16x8; 2]) -> Eights<i16, E> {
        for_each_of!(E, [0; 8], |e| sums[e & 1].get())
    }
    #[inline(always)]
    fn again<const E: usize>(self, sums: &Eights<i16, E>) -> [I16x8; 2] {
        [I16x8::of(sums[0]), I16x8::of(sums[E - 1])]
    }
    #[inline(always)]
    fn half_way<const E: usize>(self, sums: [I16x8; 2]) -> Eights<u8, E> {
        match E {
            1 => [sums[0].rounded_bytes::<5>(); E],
            _ => apart(I16x8::both_rounded::<5>(sums)),
        }
    }
    #[inline(always)]
    fn in_the_middle<const E: usize>(self, [a, b, c, d, e, f]: [[I16x8; 2]; 6]) -> Eights<u8, E> {
        // Of `a - 5 b + 20 c` (each the sum of two) a sixteenth is `((a - b) / 4 - b + c) / 4 + c`, all rounded down.
        // (Where 16 bits do not hold a step, it is darker or brighter than any sample.)
        let sum = |h: usize| {
            let (a, b, c) = (a[h].add(f[h]), b[h].add(e[h]), c[h].add(d[h]));
            let part = a.sub(b).down::<2>().sub(b).add_most(c).down::<2>();
            part.add(c)
        };
        match E {
            1 => [sum(0).rounded_bytes::<6>(); E],
            _ => apart(I16x8::both_rounded::<6>([sum(0), sum(1)])),
        }
    }
    #[inline(always)]
    fn blended<const N: usize, const E: usize>(
        self,
        of: [Eights<u8, E>; N],
        by: [u8; N],
    ) -> Eights<u8, E> {
        let mut sums = [I16x8::all(0); 2];
        for k in 0..N {
            let by = Times::of(by[k]);
            sums = match E {
                1 => [sums[0].add_bytes(of[k][0], by); 2],
                _ => I16x8::add_bytes_twice(sums, joined(&of[k]), by),
            };
        }
        match E {
            1 => [sums[0].rounded_bytes::<6>(); E],
            _ => apart(I16x8::both_rounded::<6>(sums)),
        }
    }
    #[inline(always)]
    fn balanced<const E: usize>(
        self,
        [one, other]: [&Eights<u8, E>; 2],
        by: [i16; 2],
    ) -> Eights<u8, E> {
        // (Both are not below nothing at once.)
        let (one, other, by) = match by[0] < 0 {
            true => (other, one, [by[1], by[0]]),
            false => (one, other, by),
        };
        let times = by.map(|by| Times::of(by.unsigned_abs() as u8));
        let none = [I16x8::all(0); 2];
        if E == 1 {
            let sum = none[0].add_bytes(one[0], times[0]);
            let sum = match by[1] < 0 {
                true => sum.sub_bytes(other[0], times[1]),
                false => sum.add_bytes(other[0], times[1]),
            };
            return [sum.rounded_bytes::<6>(); E];
        }
        let sums = I16x8::add_bytes_twice(none, joined(one), times[0]);
        let sums = match by[1] < 0 {
            true => I16x8::sub_bytes_twice(sums, joined(other), times[1]),
            false => I16x8::add_bytes_twice(sums, joined(other), times[1]),
        };
        apart(I16x8::both_rounded::<6>(sums))
    }

    #[inline(always)]
    fn deep_sixes<const E: usize>(self, [a, b, c, d, e, f]: [[I16x8; 2]; 6]) -> [I16x8; 2] {
        let sum = |h: usize| {
            let (outer, beside, middle) = (a[h].add(f[h]), b[h].add(e[h]), c[h].add(d[h]));
            let sum = outer.add(middle.mul(I16x8::all(20)));
            sum.sub(beside.mul(I16x8::all(5))).sub(I16x8::all(LESS))
        };
        // (Eight are as good as sixteen where there are no more.)
        let one = sum(0);
        [one, if E == 1 { one } else { sum(1) }]
    }
    #[inline(always)]
    fn deep_half_way<const E: usize>(self, sums: [I16x8; 2], top: i16) -> Eights<i16, E> {
        let mut out = [[0; 8]; E];
        for (out, sum) in out.iter_mut().zip(sums) {
            let v = sum.add(I16x8::all(16)).down::<5>();
            let v = v.add(I16x8::all(LESS >> 5));
            *out = v.within(I16x8::all(0), I16x8::all(top)).get();
        }
        out
    }
    #[inline(always)]
    fn deep_in_the_middle<const E: usize>(
        self,
        [a, b, c, d, e, f]: [[I16x8; 2]; 6],
        top: i16,
    ) -> Eights<i16, E> {
        let by = [Pair::of([1, -5]), Pair::of([20, 20]), Pair::of([-5, 1])];
        let mut out = [[0; 8]; E];
        for (h, out) in out.iter_mut().enumerate() {
            let sums = a[h & 1].weighed(b[h & 1], by[0]);
            let sums = c[h & 1].more_weighed(d[h & 1], by[1], sums);
            let sums = e[h & 1].more_weighed(f[h & 1], by[2], sums);
            let v = sums[0].narrow_rounded::<10>(sums[1]);
            let v = v.add(I16x8::all(LESS >> 5));
            *out = v.within(I16x8::all(0), I16x8::all(top)).get();
        }
        out
    }
    #[inline(always)]
    fn deep_blended<const N: usize, const E: usize>(
        self,
        of: [Eights<i16, E>; N],
        by: [u8; N],
    ) -> Eights<i16, E> {
        let mut out = [[0; 8]; E];
        for (h, out) in out.iter_mut().enumerate() {
            let mut sum = I16x8::all(32);
            for k in 0..N {
                sum = sum.add(I16x8::of(of[k][h]).mul(I16x8::all(i16::from(by[k]))));
            }
            *out = sum.down_unsigned::<6>().get();
        }
        out
    }
}

/// Weights two by two, as many as there may be.
#[inline(always)]
fn pairs<const N: usize>(by: &[i16; N]) -> [[i16; 2]; 4] {
    std::array::from_fn(|i| match i * 2 < N {
        true => [by[i * 2], by[i * 2 + 1]],
        false => [0; 2],
    })
}
/// What was worked out goes there, or the mean of it and of what was there.
#[inline(always)]
pub(super) fn put<S: Sample, const E: usize>(
    out: &mut Eights<S, E>,
    made: &Eights<S, E>,
    second: bool,
) {
    *out = if second { S::means(out, made) } else { *made };
}
/// Hands over every eight lines that follow each other, made ready by `of`, and where they go: seven
/// that come `before`, and each new one with its `out`. A new line takes the place of the oldest,
/// eight steps written out: so all stay where they are, in registers.
macro_rules! by_turns {
    ($before:ident, $lines:ident, $of:ident, |$all:ident, $out:ident| $with:expr) => {{
        let mut lines = $lines;
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g] = $before.map($of);
        let mut h;
        macro_rules! step {
            ($first:ident $two:ident $three:ident $four:ident $five:ident $six:ident $seven:ident
                $new:ident) => {
                let Some((line, $out)) = lines.next() else {
                    return;
                };
                $new = $of(line);
                let $all = [$first, $two, $three, $four, $five, $six, $seven, $new];
                $with;
            };
        }
        loop {
            step!(a b c d e f g h);
            step!(b c d e f g h a);
            step!(c d e f g h a b);
            step!(d e f g h a b c);
            step!(e f g h a b c d);
            step!(f g h a b c d e);
            step!(g h a b c d e f);
            step!(h a b c d e f g);
        }
    }};
}
pub(super) use by_turns;
/// Sixteen bytes as two times eight.
#[inline(always)]
fn apart<const E: usize>(v: [u8; 16]) -> Eights<u8, E> {
    // (In one piece: a processor takes all sixteen at once then.)
    *v.as_chunks().0.first_chunk().expect("one or two")
}
/// Two times eight bytes as sixteen; or eight, and whatever.
#[inline(always)]
fn joined<const E: usize>(v: &Eights<u8, E>) -> [u8; 16] {
    if let Some(both) = v.as_flattened().first_chunk() {
        return *both;
    }
    let mut both = [0; 16];
    both[..8].copy_from_slice(&v[0]);
    both
}
/// The best way there is where the processor has it: whoever wants to go it asks first ([`Best::there`]).
#[cfg(target_arch = "x86_64")]
pub(super) use avx2::Avx2 as Best;
#[cfg(target_arch = "x86_64")]
pub(super) use avx2::Avx2;
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
pub(super) use dot::Dot as Best;

/// The best way, where this processor has it; on some systems there is none but the usual one.
#[derive(Clone, Copy)]
#[cfg_attr(
    not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_endian = "little")
    )),
    derive(Default)
)]
pub(super) struct Found {
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_endian = "little")
    ))]
    pub best: Option<Best>,
}
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
impl Default for Found {
    fn default() -> Self {
        Self {
            best: Best::there(),
        }
    }
}
/// Does some work with AVX2's instructions where the processor has them: they say where a result goes,
/// and so there are fewer, and what goes through plain lines of numbers takes twice as many at once.
/// (The work must be all of one piece: whatever it calls has to be `inline(always)`.)
#[inline(always)]
pub(super) fn widest<R>(work: impl FnOnce() -> R) -> R {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2,bmi1,bmi2,lzcnt,popcnt")]
        #[inline(never)]
        fn wide<R>(work: impl FnOnce() -> R) -> R {
            work()
        }
        if Avx2::there().is_some() {
            // SAFETY: the processor has what the function is made for.
            return unsafe { wide(work) };
        }
    }
    work()
}
/// Goes the best way if there is one, and it is another than the usual one for this (`$if`): calls one
/// of two functions, of which the better one wants the kit first.
macro_rules! go {
    ($found:expr, $if:expr, $usual:ident / $better:ident::<$($kind:tt),+>($($with:expr),*)) => {{
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        if let Some(kit) = $found.best.filter(|_| $if) {
            // SAFETY: the processor has what the function is made for.
            return unsafe { $better::<$($kind),+>(kit, $($with),*) };
        }
        #[cfg(not(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        )))]
        let _ = (&$found, $if);
        $usual::<$($kind),+>($($with),*)
    }};
}
pub(super) use go;
/// Sums of four products at once, which 64-bit ARM processors have since 2018 or so. That is for bytes
/// in a row; all else goes the usual way.
#[cfg(all(target_arch = "aarch64", target_endian = "little"))]
mod dot {
    use super::super::lanes::{I16x8, Tap, Taps};
    use super::{apart, Eights, Kit, Usual};
    use std::arch::aarch64::*;
    use std::mem::transmute;

    /// The word that this processor has them.
    #[derive(Clone, Copy)]
    pub(in super::super) struct Dot(());
    impl Dot {
        /// If it has.
        pub fn there() -> Option<Self> {
            std::arch::is_aarch64_feature_detected!("dotprod").then_some(Self(()))
        }
    }
    /// The weights for one below the other, and for those in a row: the first four, four times, and
    /// the others.
    #[derive(Clone, Copy)]
    pub(in super::super) struct Both(Taps, [int8x16_t; 2]);

    /// The sums from the first eight places of a line on, with 128 less for each byte.
    ///
    /// # Safety
    /// The processor has the instructions.
    #[inline(always)]
    unsafe fn sums<const FEW: bool>(line: uint8x16_t, by: [int8x16_t; 2]) -> int16x8_t {
        // SAFETY: as above.
        unsafe {
            let line = vreinterpretq_s8_u8(veorq_u8(line, vdupq_n_u8(128)));
            // Four bytes from each of four places on.
            const PLACES: [u8; 16] = [0, 1, 2, 3, 1, 2, 3, 4, 2, 3, 4, 5, 3, 4, 5, 6];
            let first = transmute::<[u8; 16], uint8x16_t>(PLACES);
            let of = |more: u8| vqtbl1q_s8(line, vaddq_u8(first, vdupq_n_u8(more)));
            let [a, b] = [of(0), of(4)];
            let zero = vdupq_n_s32(0);
            let low = vdotq_s32(vdotq_s32(zero, a, by[0]), b, by[1]);
            if FEW {
                let low = vreinterpretq_s16_s32(low);
                return vuzp1q_s16(low, low);
            }
            let c = of(8);
            let high = vdotq_s32(vdotq_s32(zero, b, by[0]), c, by[1]);
            // (16 bits hold them.)
            vuzp1q_s16(vreinterpretq_s16_s32(low), vreinterpretq_s16_s32(high))
        }
    }

    /// The same of four bytes, those from the third place on.
    ///
    /// # Safety
    /// The processor has the instructions.
    #[inline(always)]
    unsafe fn four_sums(line: uint8x16_t, by: int8x16_t) -> int16x8_t {
        // SAFETY: as above.
        unsafe {
            let line = vreinterpretq_s8_u8(veorq_u8(line, vdupq_n_u8(128)));
            const PLACES: [u8; 16] = [2, 3, 4, 5, 3, 4, 5, 6, 4, 5, 6, 7, 5, 6, 7, 8];
            let first = transmute::<[u8; 16], uint8x16_t>(PLACES);
            let zero = vdupq_n_s32(0);
            let low = vdotq_s32(zero, vqtbl1q_s8(line, first), by);
            let other = vqtbl1q_s8(line, vaddq_u8(first, vdupq_n_u8(4)));
            let high = vdotq_s32(zero, other, by);
            vuzp1q_s16(vreinterpretq_s16_s32(low), vreinterpretq_s16_s32(high))
        }
    }

    impl Kit for Dot {
        type OfBytes<const N: usize> = <Usual as Kit>::OfBytes<N>;
        type OfNumbers<const N: usize> = <Usual as Kit>::OfNumbers<N>;
        #[inline(always)]
        fn of_bytes<const N: usize>(self, by: &[i16; N]) -> Self::OfBytes<N> {
            Usual.of_bytes(by)
        }
        #[inline(always)]
        fn of_numbers<const N: usize>(self, by: &[i16; N]) -> Self::OfNumbers<N> {
            Usual.of_numbers(by)
        }
        #[inline(always)]
        fn weigh_bytes<const N: usize, const E: usize>(
            self,
            from: [&Eights<u8, E>; N],
            by: &Self::OfBytes<N>,
        ) -> Eights<i16, E> {
            Usual.weigh_bytes(from, by)
        }
        #[inline(always)]
        fn weigh<const N: usize, const E: usize>(
            self,
            from: [Eights<i16, E>; N],
            by: &Self::OfNumbers<N>,
            down: u32,
        ) -> Eights<i16, E> {
            Usual.weigh(from, by, down)
        }
        #[inline(always)]
        fn settle_bytes<const E: usize>(
            self,
            v: Eights<i16, E>,
            other: Eights<i16, E>,
            down: u32,
        ) -> Eights<u8, E> {
            Usual.settle_bytes(v, other, down)
        }
        #[inline(always)]
        fn settle<const E: usize>(
            self,
            v: Eights<i16, E>,
            other: Eights<i16, E>,
            down: u32,
            top: i16,
        ) -> Eights<i16, E> {
            Usual.settle(v, other, down, top)
        }
        type Taps = Both;
        #[inline(always)]
        fn taps(self, by: &[i16; 8]) -> Both {
            let four =
                |from: usize| -> [i8; 16] { std::array::from_fn(|i| by[from + i % 4] as i8) };
            // SAFETY: plain numbers of the same size.
            let of = |v| unsafe { transmute::<[i8; 16], int8x16_t>(v) };
            Both(Taps::of(by), [of(four(0)), of(four(4))])
        }
        #[inline(always)]
        fn along<const E: usize, const FEW: bool>(self, line: &[u8], by: &Both) -> Eights<u8, E> {
            // SAFETY: whoever has a `Dot` was told that the processor has the instructions; what is read
            // lies in the slices.
            unsafe {
                let of = |from: usize| sums::<FEW>(vld1q_u8(line[from..from + 16].as_ptr()), by.1);
                let low = vqrshrn_n_s16::<7>(of(0));
                if E == 1 {
                    let v = veor_u8(vreinterpret_u8_s8(low), vdup_n_u8(128));
                    return [transmute::<uint8x8_t, [u8; 8]>(v); E];
                }
                let both = vqrshrn_high_n_s16::<7>(low, of(8));
                let v = veorq_u8(vreinterpretq_u8_s8(both), vdupq_n_u8(128));
                apart(transmute::<uint8x16_t, [u8; 16]>(v))
            }
        }
        #[inline(always)]
        fn down<'a, const E: usize>(
            self,
            before: [&Eights<u8, E>; 7],
            lines: impl Iterator<Item = (&'a Eights<u8, E>, &'a mut Eights<u8, E>)>,
            by: &Both,
            second: bool,
        ) {
            Usual.down(before, lines, &by.0, second);
        }
        #[inline(always)]
        fn blend<const E: usize, const FEW: bool>(
            self,
            from: [Eights<i16, E>; 8],
            by: &Self::OfNumbers<8>,
            top: i16,
        ) -> Eights<i16, E> {
            Usual.blend::<E, FEW>(from, by, top)
        }
        /// Those for one below the other, and for those in a row as above.
        type Halved<const N: usize> = ([Tap; N], [int8x16_t; 2]);
        type Line<const E: usize> = <Usual as Kit>::Line<E>;
        type Sums<const E: usize> = [I16x8; 2];
        type Row<const E: usize> = <Usual as Kit>::Row<E>;
        #[inline(always)]
        fn halved<const N: usize>(self, by: &[i8; 8]) -> Self::Halved<N> {
            // (Four in the middle are taken by themselves, others with what there is before and after
            // them, which is nothing.)
            let four = |i: usize| {
                let by =
                    i32::from_le_bytes([by[i], by[i + 1], by[i + 2], by[i + 3]].map(|v| v as u8));
                // SAFETY: NEON is part of every such processor.
                unsafe { vreinterpretq_s8_s32(vdupq_n_s32(by)) }
            };
            let all = match N {
                4 => [four(2); 2],
                _ => [four(0), four(4)],
            };
            (Usual.halved(by), all)
        }
        #[inline(always)]
        fn line<const E: usize>(self, above: &Eights<u8, E>, v: &Eights<u8, E>) -> Self::Line<E> {
            Usual.line(above, v)
        }
        #[inline(always)]
        fn row<const E: usize>(self, above: &Eights<i16, E>, v: &Eights<i16, E>) -> Self::Row<E> {
            Usual.row(above, v)
        }
        #[inline(always)]
        fn sum_lines<const N: usize, const E: usize>(
            self,
            lines: [Self::Line<E>; N],
            by: &Self::Halved<N>,
        ) -> [I16x8; 2] {
            Usual.sum_lines::<N, E>(lines, &by.0)
        }
        #[inline(always)]
        fn sum_along<const N: usize, const E: usize, const FEW: bool>(
            self,
            line: &[u8],
            by: &Self::Halved<N>,
        ) -> [I16x8; 2] {
            // SAFETY: whoever has a `Dot` was told that the processor has the instructions; what is read
            // lies in the slices; plain numbers of the same size.
            unsafe {
                let of = |from: usize| {
                    let line = vld1q_u8(line[from..from + 16].as_ptr());
                    let sums = match N {
                        4 => four_sums(line, by.1[0]),
                        _ => sums::<FEW>(line, by.1),
                    };
                    I16x8::of(transmute::<int16x8_t, [i16; 8]>(sums))
                };
                let first = of(0);
                [first, if E == 1 { first } else { of(8) }]
            }
        }
        #[inline(always)]
        fn own_sums(self, line: &[u8; 16], by: [&[i8; 8]; 8]) -> [i16; 8] {
            // SAFETY: whoever has a `Dot` was told that the processor has the instructions; what is read
            // lies in the slices; plain numbers of the same size.
            unsafe {
                let line = vreinterpretq_s8_u8(veorq_u8(vld1q_u8(line.as_ptr()), vdupq_n_u8(128)));
                const PLACES: [u8; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 1, 2, 3, 4, 5, 6, 7, 8];
                let first = transmute::<[u8; 16], uint8x16_t>(PLACES);
                let two = |i: usize| {
                    let by = vcombine_s8(vld1_s8(by[i].as_ptr()), vld1_s8(by[i + 1].as_ptr()));
                    let from = vqtbl1q_s8(line, vaddq_u8(first, vdupq_n_u8(i as u8)));
                    vdotq_s32(vdupq_n_s32(0), from, by)
                };
                let low = vpaddq_s32(two(0), two(2));
                let high = vpaddq_s32(two(4), two(6));
                let sums = vuzp1q_s16(vreinterpretq_s16_s32(low), vreinterpretq_s16_s32(high));
                transmute::<int16x8_t, [i16; 8]>(sums)
            }
        }
        #[inline(always)]
        fn begun<const E: usize>(self, sums: [I16x8; 2]) -> Eights<i16, E> {
            Usual.begun(sums)
        }
        #[inline(always)]
        fn ended<const E: usize>(self, sums: [I16x8; 2]) -> Eights<u8, E> {
            Usual.ended(sums)
        }
        #[inline(always)]
        fn bytes<const E: usize, const BY: i32>(self, v: Eights<i16, E>) -> Eights<u8, E> {
            Usual.bytes::<E, BY>(v)
        }
        #[inline(always)]
        fn whole_bytes<const E: usize>(self, v: Eights<i16, E>) -> Eights<u8, E> {
            Usual.whole_bytes(v)
        }
        #[inline(always)]
        fn sum<const E: usize>(self, v: &Eights<i16, E>, other: &Eights<i16, E>) -> Eights<i16, E> {
            Usual.sum(v, other)
        }
        #[inline(always)]
        fn mixed<const E: usize, const BY: i32>(
            self,
            v: &Eights<i16, E>,
            other: &Eights<i16, E>,
            by: &Eights<u8, E>,
        ) -> Eights<i16, E> {
            Usual.mixed::<E, BY>(v, other, by)
        }
        #[inline(always)]
        fn sum_rows<const N: usize, const E: usize, const BY: i32, const FEW: bool>(
            self,
            rows: [Self::Row<E>; N],
            by: &Self::OfNumbers<N>,
        ) -> Eights<i16, E> {
            Usual.sum_rows::<N, E, BY, FEW>(rows, by)
        }
        #[inline(always)]
        fn move_bytes(self, out: &mut [u8], v: &[u8], others: [&[u8]; 2], by: [i8; 4]) {
            Usual.move_bytes(out, v, others, by);
        }
        #[inline(always)]
        fn move_numbers(
            self,
            out: &mut [u16],
            v: &[u16],
            others: [&[u16]; 2],
            by: [i16; 4],
            top: i16,
        ) {
            Usual.move_numbers(out, v, others, by, top);
        }

        type Six<const E: usize> = <Usual as Kit>::Six<E>;
        type Sixes<const E: usize> = <Usual as Kit>::Sixes<E>;
        #[inline(always)]
        fn six<const E: usize>(self, line: &Eights<u8, E>) -> Self::Six<E> {
            Usual.six(line)
        }
        #[inline(always)]
        fn sixes<const E: usize>(self, of: [Self::Six<E>; 6]) -> Self::Sixes<E> {
            Usual.sixes::<E>(of)
        }
        #[inline(always)]
        fn kept<const E: usize>(self, sums: Self::Sixes<E>) -> Eights<i16, E> {
            Usual.kept(sums)
        }
        #[inline(always)]
        fn again<const E: usize>(self, sums: &Eights<i16, E>) -> Self::Sixes<E> {
            Usual.again(sums)
        }
        #[inline(always)]
        fn half_way<const E: usize>(self, sums: Self::Sixes<E>) -> Eights<u8, E> {
            Usual.half_way(sums)
        }
        #[inline(always)]
        fn in_the_middle<const E: usize>(self, of: [Self::Sixes<E>; 6]) -> Eights<u8, E> {
            Usual.in_the_middle(of)
        }
        #[inline(always)]
        fn blended<const N: usize, const E: usize>(
            self,
            of: [Eights<u8, E>; N],
            by: [u8; N],
        ) -> Eights<u8, E> {
            Usual.blended(of, by)
        }
        #[inline(always)]
        fn balanced<const E: usize>(self, of: [&Eights<u8, E>; 2], by: [i16; 2]) -> Eights<u8, E> {
            Usual.balanced(of, by)
        }

        #[inline(always)]
        fn deep_sixes<const E: usize>(self, of: [Self::Sixes<E>; 6]) -> Self::Sixes<E> {
            Usual.deep_sixes::<E>(of)
        }
        #[inline(always)]
        fn deep_half_way<const E: usize>(self, sums: Self::Sixes<E>, top: i16) -> Eights<i16, E> {
            Usual.deep_half_way(sums, top)
        }
        #[inline(always)]
        fn deep_in_the_middle<const E: usize>(
            self,
            of: [Self::Sixes<E>; 6],
            top: i16,
        ) -> Eights<i16, E> {
            Usual.deep_in_the_middle(of, top)
        }
        #[inline(always)]
        fn deep_blended<const N: usize, const E: usize>(
            self,
            of: [Eights<i16, E>; N],
            by: [u8; N],
        ) -> Eights<i16, E> {
            Usual.deep_blended(of, by)
        }
    }
}

/// Sixteen at a time, in registers of 256 bits.
///
/// Its functions are small and always part of a larger one, which is made for processors that have
/// AVX2: only there the compiler makes them the few instructions they are.
#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::{joined, pairs, put, Eights, Kit, Usual};
    use std::arch::x86_64::*;
    use std::mem::transmute;

    /// The word that this processor has AVX2.
    #[derive(Clone, Copy)]
    pub(in super::super) struct Avx2(());
    impl Avx2 {
        /// If it has. (Asked once; after that it is a look at a number. Whatever has AVX2 has the
        /// others, too, which spare steps with single numbers.)
        #[inline(always)]
        pub fn there() -> Option<Self> {
            use std::arch::is_x86_feature_detected as has;
            let all =
                has!("avx2") && has!("bmi1") && has!("bmi2") && has!("lzcnt") && has!("popcnt");
            all.then_some(Self(()))
        }
    }
    /// The two halves of a register, or the lower one.
    #[inline(always)]
    fn halves<const E: usize>(both: [[i16; 8]; 2]) -> Eights<i16, E> {
        std::array::from_fn(|e| both[e & 1])
    }
    #[inline(always)]
    fn both<const E: usize>(v: Eights<i16, E>) -> [[i16; 8]; 2] {
        [v[0], v[E - 1]]
    }
    /// Sums of bytes times weights that come to 128, divided by that and rounded.
    ///
    /// # Safety
    /// The processor has AVX2.
    #[inline(always)]
    unsafe fn settled<const E: usize>(sums: __m256i) -> Eights<u8, E> {
        // SAFETY: as above.
        unsafe {
            // (Less 128 for each byte, as 16 bits hold it.)
            let less = _mm256_set1_epi16(128 * 128 - 64);
            let v = _mm256_srai_epi16::<7>(_mm256_sub_epi16(sums, less));
            let v = _mm256_add_epi16(v, _mm256_set1_epi16(128));
            let (low, high) = (_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
            let bytes = transmute::<__m128i, [[u8; 8]; 2]>(_mm_packus_epi16(low, high));
            std::array::from_fn(|e| bytes[e & 1])
        }
    }
    /// Numbers divided by `2^BY` and rounded: the nearest bytes. (They are not so large that rounding has no room.)
    ///
    /// # Safety
    /// The processor has AVX2.
    #[inline(always)]
    unsafe fn rounded<const E: usize, const BY: i32>(v: __m256i) -> Eights<u8, E> {
        // SAFETY: as above.
        unsafe {
            let v = _mm256_srai_epi16::<BY>(_mm256_add_epi16(v, _mm256_set1_epi16(1 << BY >> 1)));
            let (low, high) = (_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
            let bytes = transmute::<__m128i, [[u8; 8]; 2]>(_mm_packus_epi16(low, high));
            std::array::from_fn(|e| bytes[e & 1])
        }
    }
    /// The weights of one place, and of four.
    ///
    /// # Safety
    /// The processor has AVX2.
    #[inline(always)]
    unsafe fn eight_bytes(by: &[i8; 8]) -> __m128i {
        // SAFETY: as above; what is read lies behind the reference.
        unsafe { _mm_loadl_epi64(by.as_ptr().cast()) }
    }
    #[inline(always)]
    unsafe fn four_weights(by: [&[i8; 8]; 4]) -> __m256i {
        // SAFETY: as above.
        unsafe {
            let low = _mm_unpacklo_epi64(eight_bytes(by[0]), eight_bytes(by[1]));
            let high = _mm_unpacklo_epi64(eight_bytes(by[2]), eight_bytes(by[3]));
            _mm256_set_m128i(high, low)
        }
    }
    /// Sums of the places 0, 1, 4, 5 and 2, 3, 6, 7, one after the other and in 16 bits.
    ///
    /// # Safety
    /// The processor has AVX2.
    #[inline(always)]
    unsafe fn in_order(sums: __m256i) -> __m128i {
        // SAFETY: as above.
        unsafe {
            let sums = _mm256_permutevar8x32_epi32(sums, _mm256_setr_epi32(0, 1, 4, 5, 2, 3, 6, 7));
            let (low, high) = (
                _mm256_castsi256_si128(sums),
                _mm256_extracti128_si256::<1>(sums),
            );
            _mm_packs_epi32(low, high)
        }
    }
    /// The nearest bytes.
    ///
    /// # Safety
    /// The processor has AVX2.
    #[inline(always)]
    unsafe fn nearest<const E: usize>(v: __m256i) -> Eights<u8, E> {
        // SAFETY: as above.
        unsafe {
            let (low, high) = (_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
            let bytes = transmute::<__m128i, [[u8; 8]; 2]>(_mm_packus_epi16(low, high));
            std::array::from_fn(|e| bytes[e & 1])
        }
    }
    /// Two neighbouring lines, mixed byte by byte. (Where only eight of each count, the upper half is
    /// nobody's.)
    ///
    /// # Safety
    /// The processor has AVX2.
    #[inline(always)]
    unsafe fn paired<const E: usize>(one: __m128i, two: __m128i) -> __m256i {
        // SAFETY: as above.
        unsafe {
            let low = _mm_unpacklo_epi8(one, two);
            if E == 1 {
                return _mm256_castsi128_si256(low);
            }
            _mm256_set_m128i(_mm_unpackhi_epi8(one, two), low)
        }
    }
    impl Kit for Avx2 {
        type OfBytes<const N: usize> = [__m256i; 4];
        type OfNumbers<const N: usize> = [__m256i; 4];
        #[inline(always)]
        fn of_bytes<const N: usize>(self, by: &[i16; N]) -> [__m256i; 4] {
            pairs(by).map(|[a, b]| {
                let pair = i16::from_le_bytes([a as u8, b as u8]);
                // SAFETY: whoever has an `Avx2` was told that the processor has it.
                unsafe { _mm256_set1_epi16(pair) }
            })
        }
        #[inline(always)]
        fn of_numbers<const N: usize>(self, by: &[i16; N]) -> [__m256i; 4] {
            pairs(by).map(|[a, b]| {
                let pair = i32::from(b) << 16 | i32::from(a as u16);
                // SAFETY: as above.
                unsafe { _mm256_set1_epi32(pair) }
            })
        }
        #[inline(always)]
        fn weigh_bytes<const N: usize, const E: usize>(
            self,
            from: [&Eights<u8, E>; N],
            by: &[__m256i; 4],
        ) -> Eights<i16, E> {
            // SAFETY: the processor has the instructions (as above); the values are plain numbers of
            // the same size, of which any bits are valid.
            unsafe {
                if E == 1 {
                    let eight = |k: usize| _mm_cvtsi64_si128(i64::from_le_bytes(from[k][0]));
                    let mut sum = _mm_setzero_si128();
                    for k in (0..N).step_by(2) {
                        let two = _mm_unpacklo_epi8(eight(k), eight(k + 1));
                        let by = _mm256_castsi256_si128(by[k / 2]);
                        sum = _mm_add_epi16(sum, _mm_maddubs_epi16(two, by));
                    }
                    let sum = transmute::<__m128i, [i16; 8]>(sum);
                    return halves([sum; 2]);
                }
                let line = |k: usize| transmute::<[u8; 16], __m128i>(joined(from[k]));
                let mut sum = _mm256_setzero_si256();
                for k in (0..N).step_by(2) {
                    let (a, b) = (line(k), line(k + 1));
                    let two = _mm256_set_m128i(_mm_unpackhi_epi8(a, b), _mm_unpacklo_epi8(a, b));
                    sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16(two, by[k / 2]));
                }
                halves(transmute::<__m256i, [[i16; 8]; 2]>(sum))
            }
        }
        #[inline(always)]
        fn weigh<const N: usize, const E: usize>(
            self,
            from: [Eights<i16, E>; N],
            by: &[__m256i; 4],
            down: u32,
        ) -> Eights<i16, E> {
            // SAFETY: as above.
            unsafe {
                let down = _mm_cvtsi32_si128(down as i32);
                if E == 1 {
                    let eight = |k: usize| transmute::<[i16; 8], __m128i>(from[k][0]);
                    let mut sums = [_mm_setzero_si128(); 2];
                    for k in (0..N).step_by(2) {
                        let (a, b, by) =
                            (eight(k), eight(k + 1), _mm256_castsi256_si128(by[k / 2]));
                        let low = _mm_madd_epi16(_mm_unpacklo_epi16(a, b), by);
                        let high = _mm_madd_epi16(_mm_unpackhi_epi16(a, b), by);
                        sums = [_mm_add_epi32(sums[0], low), _mm_add_epi32(sums[1], high)];
                    }
                    let [low, high] = [_mm_sra_epi32(sums[0], down), _mm_sra_epi32(sums[1], down)];
                    let v = transmute::<__m128i, [i16; 8]>(_mm_packs_epi32(low, high));
                    return halves([v; 2]);
                }
                let line = |k: usize| transmute::<[[i16; 8]; 2], __m256i>(both(from[k]));
                let mut sums = [_mm256_setzero_si256(); 2];
                for k in (0..N).step_by(2) {
                    let (a, b, by) = (line(k), line(k + 1), by[k / 2]);
                    let low = _mm256_madd_epi16(_mm256_unpacklo_epi16(a, b), by);
                    let high = _mm256_madd_epi16(_mm256_unpackhi_epi16(a, b), by);
                    sums = [
                        _mm256_add_epi32(sums[0], low),
                        _mm256_add_epi32(sums[1], high),
                    ];
                }
                // (Each half of a register was taken apart by itself, and so it is put together.)
                let [low, high] = [
                    _mm256_sra_epi32(sums[0], down),
                    _mm256_sra_epi32(sums[1], down),
                ];
                halves(transmute::<__m256i, [[i16; 8]; 2]>(_mm256_packs_epi32(
                    low, high,
                )))
            }
        }
        #[inline(always)]
        fn settle_bytes<const E: usize>(
            self,
            v: Eights<i16, E>,
            other: Eights<i16, E>,
            down: u32,
        ) -> Eights<u8, E> {
            if E == 1 {
                return Usual.settle_bytes(v, other, down);
            }
            // SAFETY: as above.
            unsafe {
                let [v, other] = [v, other].map(|v| transmute::<[[i16; 8]; 2], __m256i>(both(v)));
                let sum = _mm256_adds_epi16(
                    _mm256_adds_epi16(v, other),
                    _mm256_set1_epi16(1 << down >> 1),
                );
                let v = match down {
                    6 => _mm256_srai_epi16::<6>(sum),
                    _ => _mm256_srai_epi16::<7>(sum),
                };
                let (low, high) = (_mm256_castsi256_si128(v), _mm256_extracti128_si256::<1>(v));
                let bytes = transmute::<__m128i, [[u8; 8]; 2]>(_mm_packus_epi16(low, high));
                std::array::from_fn(|e| bytes[e & 1])
            }
        }
        #[inline(always)]
        fn settle<const E: usize>(
            self,
            v: Eights<i16, E>,
            other: Eights<i16, E>,
            down: u32,
            top: i16,
        ) -> Eights<i16, E> {
            if E == 1 {
                return Usual.settle(v, other, down, top);
            }
            // SAFETY: as above.
            unsafe {
                let [v, other] = [v, other].map(|v| transmute::<[[i16; 8]; 2], __m256i>(both(v)));
                let sum = _mm256_adds_epi16(
                    _mm256_adds_epi16(v, other),
                    _mm256_set1_epi16(1 << down >> 1),
                );
                let v = _mm256_sra_epi16(sum, _mm_cvtsi32_si128(down as i32));
                let v = _mm256_min_epi16(
                    _mm256_max_epi16(v, _mm256_setzero_si256()),
                    _mm256_set1_epi16(top),
                );
                halves(transmute::<__m256i, [[i16; 8]; 2]>(v))
            }
        }
        type Taps = [__m256i; 4];
        #[inline(always)]
        fn taps(self, by: &[i16; 8]) -> [__m256i; 4] {
            self.of_bytes(by)
        }
        #[inline(always)]
        fn along<const E: usize, const FEW: bool>(
            self,
            line: &[u8],
            by: &[__m256i; 4],
        ) -> Eights<u8, E> {
            // SAFETY: as above; what is read lies in the slices.
            unsafe {
                let eight = |from: usize| _mm_loadu_si128(line[from..from + 16].as_ptr().cast());
                let first = eight(0);
                // (The second half only where there is one.)
                let v = _mm256_set_m128i(if E > 1 { eight(8) } else { first }, first);
                // Each byte and the one after it, from every place on; and the same two further on.
                const NEXT: [i8; 16] = [0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8];
                let next = _mm256_broadcastsi128_si256(transmute::<[i8; 16], __m128i>(NEXT));
                let mut sum = _mm256_setzero_si256();
                for (k, by) in by.iter().enumerate() {
                    let at = _mm256_add_epi8(next, _mm256_set1_epi8(2 * k as i8));
                    let two = _mm256_shuffle_epi8(v, at);
                    sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16(two, *by));
                }
                settled(sum)
            }
        }
        #[inline(always)]
        fn down<'a, const E: usize>(
            self,
            before: [&Eights<u8, E>; 7],
            lines: impl Iterator<Item = (&'a Eights<u8, E>, &'a mut Eights<u8, E>)>,
            by: &[__m256i; 4],
            second: bool,
        ) {
            // SAFETY: as above.
            unsafe {
                let of = |line: &Eights<u8, E>| transmute::<[u8; 16], __m128i>(joined(line));
                let before = before.map(of);
                // Of seven pairs of neighbouring lines every other one counts, and the next line
                // begins with the ones between.
                let pairs = std::array::from_fn(|i| paired::<E>(before[i], before[i + 1]));
                let [mut a, mut b, mut c, mut d, mut e, mut f] = pairs;
                let (mut g, mut last): (__m256i, __m128i);
                last = before[6];
                // (Seven steps written out: so none of them moves from one register to another.)
                let mut lines = lines;
                macro_rules! step {
                    ($first:ident $third:ident $fifth:ident $new:ident) => {
                        let Some((line, out)) = lines.next() else {
                            return;
                        };
                        let line = of(line);
                        $new = paired::<E>(last, line);
                        last = line;
                        let mut sum = _mm256_maddubs_epi16($first, by[0]);
                        sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16($third, by[1]));
                        sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16($fifth, by[2]));
                        sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16($new, by[3]));
                        put(out, &settled(sum), second);
                    };
                }
                loop {
                    step!(a c e g);
                    step!(b d f a);
                    step!(c e g b);
                    step!(d f a c);
                    step!(e g b d);
                    step!(f a c e);
                    step!(g b d f);
                }
            }
        }
        #[inline(always)]
        fn blend<const E: usize, const FEW: bool>(
            self,
            from: [Eights<i16, E>; 8],
            by: &[__m256i; 4],
            top: i16,
        ) -> Eights<i16, E> {
            // SAFETY: as above.
            unsafe {
                let line = |k: usize| transmute::<[[i16; 8]; 2], __m256i>(both(from[k]));
                let mut sums = [_mm256_set1_epi32(64); 2];
                for k in [0, 2, 4, 6] {
                    let (a, b, by) = (line(k), line(k + 1), by[k / 2]);
                    let low = _mm256_madd_epi16(_mm256_unpacklo_epi16(a, b), by);
                    let high = _mm256_madd_epi16(_mm256_unpackhi_epi16(a, b), by);
                    sums = [
                        _mm256_add_epi32(sums[0], low),
                        _mm256_add_epi32(sums[1], high),
                    ];
                }
                let v = _mm256_packs_epi32(
                    _mm256_srai_epi32::<7>(sums[0]),
                    _mm256_srai_epi32::<7>(sums[1]),
                );
                let v = _mm256_min_epi16(
                    _mm256_max_epi16(v, _mm256_setzero_si256()),
                    _mm256_set1_epi16(top),
                );
                halves(transmute::<__m256i, [[i16; 8]; 2]>(v))
            }
        }
        /// Weights two by two, as their numbers and as their bytes.
        type Halved<const N: usize> = [__m256i; 4];
        /// Mixed byte by byte, or number by number: the lower half of each and the upper half.
        type Line<const E: usize> = __m256i;
        type Row<const E: usize> = [__m256i; 2];
        type Sums<const E: usize> = __m256i;
        #[inline(always)]
        fn halved<const N: usize>(self, by: &[i8; 8]) -> [__m256i; 4] {
            std::array::from_fn(|i| {
                let of = |i: usize| if i < N { by[4 - N / 2 + i] as u8 } else { 0 };
                let pair = i16::from_le_bytes([of(i * 2), of(i * 2 + 1)]);
                // SAFETY: as above.
                unsafe { _mm256_set1_epi16(pair) }
            })
        }
        #[inline(always)]
        fn line<const E: usize>(self, above: &Eights<u8, E>, v: &Eights<u8, E>) -> __m256i {
            // SAFETY: as above.
            unsafe {
                let of = |line| transmute::<[u8; 16], __m128i>(joined(line));
                paired::<E>(of(above), of(v))
            }
        }
        #[inline(always)]
        fn row<const E: usize>(self, above: &Eights<i16, E>, v: &Eights<i16, E>) -> [__m256i; 2] {
            // SAFETY: as above.
            unsafe {
                if E == 1 {
                    let [a, b] = [above, v].map(|v| transmute::<[i16; 8], __m128i>(v[0]));
                    let (low, high) = (_mm_unpacklo_epi16(a, b), _mm_unpackhi_epi16(a, b));
                    return [_mm256_set_m128i(high, low); 2];
                }
                let [a, b] = [above, v].map(|v| transmute::<[[i16; 8]; 2], __m256i>(both(*v)));
                [_mm256_unpacklo_epi16(a, b), _mm256_unpackhi_epi16(a, b)]
            }
        }
        #[inline(always)]
        fn sum_lines<const N: usize, const E: usize>(
            self,
            lines: [__m256i; N],
            by: &[__m256i; 4],
        ) -> __m256i {
            // SAFETY: as above.
            unsafe {
                let mut sum = _mm256_maddubs_epi16(lines[1], by[0]);
                for k in (3..N).step_by(2) {
                    sum = _mm256_add_epi16(sum, _mm256_maddubs_epi16(lines[k], by[k / 2]));
                }
                sum
            }
        }
        #[inline(always)]
        fn sum_along<const N: usize, const E: usize, const FEW: bool>(
            self,
            line: &[u8],
            by: &[__m256i; 4],
        ) -> __m256i {
            /// Every two bytes that follow each other, from one on: for eight places.
            const fn twos(from: usize) -> [u8; 32] {
                let mut all = [0; 32];
                let mut i = 0;
                while i < 32 {
                    all[i] = (from + (i % 16).div_ceil(2)) as u8;
                    i += 1;
                }
                all
            }
            const PLACES: [[u8; 32]; 7] = [
                twos(0),
                twos(1),
                twos(2),
                twos(3),
                twos(4),
                twos(5),
                twos(6),
            ];
            // SAFETY: as above; what is read lies in the slices.
            unsafe {
                let first = _mm_loadu_si128(line[..16].as_ptr().cast());
                let line = match E {
                    1 => _mm256_castsi128_si256(first),
                    _ => _mm256_set_m128i(_mm_loadu_si128(line[8..24].as_ptr().cast()), first),
                };
                let of = |k: usize| {
                    let places = transmute::<[u8; 32], __m256i>(PLACES[4 - N / 2 + k]);
                    _mm256_maddubs_epi16(_mm256_shuffle_epi8(line, places), by[k / 2])
                };
                let mut sum = of(0);
                for k in (2..N).step_by(2) {
                    sum = _mm256_add_epi16(sum, of(k));
                }
                sum
            }
        }
        #[inline(always)]
        fn own_sums(self, line: &[u8; 16], by: [&[i8; 8]; 8]) -> [i16; 8] {
            // Two and two bytes that do not lie beside each other: so no sum of two is too large. (No
            // two weights that are both large do.)
            const PLACES: [[u8; 16]; 4] = {
                let (mut all, order) = ([[0; 16]; 4], [0, 2, 1, 3, 4, 6, 5, 7]);
                let mut i = 0;
                while i < 64 {
                    all[i / 16][i % 16] = (i / 8) as u8 + order[i % 8];
                    i += 1;
                }
                all
            };
            const ORDER: [u8; 16] = [0, 2, 1, 3, 4, 6, 5, 7, 8, 10, 9, 11, 12, 14, 13, 15];
            // SAFETY: as above; what is read lies behind references.
            unsafe {
                let of = |v: [u8; 16]| transmute::<[u8; 16], __m128i>(v);
                let line = _mm256_broadcastsi128_si256(of(*line));
                let order = _mm256_broadcastsi128_si256(of(ORDER));
                let ones = _mm256_set1_epi16(1);
                let four = |i: usize| {
                    let from = _mm256_set_m128i(of(PLACES[i / 2 + 1]), of(PLACES[i / 2]));
                    let by = _mm256_shuffle_epi8(
                        four_weights([by[i], by[i + 1], by[i + 2], by[i + 3]]),
                        order,
                    );
                    let sums = _mm256_maddubs_epi16(_mm256_shuffle_epi8(line, from), by);
                    _mm256_madd_epi16(sums, ones)
                };
                let sums = _mm256_hadd_epi32(four(0), four(4));
                let sums = in_order(_mm256_sub_epi32(sums, _mm256_set1_epi32(128 * 128)));
                transmute::<__m128i, [i16; 8]>(sums)
            }
        }
        #[inline(always)]
        fn own_numbers<const BY: i32>(self, line: &[i16; 16], by: [&[i8; 8]; 8]) -> [i16; 8] {
            // SAFETY: as above; what is read lies in the slices.
            unsafe {
                let two = |i: usize| {
                    let of = |i: usize| _mm_loadu_si128(line[i..i + 8].as_ptr().cast());
                    let by = _mm_unpacklo_epi64(eight_bytes(by[i]), eight_bytes(by[i + 1]));
                    _mm256_madd_epi16(_mm256_set_m128i(of(i + 1), of(i)), _mm256_cvtepi8_epi16(by))
                };
                // (Of the first two and the next two, in either half: and so on.)
                let one = _mm256_hadd_epi32(two(0), two(2));
                let other = _mm256_hadd_epi32(two(4), two(6));
                let sums = _mm256_hadd_epi32(one, other);
                let more = _mm256_set1_epi32(1 << BY >> 1);
                let sums = _mm256_srai_epi32::<BY>(_mm256_add_epi32(sums, more));
                // (Places 0, 2, 4, 6 and then 1, 3, 5, 7.)
                let both = _mm_packs_epi32(
                    _mm256_castsi256_si128(sums),
                    _mm256_extracti128_si256::<1>(sums),
                );
                const TURNS: [u8; 16] = [0, 1, 8, 9, 2, 3, 10, 11, 4, 5, 12, 13, 6, 7, 14, 15];
                let turns = transmute::<[u8; 16], __m128i>(TURNS);
                transmute::<__m128i, [i16; 8]>(_mm_shuffle_epi8(both, turns))
            }
        }
        #[inline(always)]
        fn own_down<const BY: i32>(self, rows: [&[i16; 8]; 8], by: [&[i8; 8]; 8]) -> [i16; 8] {
            // SAFETY: as above.
            unsafe {
                // The weights turned: two of each place for every two lines.
                let two = |i: usize| _mm_unpacklo_epi16(eight_bytes(by[i]), eight_bytes(by[i + 1]));
                let (a, b, c, d) = (two(0), two(2), two(4), two(6));
                let (ab, ab2) = (_mm_unpacklo_epi32(a, b), _mm_unpackhi_epi32(a, b));
                let (cd, cd2) = (_mm_unpacklo_epi32(c, d), _mm_unpackhi_epi32(c, d));
                let lines = |i: usize, by: __m128i| {
                    let [one, other] =
                        [rows[i], rows[i + 1]].map(|row| transmute::<[i16; 8], __m128i>(*row));
                    let low = _mm_unpacklo_epi16(one, other);
                    let both = _mm256_set_m128i(_mm_unpackhi_epi16(one, other), low);
                    _mm256_madd_epi16(both, _mm256_cvtepi8_epi16(by))
                };
                let one = _mm256_add_epi32(
                    lines(0, _mm_unpacklo_epi64(ab, cd)),
                    lines(2, _mm_unpackhi_epi64(ab, cd)),
                );
                let other = _mm256_add_epi32(
                    lines(4, _mm_unpacklo_epi64(ab2, cd2)),
                    lines(6, _mm_unpackhi_epi64(ab2, cd2)),
                );
                let more = _mm256_set1_epi32(1 << BY >> 1);
                let sums = _mm256_add_epi32(_mm256_add_epi32(one, other), more);
                let sums = _mm256_srai_epi32::<BY>(sums);
                let (low, high) = (
                    _mm256_castsi256_si128(sums),
                    _mm256_extracti128_si256::<1>(sums),
                );
                transmute::<__m128i, [i16; 8]>(_mm_packs_epi32(low, high))
            }
        }
        #[inline(always)]
        fn begun<const E: usize>(self, sums: __m256i) -> Eights<i16, E> {
            // SAFETY: as above.
            unsafe {
                let sums = _mm256_add_epi16(sums, _mm256_set1_epi16(2 - 8192));
                halves(transmute::<__m256i, [[i16; 8]; 2]>(_mm256_srai_epi16::<2>(
                    sums,
                )))
            }
        }
        #[inline(always)]
        fn ended<const E: usize>(self, sums: __m256i) -> Eights<u8, E> {
            // SAFETY: as above.
            unsafe {
                let v = _mm256_add_epi16(sums, _mm256_set1_epi16(32));
                nearest(_mm256_srai_epi16::<6>(v))
            }
        }
        #[inline(always)]
        fn bytes<const E: usize, const BY: i32>(self, v: Eights<i16, E>) -> Eights<u8, E> {
            if E == 1 {
                return Usual.bytes::<E, BY>(v);
            }
            // SAFETY: as above.
            unsafe {
                let v = transmute::<[[i16; 8]; 2], __m256i>(both(v));
                let more = _mm256_set1_epi16((128 << BY) + (1 << BY >> 1));
                nearest(_mm256_srai_epi16::<BY>(_mm256_adds_epi16(v, more)))
            }
        }
        #[inline(always)]
        fn whole_bytes<const E: usize>(self, v: Eights<i16, E>) -> Eights<u8, E> {
            if E == 1 {
                return Usual.whole_bytes(v);
            }
            // SAFETY: as above.
            unsafe {
                let v = transmute::<[[i16; 8]; 2], __m256i>(both(v));
                nearest(_mm256_adds_epi16(v, _mm256_set1_epi16(128)))
            }
        }
        #[inline(always)]
        fn sum<const E: usize>(self, v: &Eights<i16, E>, other: &Eights<i16, E>) -> Eights<i16, E> {
            // SAFETY: as above.
            unsafe {
                let [v, other] = [v, other].map(|v| transmute::<[[i16; 8]; 2], __m256i>(both(*v)));
                halves(transmute::<__m256i, [[i16; 8]; 2]>(_mm256_adds_epi16(
                    v, other,
                )))
            }
        }
        #[inline(always)]
        fn mixed<const E: usize, const BY: i32>(
            self,
            v: &Eights<i16, E>,
            other: &Eights<i16, E>,
            by: &Eights<u8, E>,
        ) -> Eights<i16, E> {
            // SAFETY: as above.
            unsafe {
                let by = _mm256_cvtepu8_epi16(transmute::<[u8; 16], __m128i>(joined(by)));
                let rest = _mm256_sub_epi16(_mm256_set1_epi16(64), by);
                let [v, other] = [v, other].map(|v| transmute::<[[i16; 8]; 2], __m256i>(both(*v)));
                let end = |sums| {
                    _mm256_srai_epi32::<BY>(_mm256_add_epi32(sums, _mm256_set1_epi32(1 << BY >> 1)))
                };
                let low = _mm256_madd_epi16(
                    _mm256_unpacklo_epi16(v, other),
                    _mm256_unpacklo_epi16(by, rest),
                );
                let high = _mm256_madd_epi16(
                    _mm256_unpackhi_epi16(v, other),
                    _mm256_unpackhi_epi16(by, rest),
                );
                halves(transmute::<__m256i, [[i16; 8]; 2]>(_mm256_packs_epi32(
                    end(low),
                    end(high),
                )))
            }
        }
        #[inline(always)]
        fn sum_rows<const N: usize, const E: usize, const BY: i32, const FEW: bool>(
            self,
            rows: [[__m256i; 2]; N],
            by: &[__m256i; 4],
        ) -> Eights<i16, E> {
            // SAFETY: as above.
            unsafe {
                let sum = |half: usize| {
                    let mut sum = _mm256_madd_epi16(rows[1][half], by[0]);
                    for k in (3..N).step_by(2) {
                        sum = _mm256_add_epi32(sum, _mm256_madd_epi16(rows[k][half], by[k / 2]));
                    }
                    _mm256_srai_epi32::<BY>(_mm256_add_epi32(sum, _mm256_set1_epi32(1 << BY >> 1)))
                };
                let low = sum(0);
                if E == 1 {
                    let (low, high) = (
                        _mm256_castsi256_si128(low),
                        _mm256_extracti128_si256::<1>(low),
                    );
                    return halves([transmute::<__m128i, [i16; 8]>(_mm_packs_epi32(low, high)); 2]);
                }
                halves(transmute::<__m256i, [[i16; 8]; 2]>(_mm256_packs_epi32(
                    low,
                    sum(1),
                )))
            }
        }
        #[inline(always)]
        fn move_bytes(self, out: &mut [u8], v: &[u8], others: [&[u8]; 2], by: [i8; 4]) {
            let [low, lower, higher, high] = by;
            let table = [low, lower, 0, higher, high, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
            in_steps!(u8; 32, out, v, others, |v, a, b| {
                // SAFETY: as above.
                unsafe {
                    let table = _mm256_broadcastsi128_si256(transmute::<[i8; 16], __m128i>(table));
                    // (Bytes compare as signed ones: all are moved for that.)
                    let half = _mm256_set1_epi8(-128);
                    let [v, a, b] = [v, a, b]
                        .map(|v| _mm256_xor_si256(transmute::<[u8; 32], __m256i>(v), half));
                    let sign = |other| {
                        _mm256_sub_epi8(_mm256_cmpgt_epi8(other, v), _mm256_cmpgt_epi8(v, other))
                    };
                    let place =
                        _mm256_add_epi8(_mm256_add_epi8(sign(a), sign(b)), _mm256_set1_epi8(2));
                    let moved = _mm256_adds_epi8(v, _mm256_shuffle_epi8(table, place));
                    transmute::<__m256i, [u8; 32]>(_mm256_xor_si256(moved, half))
                }
            });
        }
        #[inline(always)]
        fn move_numbers(
            self,
            out: &mut [u16],
            v: &[u16],
            others: [&[u16]; 2],
            by: [i16; 4],
            top: i16,
        ) {
            let [low, lower, higher, high] = by;
            let table = [low, lower, 0, higher, high, 0, 0, 0];
            in_steps!(u16; 16, out, v, others, |v, a, b| {
                // SAFETY: as above.
                unsafe {
                    let table = _mm256_broadcastsi128_si256(transmute::<[i16; 8], __m128i>(table));
                    let [v, a, b] = [v, a, b].map(|v| transmute::<[u16; 16], __m256i>(v));
                    let sign = |other| {
                        _mm256_sub_epi16(_mm256_cmpgt_epi16(other, v), _mm256_cmpgt_epi16(v, other))
                    };
                    let place = _mm256_add_epi16(sign(a), sign(b));
                    // The two bytes of the number in that place of the table.
                    let bytes = _mm256_add_epi16(
                        _mm256_mullo_epi16(place, _mm256_set1_epi16(0x0202)),
                        _mm256_set1_epi16(0x0504),
                    );
                    let moved = _mm256_add_epi16(v, _mm256_shuffle_epi8(table, bytes));
                    let (zero, top) = (_mm256_setzero_si256(), _mm256_set1_epi16(top));
                    let moved = _mm256_min_epi16(_mm256_max_epi16(moved, zero), top);
                    transmute::<__m256i, [u16; 16]>(moved)
                }
            });
        }

        /// Two times eight numbers, or eight and whatever.
        type Six<const E: usize> = __m256i;
        type Sixes<const E: usize> = __m256i;
        #[inline(always)]
        fn six<const E: usize>(self, line: &Eights<u8, E>) -> __m256i {
            // SAFETY: as above.
            unsafe { _mm256_cvtepu8_epi16(transmute::<[u8; 16], __m128i>(joined(line))) }
        }
        #[inline(always)]
        fn sixes<const E: usize>(self, [a, b, c, d, e, f]: [__m256i; 6]) -> __m256i {
            // SAFETY: as above.
            unsafe {
                let (beside, middle) = (_mm256_add_epi16(b, e), _mm256_add_epi16(c, d));
                let middle = _mm256_mullo_epi16(middle, _mm256_set1_epi16(20));
                let beside = _mm256_mullo_epi16(beside, _mm256_set1_epi16(5));
                _mm256_sub_epi16(_mm256_add_epi16(_mm256_add_epi16(a, f), middle), beside)
            }
        }
        #[inline(always)]
        fn kept<const E: usize>(self, sums: __m256i) -> Eights<i16, E> {
            // SAFETY: as above.
            halves(unsafe { transmute::<__m256i, [[i16; 8]; 2]>(sums) })
        }
        #[inline(always)]
        fn again<const E: usize>(self, sums: &Eights<i16, E>) -> __m256i {
            // SAFETY: as above.
            unsafe { transmute::<[[i16; 8]; 2], __m256i>(both(*sums)) }
        }
        #[inline(always)]
        fn half_way<const E: usize>(self, sums: __m256i) -> Eights<u8, E> {
            // SAFETY: as above.
            unsafe { rounded::<E, 5>(sums) }
        }
        #[inline(always)]
        fn in_the_middle<const E: usize>(self, [a, b, c, d, e, f]: [__m256i; 6]) -> Eights<u8, E> {
            // SAFETY: as above.
            unsafe {
                // (As the usual way has it.)
                let (a, b, c) = (
                    _mm256_add_epi16(a, f),
                    _mm256_add_epi16(b, e),
                    _mm256_add_epi16(c, d),
                );
                let part = _mm256_srai_epi16::<2>(_mm256_sub_epi16(a, b));
                let part = _mm256_adds_epi16(_mm256_sub_epi16(part, b), c);
                rounded::<E, 6>(_mm256_add_epi16(_mm256_srai_epi16::<2>(part), c))
            }
        }
        #[inline(always)]
        fn blended<const N: usize, const E: usize>(
            self,
            of: [Eights<u8, E>; N],
            by: [u8; N],
        ) -> Eights<u8, E> {
            // SAFETY: as above.
            unsafe {
                let line = |k: usize| transmute::<[u8; 16], __m128i>(joined(&of[k]));
                let mut sums = _mm256_setzero_si256();
                for k in (0..N).step_by(2) {
                    let by = _mm256_set1_epi16(i16::from_le_bytes([by[k], by[k + 1]]));
                    let two = paired::<E>(line(k), line(k + 1));
                    sums = _mm256_add_epi16(sums, _mm256_maddubs_epi16(two, by));
                }
                rounded::<E, 6>(sums)
            }
        }
        #[inline(always)]
        fn balanced<const E: usize>(
            self,
            [one, other]: [&Eights<u8, E>; 2],
            by: [i16; 2],
        ) -> Eights<u8, E> {
            // SAFETY: as above.
            unsafe {
                let one = _mm256_mullo_epi16(self.six(one), _mm256_set1_epi16(by[0]));
                let other = _mm256_mullo_epi16(self.six(other), _mm256_set1_epi16(by[1]));
                rounded::<E, 6>(_mm256_add_epi16(one, other))
            }
        }

        #[inline(always)]
        fn deep_sixes<const E: usize>(self, of: [__m256i; 6]) -> __m256i {
            // SAFETY: as above.
            unsafe { _mm256_sub_epi16(self.sixes::<E>(of), _mm256_set1_epi16(super::LESS)) }
        }
        #[inline(always)]
        fn deep_half_way<const E: usize>(self, sums: __m256i, top: i16) -> Eights<i16, E> {
            // SAFETY: as above.
            unsafe {
                let v = _mm256_srai_epi16::<5>(_mm256_add_epi16(sums, _mm256_set1_epi16(16)));
                within(v, top)
            }
        }
        #[inline(always)]
        fn deep_in_the_middle<const E: usize>(
            self,
            [a, b, c, d, e, f]: [__m256i; 6],
            top: i16,
        ) -> Eights<i16, E> {
            // SAFETY: as above.
            unsafe {
                // (The two outermost have weights of 16 bits that their sum does not fit in.)
                let pair = |one: i16, other: i16| {
                    _mm256_set1_epi32(i32::from(other) << 16 | i32::from(one as u16))
                };
                let by = [pair(1, -5), pair(20, 20), pair(-5, 1)];
                let sums = |a, c, e| {
                    let (a, c) = (_mm256_madd_epi16(a, by[0]), _mm256_madd_epi16(c, by[1]));
                    let all = _mm256_add_epi32(_mm256_add_epi32(a, c), _mm256_madd_epi16(e, by[2]));
                    _mm256_srai_epi32::<10>(_mm256_add_epi32(all, _mm256_set1_epi32(512)))
                };
                let low = sums(
                    _mm256_unpacklo_epi16(a, b),
                    _mm256_unpacklo_epi16(c, d),
                    _mm256_unpacklo_epi16(e, f),
                );
                let high = sums(
                    _mm256_unpackhi_epi16(a, b),
                    _mm256_unpackhi_epi16(c, d),
                    _mm256_unpackhi_epi16(e, f),
                );
                within(_mm256_packs_epi32(low, high), top)
            }
        }
        #[inline(always)]
        fn deep_blended<const N: usize, const E: usize>(
            self,
            of: [Eights<i16, E>; N],
            by: [u8; N],
        ) -> Eights<i16, E> {
            // SAFETY: as above.
            unsafe {
                let mut sum = _mm256_set1_epi16(32);
                for k in 0..N {
                    let by = _mm256_set1_epi16(i16::from(by[k]));
                    sum = _mm256_add_epi16(sum, _mm256_mullo_epi16(self.again(&of[k]), by));
                }
                self.kept(_mm256_srli_epi16::<6>(sum))
            }
        }
    }
    /// A 32nd of [`super::LESS`] more, between 0 and `top`.
    ///
    /// # Safety
    /// The processor has AVX2.
    #[inline(always)]
    unsafe fn within<const E: usize>(v: __m256i, top: i16) -> Eights<i16, E> {
        // SAFETY: as above.
        unsafe {
            let v = _mm256_add_epi16(v, _mm256_set1_epi16(super::LESS >> 5));
            let v = _mm256_max_epi16(v, _mm256_setzero_si256());
            let v = _mm256_min_epi16(v, _mm256_set1_epi16(top));
            halves(transmute::<__m256i, [[i16; 8]; 2]>(v))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// `N` weights that come to 64, with lines one below the other and with samples in a row.
    fn check_halved<K: Kit, const N: usize>(
        kit: K,
        bytes: &[Eights<u8, 2>; 8],
        numbers: &[Eights<i16, 2>; 8],
        by: [i8; N],
    ) {
        let begun = |sum: i32| (((sum + 2) >> 2) - 2048) as i16;
        let ended = |sum: i32| ((sum + 32) >> 6).clamp(0, 255) as u8;
        let mut eight = [0; 8];
        eight[4 - N / 2..4 + N / 2].copy_from_slice(&by);
        let ready = kit.halved(&eight);
        let above = |k: usize| k.saturating_sub(1);
        let sum = |e: usize, i: usize| -> i32 {
            let each = bytes.iter().zip(by);
            each.map(|(v, by)| i32::from(v[e][i]) * i32::from(by)).sum()
        };
        let both = |of: &dyn Fn(usize, usize) -> i32| -> Eights<i32, 2> {
            std::array::from_fn(|e| std::array::from_fn(|i| of(e, i)))
        };
        let right = both(&sum);
        let lines = std::array::from_fn(|k| kit.line(&bytes[above(k)], &bytes[k]));
        let sums = kit.sum_lines::<N, 2>(lines, &ready);
        assert_eq!(kit.begun::<2>(sums), right.map(|half| half.map(begun)));
        assert_eq!(kit.ended::<2>(sums), right.map(|half| half.map(ended)));
        let lines = std::array::from_fn(|k| kit.line(&[bytes[above(k)][1]], &[bytes[k][1]]));
        let sums = kit.sum_lines::<N, 1>(lines, &ready);
        assert_eq!(kit.begun::<1>(sums), [right[1].map(begun)]);
        assert_eq!(kit.ended::<1>(sums), [right[1].map(ended)]);

        let line: Vec<u8> = bytes.as_flattened().as_flattened()[..24].to_vec();
        let right = both(&|e, i| -> i32 {
            let each = line[4 - N / 2 + e * 8 + i..].iter().zip(by);
            each.map(|(v, by)| i32::from(*v) * i32::from(by)).sum()
        });
        let sums = kit.sum_along::<N, 2, false>(&line, &ready);
        assert_eq!(kit.begun::<2>(sums), right.map(|half| half.map(begun)));
        let sums = kit.sum_along::<N, 1, false>(&line[8..], &ready);
        assert_eq!(kit.ended::<1>(sums), [right[1].map(ended)]);
        let sums = kit.sum_along::<N, 1, true>(&line, &ready);
        assert_eq!(kit.begun::<1>(sums)[0][..4], right[0].map(begun)[..4]);

        let right = both(&|e, i| -> i32 {
            let each = numbers.iter().zip(by);
            let sum: i32 = each.map(|(v, by)| i32::from(v[e][i]) * i32::from(by)).sum();
            ((sum + 32) >> 6).clamp(-32768, 32767)
        })
        .map(|half| half.map(|v| v as i16));
        let ready = kit.of_numbers(&by.map(i16::from));
        let rows = std::array::from_fn(|k| kit.row(&numbers[above(k)], &numbers[k]));
        assert_eq!(kit.sum_rows::<N, 2, 6, false>(rows, &ready), right);
        let rows = std::array::from_fn(|k| kit.row(&[numbers[above(k)][1]], &[numbers[k][1]]));
        assert_eq!(kit.sum_rows::<N, 1, 6, false>(rows, &ready), [right[1]]);
        let few = kit.sum_rows::<N, 1, 6, true>(rows, &ready);
        assert_eq!(few[0][..4], right[1][..4]);
        let nearest = |v: i16| (((i32::from(v) + 16) >> 5) + 128).clamp(0, 255) as u8;
        let right = numbers[0].map(|half| half.map(nearest));
        assert_eq!(kit.bytes::<2, 5>(numbers[0]), right);
        assert_eq!(kit.bytes::<1, 5>([numbers[0][1]]), [right[1]]);
        let sum = |e: usize, i: usize| numbers[0][e][i].saturating_add(numbers[1][e][i]);
        let right: Eights<i16, 2> = std::array::from_fn(|e| std::array::from_fn(|i| sum(e, i)));
        assert_eq!(kit.sum(&numbers[0], &numbers[1]), right);
        assert_eq!(kit.sum(&[numbers[0][1]], &[numbers[1][1]]), [right[1]]);
        let by = bytes[0].map(|half| half.map(|v| v % 65));
        let right = both(&|e, i| {
            let by = i32::from(by[e][i]);
            let [a, b] = [numbers[0], numbers[1]].map(|v| i32::from(v[e][i]));
            (a * by + b * (64 - by) + 512) >> 10
        })
        .map(|half| half.map(|v| v as i16));
        assert_eq!(kit.mixed::<2, 10>(&numbers[0], &numbers[1], &by), right);
        let half = kit.mixed::<1, 10>(&[numbers[0][1]], &[numbers[1][1]], &[by[1]]);
        assert_eq!(half, [right[1]]);
        let small = numbers[0].map(|half| half.map(|v| v >> 6));
        let right = small.map(|half| half.map(|v| (v + 128).clamp(0, 255) as u8));
        assert_eq!(kit.whole_bytes(small), right);
        assert_eq!(kit.whole_bytes([small[1]]), [right[1]]);
    }
    /// The same of samples of 10 bits.
    fn check_deep_sixes<K: Kit>(kit: K, lines: &[Eights<i16, 2>; 8]) {
        const BY: [i32; 6] = [1, -5, 20, 20, -5, 1];
        let each = |of: &dyn Fn(usize, usize) -> i32| -> Eights<i16, 2> {
            std::array::from_fn(|e| std::array::from_fn(|i| of(e, i).clamp(0, 1023) as i16))
        };
        let six = |k: usize| (0..6).map(move |i| &lines[(k * 5 + i) % 8]);
        let sum = |k: usize, e: usize, i: usize| -> i32 {
            six(k).zip(BY).map(|(v, by)| i32::from(v[e][i]) * by).sum()
        };
        let sums = |k: usize| {
            let mut lines = six(k).map(|line| kit.again::<2>(line));
            kit.deep_sixes::<2>([0; 6].map(|_| lines.next().expect("six")))
        };
        let half = |k: usize| {
            let mut lines = six(k).map(|line| kit.again::<1>(&[line[1]]));
            kit.deep_sixes::<1>([0; 6].map(|_| lines.next().expect("six")))
        };
        for k in 0..6 {
            let right = each(&|e, i| (sum(k, e, i) + 16) >> 5);
            assert_eq!(kit.deep_half_way::<2>(sums(k), 1023), right);
            assert_eq!(kit.deep_half_way::<1>(half(k), 1023), [right[1]]);
        }
        let right = each(&|e, i| {
            let all: i32 = (0..6).map(|k| sum(k, e, i) * BY[k]).sum();
            (all + 512) >> 10
        });
        let all = [sums(0), sums(1), sums(2), sums(3), sums(4), sums(5)];
        assert_eq!(kit.deep_in_the_middle::<2>(all, 1023), right);
        let all = [half(0), half(1), half(2), half(3), half(4), half(5)];
        assert_eq!(kit.deep_in_the_middle::<1>(all, 1023), [right[1]]);
        let by = [lines[7][0][0] as u8 % 9, lines[7][0][1] as u8 % 9];
        let four = [
            (8 - by[0]) * (8 - by[1]),
            by[0] * (8 - by[1]),
            (8 - by[0]) * by[1],
            by[0] * by[1],
        ];
        let right = each(&|e, i| {
            let all = four.iter().zip(lines);
            let sum: i32 = all.map(|(by, v)| i32::from(*by) * i32::from(v[e][i])).sum();
            (sum + 32) >> 6
        });
        let of: [Eights<i16, 2>; 4] = std::array::from_fn(|k| lines[k]);
        assert_eq!(kit.deep_blended(of, four), right);
        assert_eq!(kit.deep_blended(of.map(|v| [v[1]]), four), [right[1]]);
    }
    /// H.264's sums of six, once and twice, and of parts of 64.
    fn check_sixes<K: Kit>(kit: K, bytes: &[Eights<u8, 2>; 8]) {
        const BY: [i32; 6] = [1, -5, 20, 20, -5, 1];
        let each = |of: &dyn Fn(usize, usize) -> i32| -> Eights<u8, 2> {
            std::array::from_fn(|e| std::array::from_fn(|i| of(e, i).clamp(0, 255) as u8))
        };
        // From line `k` on, whose bytes stand for six others by turns: so all are as large as can be at times.
        let line = |k: usize| &bytes[k % 8];
        let six = |k: usize| (0..6).map(move |i| line(k * 5 + i));
        let sum = |k: usize, e: usize, i: usize| -> i32 {
            six(k).zip(BY).map(|(v, by)| i32::from(v[e][i]) * by).sum()
        };
        let sums = |k: usize| {
            let mut lines = six(k).map(|line| kit.six(line));
            kit.sixes::<2>([0; 6].map(|_| lines.next().expect("six")))
        };
        let half = |k: usize| {
            let mut lines = six(k).map(|line| kit.six(&[line[1]]));
            kit.sixes::<1>([0; 6].map(|_| lines.next().expect("six")))
        };
        for k in 0..6 {
            let right = std::array::from_fn(|e| std::array::from_fn(|i| sum(k, e, i) as i16));
            assert_eq!(kit.kept::<2>(sums(k)), right);
            assert_eq!(kit.kept::<1>(half(k)), [right[1]]);
            assert_eq!(kit.kept::<2>(kit.again(&right)), right);
            let right = each(&|e, i| (sum(k, e, i) + 16) >> 5);
            assert_eq!(kit.half_way::<2>(sums(k)), right);
            assert_eq!(kit.half_way::<1>(half(k)), [right[1]]);
        }
        let right = each(&|e, i| {
            let all: i32 = (0..6).map(|k| sum(k, e, i) * BY[k]).sum();
            (all + 512) >> 10
        });
        let all = [sums(0), sums(1), sums(2), sums(3), sums(4), sums(5)];
        assert_eq!(kit.in_the_middle::<2>(all), right);
        let all = [half(0), half(1), half(2), half(3), half(4), half(5)];
        assert_eq!(kit.in_the_middle::<1>(all), [right[1]]);

        let by = [bytes[7][0][0] % 9, bytes[7][0][1] % 9];
        let four = [
            (8 - by[0]) * (8 - by[1]),
            by[0] * (8 - by[1]),
            (8 - by[0]) * by[1],
            by[0] * by[1],
        ];
        let right = each(&|e, i| {
            let all = four.iter().zip(bytes);
            let sum: i32 = all.map(|(by, v)| i32::from(*by) * i32::from(v[e][i])).sum();
            (sum + 32) >> 6
        });
        let of: [Eights<u8, 2>; 4] = std::array::from_fn(|k| bytes[k]);
        assert_eq!(kit.blended(of, four), right);
        assert_eq!(kit.blended(of.map(|v| [v[1]]), four), [right[1]]);
        let two = [8 * by[0], 64 - 8 * by[0]];
        let [a, b] = [bytes[0], bytes[1]];
        let both = |by: [i32; 2]| {
            each(&|e, i| (i32::from(a[e][i]) * by[0] + i32::from(b[e][i]) * by[1] + 32) >> 6)
        };
        let right = both(two.map(i32::from));
        assert_eq!(kit.blended([a, b], two), right);
        assert_eq!(kit.blended([[a[1]], [b[1]]], two), [right[1]]);
        for second in [32, 0, 64, -64, 128, i32::from(bytes[7][1][0]) % 193 - 64] {
            let by = [64 - second, second];
            let right = both(by);
            let by = by.map(|by| by as i16);
            assert_eq!(kit.balanced([&a, &b], by), right, "{by:?}");
            assert_eq!(kit.balanced([&[a[1]], &[b[1]]], by), [right[1]], "{by:?}");
        }
    }
    /// Every way gives what the plain one does.
    fn check<K: Kit>(kit: K) {
        let mut rng = Rng(9);
        for round in 0..3000 {
            let bytes: [Eights<u8, 2>; 8] = [0; 8].map(|_| {
                [0; 2].map(|_| {
                    [0; 8].map(|_| (rng.next() as u8) | if round % 7 == 0 { 0xf0 } else { 0 })
                })
            });
            let numbers: [Eights<i16, 2>; 8] =
                [0; 8].map(|_| [0; 2].map(|_| [0; 8].map(|_| rng.next() as i16 >> (round % 4))));
            for by in [
                [-1, 4, -10, 58, 17, -5, 1, 0],
                [-1, 4, -11, 40, 40, -11, 4, -1],
            ] {
                let sum = |e: usize, i: usize| -> i32 {
                    (0..8)
                        .map(|k| i32::from(bytes[k][e][i]) * i32::from(by[k]))
                        .sum()
                };
                let right: Eights<i16, 2> =
                    std::array::from_fn(|e| std::array::from_fn(|i| sum(e, i) as i16));
                let ready = kit.of_bytes(&by);
                assert_eq!(kit.weigh_bytes(bytes.each_ref(), &ready), right);
                let first = bytes.map(|line| [line[0]]);
                assert_eq!(kit.weigh_bytes(first.each_ref(), &ready), [right[0]]);
                let sum = |e: usize, i: usize| -> i16 {
                    let sum: i32 = (0..8)
                        .map(|k| i32::from(numbers[k][e][i]) * i32::from(by[k]))
                        .sum();
                    (sum >> 6).clamp(-32768, 32767) as i16
                };
                let right: Eights<i16, 2> =
                    std::array::from_fn(|e| std::array::from_fn(|i| sum(e, i)));
                let ready = kit.of_numbers(&by);
                assert_eq!(kit.weigh(numbers, &ready, 6), right);
                assert_eq!(
                    kit.weigh(numbers.map(|line| [line[0]]), &ready, 6),
                    [right[0]]
                );
            }
            let four = [-4, 36, 36, -4];
            let some: [&Eights<u8, 2>; 4] = std::array::from_fn(|k| &bytes[k]);
            let sum = |e: usize, i: usize| -> i32 {
                (0..4)
                    .map(|k| i32::from(bytes[k][e][i]) * i32::from(four[k]))
                    .sum()
            };
            let right: Eights<i16, 2> =
                std::array::from_fn(|e| std::array::from_fn(|i| sum(e, i) as i16));
            assert_eq!(kit.weigh_bytes(some, &kit.of_bytes(&four)), right);
            for by in [
                [-4, 11, -23, 80, 80, -23, 11, -4],
                [-3, -1, 32, 64, 38, 1, -3, 0],
                [0, 1, -3, 8, 127, -7, 3, -1],
            ] {
                let sum = |e: usize, i: usize| -> i32 {
                    let each = bytes.iter().zip(by);
                    each.map(|(v, by)| i32::from(v[e][i]) * i32::from(by)).sum()
                };
                let right: Eights<u8, 2> = std::array::from_fn(|e| {
                    std::array::from_fn(|i| ((sum(e, i) + 64) >> 7).clamp(0, 255) as u8)
                });
                let ready = kit.taps(&by);
                let all = bytes.each_ref();
                let (before, last) = all.split_first_chunk().expect("eight");
                let mut made = [[100; 8]; 2];
                kit.down(*before, [(last[0], &mut made)].into_iter(), &ready, false);
                assert_eq!(made, right);
                let half = bytes.map(|line| [line[1]]);
                let all = half.each_ref();
                let (before, last) = all.split_first_chunk().expect("eight");
                let mut made = [[100; 8]];
                kit.down(*before, [(last[0], &mut made)].into_iter(), &ready, true);
                let mean = right[1].map(|v| ((u16::from(v) + 101) >> 1) as u8);
                assert_eq!(made, [mean]);
                let line: Vec<u8> = bytes.as_flattened().as_flattened()[..24].to_vec();
                let sum = |at: usize| -> i32 {
                    let each = line[at..].iter().zip(by);
                    each.map(|(v, by)| i32::from(*v) * i32::from(by)).sum()
                };
                let right: Eights<u8, 2> = std::array::from_fn(|e| {
                    std::array::from_fn(|i| ((sum(e * 8 + i) + 64) >> 7).clamp(0, 255) as u8)
                });
                assert_eq!(kit.along::<2, false>(&line, &ready), right);
                assert_eq!(kit.along::<1, false>(&line[8..], &ready), [right[1]]);
                let few = kit.along::<1, true>(&line[8..], &ready);
                assert_eq!(few[0][..4], right[1][..4]);
                let deep = numbers.map(|line| line.map(|eight| eight.map(|v| v & 4095)));
                let sum = |e: usize, i: usize| -> i32 {
                    let each = deep.iter().zip(by);
                    each.map(|(v, by)| i32::from(v[e][i]) * i32::from(by)).sum()
                };
                let right: Eights<i16, 2> = std::array::from_fn(|e| {
                    std::array::from_fn(|i| ((sum(e, i) + 64) >> 7).clamp(0, 4095) as i16)
                });
                let ready = kit.of_numbers(&by);
                assert_eq!(kit.blend::<2, false>(deep, &ready, 4095), right);
                let few = kit.blend::<2, true>(deep, &ready, 4095);
                assert!((0..2).all(|e| few[e][..4] == right[e][..4]));
                assert_eq!(
                    kit.blend::<1, false>(deep.map(|line| [line[0]]), &ready, 4095),
                    [right[0]]
                );
            }
            const OWN: [[i8; 8]; 3] = [
                [-2, 8, -21, 79, 79, -21, 8, -2],
                [0, 0, 1, -3, 8, 126, -5, 1],
                [0, 127, 1, 0, 0, 0, 0, 0],
            ];
            let by: [&[i8; 8]; 8] = std::array::from_fn(|_| &OWN[rng.below(3)]);
            let line: [u8; 16] = joined(&bytes[3]);
            assert_eq!(kit.own_sums(&line, by), Usual.own_sums(&line, by));
            let line = std::array::from_fn(|i| numbers[2][i / 8][i % 8]);
            let rows = std::array::from_fn(|i| &numbers[i][1]);
            assert_eq!(
                kit.own_numbers::<7>(&line, by),
                Usual.own_numbers::<7>(&line, by)
            );
            assert_eq!(kit.own_down::<7>(rows, by), Usual.own_down::<7>(rows, by));
            check_halved::<K, 8>(kit, &bytes, &numbers, [-2, 6, -12, 40, 40, -12, 6, -2]);
            check_halved::<K, 8>(kit, &bytes, &numbers, [-1, 3, -6, 62, 8, -3, 2, -1]);
            check_halved::<K, 6>(kit, &bytes, &numbers, [-1, 7, 26, 26, 7, -1]);
            check_halved::<K, 6>(kit, &bytes, &numbers, [1, -7, 38, 38, -7, 1]);
            check_halved::<K, 4>(kit, &bytes, &numbers, [-6, 38, 38, -6]);
            check_halved::<K, 4>(kit, &bytes, &numbers, [0, 64, 0, 0]);
            check_sixes(kit, &bytes);
            let ten = |v: i16| match round % 3 {
                0 => v & 1023,
                _ => (v & 1) * 1023,
            };
            check_deep_sixes(kit, &numbers.map(|line| line.map(|eight| eight.map(ten))));
            // (Not so near the largest number that rounding has no room.)
            let [one, two] = [0, 1].map(|k| numbers[k].map(|eight| eight.map(|v| v >> 2)));
            let sum = |e: usize, i: usize| i32::from(one[e][i]) + i32::from(two[e][i]);
            for down in [6, 7] {
                let right: Eights<u8, 2> = std::array::from_fn(|e| {
                    std::array::from_fn(|i| {
                        ((sum(e, i) + (1 << down >> 1)) >> down).clamp(0, 255) as u8
                    })
                });
                assert_eq!(kit.settle_bytes(one, two, down), right);
                assert_eq!(kit.settle_bytes([one[0]], [two[0]], down), [right[0]]);
            }
            for (down, top) in [(4, 1023), (5, 1023), (2, 4095)] {
                let right: Eights<i16, 2> = std::array::from_fn(|e| {
                    std::array::from_fn(|i| {
                        ((sum(e, i) + (1 << down >> 1)) >> down).clamp(0, i32::from(top)) as i16
                    })
                });
                assert_eq!(kit.settle(one, two, down, top), right);
                assert_eq!(kit.settle([one[0]], [two[0]], down, top), [right[0]]);
            }
        }
        for _ in 0..500 {
            // (Often alike.)
            let long = 1 + rng.below(80);
            let mut some = || -> Vec<u16> { (0..long).map(|_| 60 + rng.below(3) as u16).collect() };
            let (v, a, b) = (some(), some(), some());
            let by = [0; 4].map(|_| rng.below(141) as i16 - 70);
            let right = |top: i32| -> Vec<u16> {
                let one = |i: usize| {
                    let sign = |other: u16| i32::from(v[i] > other) - i32::from(v[i] < other);
                    let place = sign(a[i]) + sign(b[i]);
                    let more = match place {
                        0 => 0,
                        p if p < 0 => by[(p + 2) as usize],
                        p => by[(p + 1) as usize],
                    };
                    (i32::from(v[i]) + i32::from(more)).clamp(0, top) as u16
                };
                (0..long).map(one).collect()
            };
            let mut out = vec![0; long];
            kit.move_numbers(&mut out, &v, [&a, &b], by, 100);
            assert_eq!(out, right(100));
            let small = |v: &[u16]| -> Vec<u8> { v.iter().map(|v| *v as u8).collect() };
            let mut out = vec![0; long];
            let (v8, a8, b8) = (small(&v), small(&a), small(&b));
            kit.move_bytes(&mut out, &v8, [&a8, &b8], by.map(|by| by as i8));
            assert_eq!(out, small(&right(255)));
        }
    }
    #[test]
    fn eight_at_a_time_are_as_one_by_one() {
        check(Usual);
    }
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_endian = "little")
    ))]
    #[test]
    fn the_best_way_is_as_one_by_one() {
        if let Some(kit) = Best::there() {
            check(kit);
        }
    }
}
