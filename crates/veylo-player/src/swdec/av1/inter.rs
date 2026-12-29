//! Blocks taken from other pictures (7.11.3.3 to 7.11.3.5): from between their samples, turned and
//! stretched, or from a picture of another size.
//!
//! A block is worked out in strips of 8, 16, 32 or 64 samples, whichever hold it: with a width known
//! beforehand the processor takes many samples of a line at once. What lies to the right of a block
//! may be written to, for nothing is there yet.
//!
//! A block that is to be mixed with another, and one that is made both ways after its first, is on its
//! way: with 4 more bits than the samples have (with 2 where they have 12), and less by as much as the
//! middle between black and white, so that 16 bits hold it with its sign.

use super::super::bands::{Frame, Lines, Sample};
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
use super::super::kit::Best;
use super::super::kit::{go, Eights, Found, Kit, Usual};
use super::super::lanes::I16x8;
use super::super::rows::{Rows, RowsMut};
use super::filters::{BETWEEN, WARPED};
use super::warp::{Shear, Warp};

/// The most samples a block has across and down, and the lines and the samples to each that are read
/// for a strip of one. (Of the samples one more than are needed: so they are read by eights.)
pub(super) const SIDE: usize = 128;
const LINES: usize = SIDE + 7;
const LONG: usize = 64 + 8;

/// Room to work in, kept from one block to the next: what is in it is nobody's.
pub(super) struct Work<S> {
    own: [S; LINES * LONG],
    /// Lines already worked out across, of a block that needs both ways.
    half: [i16; LINES * 64],
    /// The same for one from a picture of another size, which may have twice as many.
    more: Vec<i32>,
    pub found: Found,
}
impl<S: Sample> Default for Work<S> {
    fn default() -> Self {
        Self {
            own: [S::default(); LINES * LONG],
            half: [0; LINES * 64],
            more: Vec::new(),
            found: Found::default(),
        }
    }
}

/// A block on its way, whose lines follow each other as [`apart`] says.
pub(super) type Made = [i16; SIDE * SIDE];
/// How far the first sample of a line lies from that of the line before, in room for one block.
#[inline(always)]
pub(super) fn apart(wide: usize) -> usize {
    wide.next_multiple_of(8)
}

/// What samples of 8 bits and of more do each in their way. `UP`: how many bits more a block on its way
/// has.
pub(super) trait Between: Sample {
    /// What a sample in the middle between black and white is on its way.
    const MIDDLE: i32;
    /// Whether the best way there is on this processor is another than the usual one: for samples in a
    /// row, and for lines one below the other.
    const BEST: [bool; 2];
    /// `N` weights, those in the middle of eight, and a line that is to be weighed.
    type By<K: Kit, const N: usize>: Copy;
    type Line<K: Kit, const E: usize>: Copy;
    fn by<K: Kit, const N: usize>(kit: K, by: &[i8; 8]) -> Self::By<K, N>;
    fn line<K: Kit, const E: usize>(
        kit: K,
        above: &Eights<Self, E>,
        v: &Eights<Self, E>,
    ) -> Self::Line<K, E>;
    /// Samples as they are there, on their way.
    fn whole<const E: usize, const UP: i32>(v: &Eights<Self, E>) -> Eights<i16, E>;
    /// Sums of `N` in a row, those in the middle of eight, on their way.
    fn in_row<K: Kit, const N: usize, const E: usize, const UP: i32, const FEW: bool>(
        kit: K,
        line: &[Self],
        by: &Self::By<K, N>,
    ) -> Eights<i16, E>;
    /// Sums of `N` lines, on their way, and as samples.
    fn begun<K: Kit, const N: usize, const E: usize, const UP: i32>(
        kit: K,
        lines: [Self::Line<K, E>; N],
        by: &Self::By<K, N>,
    ) -> Eights<i16, E>;
    fn ended<K: Kit, const N: usize, const E: usize>(
        kit: K,
        lines: [Self::Line<K, E>; N],
        by: &Self::By<K, N>,
        top: i16,
    ) -> Eights<Self, E>;
    /// The samples of what was on its way: divided by `2^BY`, which is `UP` for one and one more for
    /// the sum of two.
    fn settled<K: Kit, const E: usize, const BY: i32>(
        kit: K,
        v: Eights<i16, E>,
        top: i16,
    ) -> Eights<Self, E>;
    /// From each of the first eight places of a line on, eight samples in a row, each times its own
    /// weight of 128 together: on their way.
    fn own_row<K: Kit, const UP: i32>(kit: K, line: &[Self; 16], by: [&[i8; 8]; 8]) -> [i16; 8];
    /// The samples of what is divided already, and less by the middle.
    fn moved<K: Kit, const E: usize>(kit: K, v: Eights<i16, E>, top: i16) -> Eights<Self, E>;
    /// Sums of `N` lines on their way, times weights that come to 64, or to 16 (`SIXTEEN`).
    fn second<
        K: Kit,
        const N: usize,
        const E: usize,
        const UP: i32,
        const FEW: bool,
        const SIXTEEN: bool,
    >(
        kit: K,
        rows: [K::Row<E>; N],
        by: &K::OfNumbers<N>,
        top: i16,
    ) -> Eights<Self, E>;
}
impl Between for u8 {
    const MIDDLE: i32 = 2048;
    const BEST: [bool; 2] = [true, cfg!(target_arch = "x86_64")];
    type By<K: Kit, const N: usize> = K::Halved<N>;
    type Line<K: Kit, const E: usize> = K::Line<E>;
    #[inline(always)]
    fn by<K: Kit, const N: usize>(kit: K, by: &[i8; 8]) -> K::Halved<N> {
        kit.halved(by)
    }
    #[inline(always)]
    fn line<K: Kit, const E: usize>(
        kit: K,
        above: &Eights<u8, E>,
        v: &Eights<u8, E>,
    ) -> K::Line<E> {
        kit.line(above, v)
    }
    #[inline(always)]
    fn whole<const E: usize, const UP: i32>(v: &Eights<u8, E>) -> Eights<i16, E> {
        let middle = I16x8::all(128);
        v.map(|v| I16x8::of_bytes(v).sub(middle).up::<4>().get())
    }
    #[inline(always)]
    fn in_row<K: Kit, const N: usize, const E: usize, const UP: i32, const FEW: bool>(
        kit: K,
        line: &[u8],
        by: &K::Halved<N>,
    ) -> Eights<i16, E> {
        kit.begun(kit.sum_along::<N, E, FEW>(line, by))
    }
    #[inline(always)]
    fn begun<K: Kit, const N: usize, const E: usize, const UP: i32>(
        kit: K,
        lines: [K::Line<E>; N],
        by: &K::Halved<N>,
    ) -> Eights<i16, E> {
        kit.begun(kit.sum_lines::<N, E>(lines, by))
    }
    #[inline(always)]
    fn ended<K: Kit, const N: usize, const E: usize>(
        kit: K,
        lines: [K::Line<E>; N],
        by: &K::Halved<N>,
        _: i16,
    ) -> Eights<u8, E> {
        kit.ended(kit.sum_lines::<N, E>(lines, by))
    }
    #[inline(always)]
    fn settled<K: Kit, const E: usize, const BY: i32>(
        kit: K,
        v: Eights<i16, E>,
        _: i16,
    ) -> Eights<u8, E> {
        kit.bytes::<E, BY>(v)
    }
    #[inline(always)]
    fn own_row<K: Kit, const UP: i32>(kit: K, line: &[u8; 16], by: [&[i8; 8]; 8]) -> [i16; 8] {
        I16x8::of(kit.own_sums(line, by)).rounded_by::<3>().get()
    }
    #[inline(always)]
    fn moved<K: Kit, const E: usize>(kit: K, v: Eights<i16, E>, _: i16) -> Eights<u8, E> {
        kit.whole_bytes(v)
    }
    #[inline(always)]
    fn second<
        K: Kit,
        const N: usize,
        const E: usize,
        const UP: i32,
        const FEW: bool,
        const SIXTEEN: bool,
    >(
        kit: K,
        rows: [K::Row<E>; N],
        by: &K::OfNumbers<N>,
        _: i16,
    ) -> Eights<u8, E> {
        let v = match SIXTEEN {
            true => kit.sum_rows::<N, E, 8, FEW>(rows, by),
            false => kit.sum_rows::<N, E, 10, FEW>(rows, by),
        };
        kit.whole_bytes(v)
    }
}
impl Between for u16 {
    const MIDDLE: i32 = 8192;
    const BEST: [bool; 2] = [cfg!(target_arch = "x86_64"); 2];
    type By<K: Kit, const N: usize> = K::OfNumbers<N>;
    type Line<K: Kit, const E: usize> = K::Row<E>;
    #[inline(always)]
    fn by<K: Kit, const N: usize>(kit: K, by: &[i8; 8]) -> K::OfNumbers<N> {
        kit.of_numbers(&middle(by).map(i16::from))
    }
    #[inline(always)]
    fn line<K: Kit, const E: usize>(
        kit: K,
        above: &Eights<u16, E>,
        v: &Eights<u16, E>,
    ) -> K::Row<E> {
        let of = |v: &Eights<u16, E>| v.map(|v| v.map(|v| v as i16));
        kit.row(&of(above), &of(v))
    }
    #[inline(always)]
    fn whole<const E: usize, const UP: i32>(v: &Eights<u16, E>) -> Eights<i16, E> {
        less(v.map(|v| I16x8::of(v.map(|v| v as i16)).up::<UP>().get()))
    }
    #[inline(always)]
    fn in_row<K: Kit, const N: usize, const E: usize, const UP: i32, const FEW: bool>(
        kit: K,
        line: &[u16],
        by: &K::OfNumbers<N>,
    ) -> Eights<i16, E> {
        // (A copy of those read: so it is seen once that there are as many. And each is written out: what
        // a processor has instructions of its own for must not hide in the depths of a loop.)
        let of = |k: usize| -> Eights<u16, E> {
            let line = &line[4 - N / 2 + k.min(N - 1)..][..8 * E];
            std::array::from_fn(|e| *line[e * 8..].first_chunk().expect("as many"))
        };
        let one = |k: usize| Self::line(kit, &of(k.saturating_sub(1)), &of(k));
        let all = [
            one(0),
            one(1),
            one(2),
            one(3),
            one(4),
            one(5),
            one(6),
            one(7),
        ];
        let lines = std::array::from_fn(|k| all[k]);
        let v = match UP {
            4 => kit.sum_rows::<N, E, 2, FEW>(lines, by),
            _ => kit.sum_rows::<N, E, 4, FEW>(lines, by),
        };
        less(v)
    }
    #[inline(always)]
    fn begun<K: Kit, const N: usize, const E: usize, const UP: i32>(
        kit: K,
        lines: [K::Row<E>; N],
        by: &K::OfNumbers<N>,
    ) -> Eights<i16, E> {
        let v = match UP {
            4 => kit.sum_rows::<N, E, 2, false>(lines, by),
            _ => kit.sum_rows::<N, E, 4, false>(lines, by),
        };
        less(v)
    }
    #[inline(always)]
    fn ended<K: Kit, const N: usize, const E: usize>(
        kit: K,
        lines: [K::Row<E>; N],
        by: &K::OfNumbers<N>,
        top: i16,
    ) -> Eights<u16, E> {
        let (none, top) = (I16x8::all(0), I16x8::all(top));
        let v = kit.sum_rows::<N, E, 6, false>(lines, by);
        v.map(|v| I16x8::of(v).within(none, top).get().map(|v| v as u16))
    }
    #[inline(always)]
    fn settled<K: Kit, const E: usize, const BY: i32>(
        _: K,
        v: Eights<i16, E>,
        top: i16,
    ) -> Eights<u16, E> {
        let middle = I16x8::all((top >> 1) + 1);
        v.map(|v| {
            let v = I16x8::of(v).rounded_by::<BY>().add(middle);
            let v = v.within(I16x8::all(0), I16x8::all(top)).get();
            v.map(|v| v as u16)
        })
    }
    #[inline(always)]
    fn own_row<K: Kit, const UP: i32>(kit: K, line: &[u16; 16], by: [&[i8; 8]; 8]) -> [i16; 8] {
        let line = line.map(|v| v as i16);
        let v = match UP {
            4 => kit.own_numbers::<3>(&line, by),
            _ => kit.own_numbers::<5>(&line, by),
        };
        less([v])[0]
    }
    #[inline(always)]
    fn moved<K: Kit, const E: usize>(_: K, v: Eights<i16, E>, top: i16) -> Eights<u16, E> {
        let (none, middle, top) = (I16x8::all(0), I16x8::all((top >> 1) + 1), I16x8::all(top));
        // (Whatever has no room there lies far beyond either end.)
        let v = v.map(|v| I16x8::of(v).add_most(middle).within(none, top).get());
        v.map(|v| v.map(|v| v as u16))
    }
    #[inline(always)]
    fn second<
        K: Kit,
        const N: usize,
        const E: usize,
        const UP: i32,
        const FEW: bool,
        const SIXTEEN: bool,
    >(
        kit: K,
        rows: [K::Row<E>; N],
        by: &K::OfNumbers<N>,
        top: i16,
    ) -> Eights<u16, E> {
        let v = match (UP, SIXTEEN) {
            (4, false) => kit.sum_rows::<N, E, 10, FEW>(rows, by),
            (4, true) | (_, false) => kit.sum_rows::<N, E, 8, FEW>(rows, by),
            (_, true) => kit.sum_rows::<N, E, 6, FEW>(rows, by),
        };
        Self::moved(kit, v, top)
    }
}

/// Less by the middle, as samples of more than 8 bits have it on their way.
#[inline(always)]
fn less<const E: usize>(v: Eights<i16, E>) -> Eights<i16, E> {
    let middle = I16x8::all(8192);
    v.map(|v| I16x8::of(v).sub(middle).get())
}

/// Where a block goes: from the first place on, how far one line lies from the next, and the largest
/// sample.
type To<'a, O> = (&'a mut [O], usize, i16);
/// Where the lines of a block go once they are worked out.
pub(super) trait End<S: Between> {
    type One: Copy + Default;
    /// It is mixed with another one.
    const KEPT: bool;
    /// From where on, how far one line is from the next, and the largest sample.
    fn place(&mut self) -> (&mut [Self::One], usize, i16);
    /// Of a number that is not less by anything, and has its bits if it is on its way.
    fn of(v: i32, top: i16) -> Self::One;
    /// Of samples as they are there.
    fn whole<const E: usize, const UP: i32>(v: &Eights<S, E>) -> Eights<Self::One, E>;
    /// Of what is on its way.
    fn made<K: Kit, const E: usize, const UP: i32>(
        kit: K,
        v: Eights<i16, E>,
        top: i16,
    ) -> Eights<Self::One, E>;
    /// Of lines of samples, and of lines on their way.
    fn lines<K: Kit, const N: usize, const E: usize, const UP: i32>(
        kit: K,
        lines: [S::Line<K, E>; N],
        by: &S::By<K, N>,
        top: i16,
    ) -> Eights<Self::One, E>;
    fn rows<K: Kit, const N: usize, const E: usize, const UP: i32, const FEW: bool>(
        kit: K,
        rows: [K::Row<E>; N],
        by: &K::OfNumbers<N>,
        top: i16,
    ) -> Eights<Self::One, E>;
    /// Of lines on their way, each place of which has weights of its own, 128 together.
    fn turned<K: Kit, const UP: i32>(
        kit: K,
        rows: [&[i16; 8]; 8],
        by: [&[i8; 8]; 8],
        top: i16,
    ) -> [Self::One; 8];
}
/// To the picture: from the first sample of `out` on, whose lines lie `stride` apart.
pub(super) struct Put<'a, S> {
    pub out: &'a mut [S],
    pub stride: usize,
    /// The largest sample.
    pub top: i16,
}
impl<S: Between> End<S> for Put<'_, S> {
    type One = S;
    const KEPT: bool = false;
    #[inline(always)]
    fn place(&mut self) -> (&mut [S], usize, i16) {
        (self.out, self.stride, self.top)
    }
    #[inline(always)]
    fn of(v: i32, top: i16) -> S {
        S::of(v.max(0).min(i32::from(top)))
    }
    #[inline(always)]
    fn whole<const E: usize, const UP: i32>(v: &Eights<S, E>) -> Eights<S, E> {
        *v
    }
    #[inline(always)]
    fn made<K: Kit, const E: usize, const UP: i32>(
        kit: K,
        v: Eights<i16, E>,
        top: i16,
    ) -> Eights<S, E> {
        S::settled::<K, E, UP>(kit, v, top)
    }
    #[inline(always)]
    fn lines<K: Kit, const N: usize, const E: usize, const UP: i32>(
        kit: K,
        lines: [S::Line<K, E>; N],
        by: &S::By<K, N>,
        top: i16,
    ) -> Eights<S, E> {
        S::ended::<K, N, E>(kit, lines, by, top)
    }
    #[inline(always)]
    fn rows<K: Kit, const N: usize, const E: usize, const UP: i32, const FEW: bool>(
        kit: K,
        rows: [K::Row<E>; N],
        by: &K::OfNumbers<N>,
        top: i16,
    ) -> Eights<S, E> {
        S::second::<K, N, E, UP, FEW, false>(kit, rows, by, top)
    }
    #[inline(always)]
    fn turned<K: Kit, const UP: i32>(
        kit: K,
        rows: [&[i16; 8]; 8],
        by: [&[i8; 8]; 8],
        top: i16,
    ) -> [S; 8] {
        let v = match UP {
            4 => kit.own_down::<11>(rows, by),
            _ => kit.own_down::<9>(rows, by),
        };
        S::moved::<K, 1>(kit, [v], top)[0]
    }
}
/// To where it waits for the other one, or for its second way: room for one block.
pub(super) struct Keep<'a> {
    pub out: &'a mut [i16],
    pub stride: usize,
}
impl<S: Between> End<S> for Keep<'_> {
    type One = i16;
    const KEPT: bool = true;
    #[inline(always)]
    fn place(&mut self) -> (&mut [i16], usize, i16) {
        (self.out, self.stride, 0)
    }
    #[inline(always)]
    fn of(v: i32, _: i16) -> i16 {
        (v - S::MIDDLE) as i16
    }
    #[inline(always)]
    fn whole<const E: usize, const UP: i32>(v: &Eights<S, E>) -> Eights<i16, E> {
        S::whole::<E, UP>(v)
    }
    #[inline(always)]
    fn made<K: Kit, const E: usize, const UP: i32>(
        _: K,
        v: Eights<i16, E>,
        _: i16,
    ) -> Eights<i16, E> {
        v
    }
    #[inline(always)]
    fn lines<K: Kit, const N: usize, const E: usize, const UP: i32>(
        kit: K,
        lines: [S::Line<K, E>; N],
        by: &S::By<K, N>,
        _: i16,
    ) -> Eights<i16, E> {
        S::begun::<K, N, E, UP>(kit, lines, by)
    }
    #[inline(always)]
    fn rows<K: Kit, const N: usize, const E: usize, const UP: i32, const FEW: bool>(
        kit: K,
        rows: [K::Row<E>; N],
        by: &K::OfNumbers<N>,
        _: i16,
    ) -> Eights<i16, E> {
        kit.sum_rows::<N, E, 6, FEW>(rows, by)
    }
    #[inline(always)]
    fn turned<K: Kit, const UP: i32>(
        kit: K,
        rows: [&[i16; 8]; 8],
        by: [&[i8; 8]; 8],
        _: i16,
    ) -> [i16; 8] {
        kit.own_down::<7>(rows, by)
    }
}

/// How many bits more a block on its way has than samples of so many.
pub(super) fn more_bits(depth: u32) -> u32 {
    if depth == 12 {
        2
    } else {
        4
    }
}
/// The filter that a block takes in one direction, by the one it asks for and how long it is there.
pub(super) fn filter_of(asked: u8, long: usize) -> u8 {
    match asked {
        0 | 2 if long <= 4 => 4,
        1 if long <= 4 => 5,
        _ => asked.min(3),
    }
}
/// How many samples such a filter weighs, those in the middle of eight.
#[inline(always)]
fn weighed(filter: u8) -> usize {
    match filter {
        2 => 8,
        0 | 1 => 6,
        _ => 4,
    }
}
/// The weights of `N` in the middle of eight.
#[inline(always)]
fn middle<const N: usize>(by: &[i8; 8]) -> [i8; N] {
    std::array::from_fn(|k| by[4 - N / 2 + k])
}

/// Where the samples of a block lie that others are made of.
pub(super) enum Source<'a, S: Sample> {
    Frame(&'a Frame<S, ()>),
    /// The picture at hand, up to the block: each line of it, as far as it goes to the right.
    Own(&'a dyn Fn(usize) -> &'a [S], [usize; 2]),
}
/// Where a block is taken from.
pub(super) struct From<'a, S: Sample> {
    pub source: Source<'a, S>,
    /// The plane, and the bits of its samples.
    pub c: usize,
    pub depth: u32,
    /// Its first sample, in parts of 1024, across and down, and how far it is from one to the next.
    pub at: [i32; 2],
    pub step: [i32; 2],
    /// Which filters lie between samples, across and down ([`BETWEEN`]).
    pub between: [u8; 2],
    pub size: [usize; 2],
}

/// `W` samples of each line, made of `L` that begin three before them, `N` of which count for each;
/// `E` times eight at once. `FEW`: only the first four are asked for.
#[inline(always)]
fn along<
    S: Between,
    K: Kit,
    T: End<S>,
    const W: usize,
    const L: usize,
    const N: usize,
    const E: usize,
    const UP: i32,
    const FEW: bool,
>(
    kit: K,
    lines: &Lines<S>,
    by: &[i8; 8],
    (out, stride, top): To<T::One>,
) {
    let by = S::by::<K, N>(kit, by);
    for (y, lines) in lines.parts::<L>() {
        let out = RowsMut::<T::One, W>::new(&mut out[y * stride..], stride, lines.many());
        for (line, out) in lines.onto(out) {
            for (i, out) in tiles_mut::<_, W, E>(out).iter_mut().enumerate() {
                let v = S::in_row::<K, N, E, UP, FEW>(kit, &line[i * 8 * E..], &by);
                *out = T::made::<K, E, UP>(kit, v, top);
            }
        }
    }
}
/// So many lines, `M` samples of each at a time, made of `N` one below the other each.
#[inline(always)]
fn down<
    S: Between,
    K: Kit,
    T: End<S>,
    const M: usize,
    const N: usize,
    const E: usize,
    const UP: i32,
>(
    kit: K,
    (from, apart): (&[S], usize),
    [wide, high]: [usize; 2],
    by: &[i8; 8],
    (out, stride, top): To<T::One>,
) {
    let by = S::by::<K, N>(kit, by);
    for x in (0..wide).step_by(M) {
        in_turn(
            Rows::<S, M>::new(&from[x..], apart, high + N - 1),
            RowsMut::<T::One, M>::new(&mut out[x..], stride, high),
            #[inline(always)]
            |above, line| S::line::<K, E>(kit, above, line),
            #[inline(always)]
            |lines: [_; N]| T::lines::<K, N, E, UP>(kit, lines, &by, top),
        );
    }
}
/// The same of lines on their way.
#[inline(always)]
fn second<
    S: Between,
    K: Kit,
    T: End<S>,
    const M: usize,
    const N: usize,
    const E: usize,
    const UP: i32,
    const FEW: bool,
>(
    kit: K,
    (from, apart): (&[i16], usize),
    [wide, high]: [usize; 2],
    by: &[i8; 8],
    (out, stride, top): To<T::One>,
) {
    let by = kit.of_numbers(&middle::<N>(by).map(i16::from));
    for x in (0..wide).step_by(M) {
        in_turn(
            Rows::<i16, M>::new(&from[x..], apart, high + N - 1),
            RowsMut::<T::One, M>::new(&mut out[x..], stride, high),
            #[inline(always)]
            |above, line| kit.row::<E>(above, line),
            #[inline(always)]
            |lines: [_; N]| T::rows::<K, N, E, UP, FEW>(kit, lines, &by, top),
        );
    }
}
/// So many places, all but the last of which have a line before the first step.
macro_rules! turns {
    (($lines:ident $out:ident $of:ident $sum:ident $above:ident)
        $before:literal: $($place:ident)+ / $new:ident) => {{
        let Some(first) = $lines.some::<$before>() else {
            return;
        };
        let first = first.map(|line| &tiles::<X, M, E>(line)[0]);
        let [$(mut $place),+] = {
            let ready: [L; $before] =
                std::array::from_fn(|k| $of(first[k.saturating_sub(1)], first[k]));
            ready
        };
        let mut $above = first[$before - 1];
        let mut $new;
        let mut both = $lines.onto($out);
        loop {
            steps!((both $of $sum $above) [$($place)+] $new; $($place)+ $new);
        }
    }};
}
/// A step for each place, every time from the next one on.
macro_rules! steps {
    ($with:tt [$($place:ident)+] $new:ident;) => {};
    ($with:tt [$first:ident $($place:ident)+] $new:ident; $one:ident $($more:ident)*) => {
        step!($with [$first $($place)+] $new);
        steps!($with [$($place)+ $new] $first; $($more)*);
    };
}
macro_rules! step {
    (($both:ident $of:ident $sum:ident $above:ident) [$($place:ident)+] $new:ident) => {
        let Some((line, out)) = $both.next() else {
            return;
        };
        let line = &tiles::<X, M, E>(line)[0];
        $new = $of($above, line);
        $above = line;
        let all = [$($place,)+ $new];
        tiles_mut::<O, M, E>(out)[0] = $sum(std::array::from_fn(|k| all[k]));
    };
}
/// Hands every `N` lines that follow each other to `sum`, whose result goes to the next line of `out`.
/// `of` makes a line ready, from the one above it and itself. A new line takes the place of the
/// oldest, in as many steps written out as there are places: so all stay where they are, in registers.
#[inline(always)]
pub(super) fn in_turn<X: Copy, O: Copy, L: Copy, const M: usize, const N: usize, const E: usize>(
    mut lines: Rows<X, M>,
    out: RowsMut<O, M>,
    of: impl Fn(&Eights<X, E>, &Eights<X, E>) -> L,
    sum: impl Fn([L; N]) -> Eights<O, E>,
) {
    match N {
        8 => turns!((lines out of sum above) 7: a b c d e f g / h),
        7 => turns!((lines out of sum above) 6: a b c d e f / g),
        6 => turns!((lines out of sum above) 5: a b c d e / f),
        5 => turns!((lines out of sum above) 4: a b c d / e),
        _ => turns!((lines out of sum above) 3: a b c / d),
    }
}
/// Samples of a line, `E` times eight at a time.
#[inline(always)]
pub(super) fn tiles<S, const W: usize, const E: usize>(line: &[S; W]) -> &[Eights<S, E>] {
    line.as_chunks().0.as_chunks().0
}
#[inline(always)]
pub(super) fn tiles_mut<S, const W: usize, const E: usize>(
    line: &mut [S; W],
) -> &mut [Eights<S, E>] {
    line.as_chunks_mut().0.as_chunks_mut().0
}

/// Each function the usual way, and the best.
macro_rules! both_ways {
    ($usual:ident, $better:ident = $of:ident::<$($kind:ident),+; $($n:ident: $t:ty),+>
        ($($name:ident: $type:ty),+)) => {
        #[inline(never)]
        fn $usual<S: Between, T: End<S>, $(const $n: $t),+>($($name: $type),+) {
            $of::<S, Usual, T, $($n),+>(Usual, $($name),+);
        }
        #[cfg(any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", target_endian = "little")
        ))]
        #[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2"))]
        #[cfg_attr(target_arch = "aarch64", target_feature(enable = "dotprod"))]
        #[inline(never)]
        fn $better<S: Between, T: End<S>, $(const $n: $t),+>(kit: Best, $($name: $type),+) {
            $of::<S, Best, T, $($n),+>(kit, $($name),+);
        }
    };
}
both_ways!(along_usual, along_best = along::<S, T; W: usize, L: usize, N: usize, E: usize, UP: i32, FEW: bool>(
    lines: &Lines<S>, by: &[i8; 8], out: To<T::One>));
both_ways!(down_usual, down_best = down::<S, T; M: usize, N: usize, E: usize, UP: i32>(
    from: (&[S], usize), size: [usize; 2], by: &[i8; 8], out: To<T::One>));
both_ways!(second_usual, second_best = second::<S, T; M: usize, N: usize, E: usize, UP: i32, FEW: bool>(
    from: (&[i16], usize), size: [usize; 2], by: &[i8; 8], out: To<T::One>));

both_ways!(turn_usual, turn_best = turn::<S, T; UP: i32>(
    lines: &Lines<S>, part: [i32; 2], shear: &Shear, to: To<T::One>));

/// Each of them with as many weights as the filter has that is asked for (`many`), the way this
/// processor goes best. (Four are weighed where only four samples are asked for, too, and where six are
/// too many.)
#[inline(always)]
fn along_by<
    S: Between,
    T: End<S>,
    const W: usize,
    const L: usize,
    const E: usize,
    const UP: i32,
    const FEW: bool,
>(
    found: &Found,
    many: usize,
    lines: &Lines<S>,
    by: &[i8; 8],
    to: To<T::One>,
) {
    let best = S::BEST[0];
    match many {
        8 => go!(
            found,
            best,
            along_usual / along_best::<S, T, W, L, 8, E, UP, FEW>(lines, by, to)
        ),
        4 if FEW => {
            go!(
                found,
                best,
                along_usual / along_best::<S, T, W, L, 4, E, UP, FEW>(lines, by, to)
            )
        }
        _ => go!(
            found,
            best,
            along_usual / along_best::<S, T, W, L, 6, E, UP, FEW>(lines, by, to)
        ),
    }
}
#[inline(always)]
fn down_by<S: Between, T: End<S>, const M: usize, const E: usize, const UP: i32>(
    found: &Found,
    many: usize,
    from: (&[S], usize),
    size: [usize; 2],
    by: &[i8; 8],
    to: To<T::One>,
) {
    let best = S::BEST[1];
    match many {
        8 => go!(
            found,
            best,
            down_usual / down_best::<S, T, M, 8, E, UP>(from, size, by, to)
        ),
        6 => go!(
            found,
            best,
            down_usual / down_best::<S, T, M, 6, E, UP>(from, size, by, to)
        ),
        _ => go!(
            found,
            best,
            down_usual / down_best::<S, T, M, 4, E, UP>(from, size, by, to)
        ),
    }
}
#[inline(always)]
fn second_by<
    S: Between,
    T: End<S>,
    const M: usize,
    const E: usize,
    const UP: i32,
    const FEW: bool,
>(
    found: &Found,
    many: usize,
    from: (&[i16], usize),
    size: [usize; 2],
    by: &[i8; 8],
    to: To<T::One>,
) {
    let best = S::BEST[1];
    match many {
        8 => {
            go!(
                found,
                best,
                second_usual / second_best::<S, T, M, 8, E, UP, FEW>(from, size, by, to)
            )
        }
        6 => {
            go!(
                found,
                best,
                second_usual / second_best::<S, T, M, 6, E, UP, FEW>(from, size, by, to)
            )
        }
        _ => {
            go!(
                found,
                best,
                second_usual / second_best::<S, T, M, 4, E, UP, FEW>(from, size, by, to)
            )
        }
    }
}

impl<S: Between> From<'_, S> {
    /// Works the block out.
    pub fn make<T: End<S>>(&self, work: &mut Work<S>, end: &mut T) {
        if self.step != [1024; 2] {
            return self.scaled(work, end);
        }
        let mut x = 0;
        while x < self.size[0] {
            // (A strip that is worked out sixteen samples at a time, or eight.)
            macro_rules! strip {
                ($w:literal, $m:literal, $e:literal, $few:literal) => {{
                    if S::SMALL || more_bits(self.depth) == 4 {
                        self.strip::<T, $w, { $w + 8 }, $m, $e, 4, $few>(x, work, end);
                    } else {
                        self.strip::<T, $w, { $w + 8 }, $m, $e, 2, $few>(x, work, end);
                    }
                    x += $w;
                }};
            }
            match self.size[0] - x {
                64.. => strip!(64, 16, 2, false),
                32.. => strip!(32, 16, 2, false),
                9.. => strip!(16, 16, 2, false),
                5.. => strip!(8, 8, 1, false),
                _ => strip!(8, 8, 1, true),
            }
        }
    }
    /// So many lines of `W` samples from a place on: as they lie there, or made in `own`. `one`: in one
    /// piece.
    #[inline(always)]
    fn lines<'a, const W: usize>(
        &'a self,
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
        one: bool,
    ) -> Lines<'a, S> {
        match &self.source {
            Source::Frame(frame) if one => frame.in_one::<W>(self.c, at, many, own),
            Source::Frame(frame) => frame.lines::<W>(self.c, at, many, own),
            Source::Own(line, all) => {
                own_lines::<S, W>(*line, *all, at, many, own);
                Lines::of(&own[..many * W], W, many)
            }
        }
    }
    /// `W` samples wide, for which `L` are read, and `M`, which are `E` times eight, worked out at
    /// once. `FEW`: only the first four are asked for.
    #[inline(never)]
    fn strip<
        T: End<S>,
        const W: usize,
        const L: usize,
        const M: usize,
        const E: usize,
        const UP: i32,
        const FEW: bool,
    >(
        &self,
        x: usize,
        work: &mut Work<S>,
        end: &mut T,
    ) {
        let part = self.at.map(|at| (at >> 6 & 15) as usize);
        let at = ((self.at[0] >> 10) + x as i32, self.at[1] >> 10);
        let high = self.size[1];
        let [across, below] = [0, 1].map(|i| {
            let set = &BETWEEN[usize::from(self.between[i]).min(5)];
            &set[part[i]]
        });
        let [many_across, many_down] = self.between.map(weighed);
        let (out, stride, top) = end.place();
        let out = &mut out[x..];
        let Work {
            own, half, found, ..
        } = work;
        if part == [0, 0] {
            for (y, lines) in self.lines::<W>(at, high, own, false).parts::<W>() {
                let out = RowsMut::<T::One, W>::new(&mut out[y * stride..], stride, lines.many());
                for (line, out) in lines.onto(out) {
                    let tiles = tiles::<S, W, E>(line).iter();
                    for (out, line) in tiles_mut::<T::One, W, E>(out).iter_mut().zip(tiles) {
                        *out = T::whole::<E, UP>(line);
                    }
                }
            }
            return;
        }
        // How many lines are read before the first, and all of them.
        let (above, many) = match part[1] {
            0 => (0, high),
            _ => (many_down as i32 / 2 - 1, high + many_down - 1),
        };
        if part[0] == 0 {
            let lines = self.lines::<W>((at.0, at.1 - above), many, own, true);
            let (from, to) = (lines.first(), (out, stride, top));
            return down_by::<S, T, M, E, UP>(found, many_down, from, [W, high], below, to);
        }
        let lines = &self.lines::<L>((at.0 - 3, at.1 - above), many, own, false);
        if part[1] == 0 {
            let to = (out, stride, top);
            return along_by::<S, T, W, L, E, UP, FEW>(found, many_across, lines, across, to);
        }
        let to = (&mut half[..], W, 0);
        along_by::<S, Keep, W, L, E, UP, FEW>(found, many_across, lines, across, to);
        let (from, to) = ((&half[..], W), (out, stride, top));
        second_by::<S, T, M, E, UP, FEW>(found, many_down, from, [W, high], below, to);
    }
    /// From a picture of another size: each sample has a place of its own between those there. (One
    /// after the other: few films change their size, and those only for a moment.)
    #[cold]
    fn scaled<T: End<S>>(&self, work: &mut Work<S>, end: &mut T) {
        let ([x, y], [step_x, step_y], [wide, high]) = (self.at, self.step, self.size);
        let sets = self.between.map(|set| &BETWEEN[usize::from(set).min(5)]);
        let first = 6 - more_bits(self.depth);
        let by = if T::KEPT { 6 } else { 12 - first };
        let many = (((high as i32 - 1) * step_y + 1023 + (y & 1023)) >> 10) as usize + 8;
        work.more.clear();
        work.more.resize(many * wide, 0);
        for (r, out) in work.more.chunks_exact_mut(wide).enumerate() {
            let mut place = x;
            for out in out {
                // (Few lines are asked for twice; none is far from the last.)
                let filter = &sets[0][(place >> 6 & 15) as usize];
                let from = ((place >> 10) - 3, (y >> 10) + r as i32 - 3);
                let mut own = [S::default(); 8];
                let line = self.lines::<8>(from, 1, &mut own, false);
                let line = &line.first().0[..8];
                let sum: i32 = (line.iter().zip(filter))
                    .map(|(v, by)| v.get() * i32::from(*by))
                    .sum();
                *out = (sum + (1 << first >> 1)) >> first;
                place += step_x;
            }
        }
        let (out, stride, top) = end.place();
        for (r, out) in out.chunks_mut(stride).take(high).enumerate() {
            let place = (y & 1023) + step_y * r as i32;
            let filter = &sets[1][(place >> 6 & 15) as usize];
            let rows = &work.more[(place >> 10) as usize * wide..];
            for (c, out) in out[..wide].iter_mut().enumerate() {
                let sum: i32 = (0..8)
                    .map(|t| rows[t * wide + c] * i32::from(filter[t]))
                    .sum();
                *out = T::of((sum + (1 << by >> 1)) >> by, top);
            }
        }
    }
    /// From where a warp leads each eight by eight samples (7.11.3.5). `first`: the first sample of the
    /// block in its plane.
    pub fn warped<T: End<S>>(
        &self,
        work: &mut Work<S>,
        (warp, shear): (&Warp, &Shear),
        first: [usize; 2],
        halved: [u32; 2],
        end: &mut T,
    ) {
        let (out, stride, top) = end.place();
        let Work { own, found, .. } = work;
        for y in (0..self.size[1]).step_by(8) {
            for x in (0..self.size[0]).step_by(8) {
                let from = |first: usize, at: usize, half: u32| ((first + at + 4) << half) as i64;
                let (from_x, from_y) = (from(first[0], x, halved[0]), from(first[1], y, halved[1]));
                let to = |a: i32, b: i32, c: i32| {
                    i64::from(a) * from_x + i64::from(b) * from_y + i64::from(c)
                };
                let to_x = to(warp[2], warp[3], warp[0]) >> halved[0];
                let to_y = to(warp[4], warp[5], warp[1]) >> halved[1];
                // (Whoever leads nowhere near the picture sees its edge, wherever that is.)
                let whole = |v: i64| (v >> 16).clamp(-(1 << 20), 1 << 20) as i32;
                let part = |v: i64| (v & 0xffff) as i32;
                let at = (whole(to_x) - 7, whole(to_y) - 7);
                let part = [part(to_x), part(to_y)];
                let lines = &self.lines::<16>(at, 15, own, false);
                let to = (&mut out[y * stride + x..], stride, top);
                if S::SMALL || more_bits(self.depth) == 4 {
                    turned::<S, T, 4>(found, lines, part, shear, to);
                } else {
                    turned::<S, T, 2>(found, lines, part, shear, to);
                }
            }
        }
    }
}
fn turned<S: Between, T: End<S>, const UP: i32>(
    found: &Found,
    lines: &Lines<S>,
    part: [i32; 2],
    shear: &Shear,
    to: To<T::One>,
) {
    let best = S::BEST[0];
    go!(
        found,
        best,
        turn_usual / turn_best::<S, T, UP>(lines, part, shear, to)
    )
}
/// Eight by eight samples, first across, each line eight samples on from eight before, then down. The
/// weights of each sample lie so many parts of a sample from those of the one before it.
#[inline(always)]
fn turn<S: Between, K: Kit, T: End<S>, const UP: i32>(
    kit: K,
    lines: &Lines<S>,
    part: [i32; 2],
    shear: &Shear,
    (out, stride, top): To<T::One>,
) {
    // (A shear that turns more than these has room for is none: see `shear`.)
    let weights = |from: i32, step: i32| -> [&[i8; 8]; 8] {
        std::array::from_fn(|i| &WARPED[usize::from(((from + step * i as i32) >> 10) as u8)])
    };
    let first = |part: i32, step: i32| part - 4 * step + 512 + (64 << 10);
    let mut rows = [[0; 8]; 15];
    let mut from = first(part[0], shear.alpha) - 7 * shear.beta;
    let mut row = rows.iter_mut();
    lines.each::<16>(|line| {
        if let Some(row) = row.next() {
            *row = S::own_row::<K, UP>(kit, line, weights(from, shear.alpha));
            from += shear.beta;
        }
    });
    let mut from = first(part[1], shear.gamma) - 4 * shear.delta;
    let out = RowsMut::<T::One, 8>::new(out, stride, 8);
    for (rows, out) in rows.array_windows::<8>().zip(out) {
        *out = T::turned::<K, UP>(kit, rows.each_ref(), weights(from, shear.gamma), top);
        from += shear.delta;
    }
}
/// Lines of the picture at hand, `W` samples of each; beyond its edges, those of the edge.
#[inline(never)]
fn own_lines<'a, S: Sample, const W: usize>(
    line: &dyn Fn(usize) -> &'a [S],
    [wide, high]: [usize; 2],
    at: (i32, i32),
    many: usize,
    out: &mut [S],
) {
    for (y, out) in out.chunks_exact_mut(W).take(many).enumerate() {
        let line = line((at.1 + y as i32).clamp(0, high as i32 - 1) as usize);
        for (x, out) in out.iter_mut().enumerate() {
            *out = line[(at.0 + x as i32).clamp(0, wide as i32 - 1) as usize];
        }
    }
}
