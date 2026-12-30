//! Blocks taken from other pictures (8.4.2): between their samples, and two of them mixed.
//!
//! A block is worked out 8 or 16 samples wide, whichever holds it: with a width known beforehand the
//! processor takes many samples of a line at once. It goes straight to where it belongs; the second
//! one of two is mixed with what is there already.

use super::super::bands::Sample;
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
use super::super::kit::Best;
use super::super::kit::{go, put, Eights, Found, Kit, Usual};
use super::super::lanes::{I16x8, Pair};
use super::super::rows::RowsMut;
use super::filter::Samples;
use super::frame::Lines;
use super::slice::Reference;

/// A block of up to 16 x 16 samples.
type Block<S> = [[S; 16]; 16];

/// Lines and columns more than the block that a filter of six samples needs, before it and in all.
const BEFORE: usize = 2;
const MORE: usize = 5;
/// The most lines, and samples to each of them, that are read for a block.
const MOST: usize = 16 + MORE;

/// Room to work in, kept from one block to the next: what is in it is nobody's. (To clear it for each
/// takes longer than many a block.)
pub(super) struct Room<S> {
    pub work: Work<S>,
    /// The second block of two that are weighed, in each plane.
    pub apart: [[S; 256]; 3],
}
pub(super) struct Work<S> {
    found: Found,
    /// What lies around a block near an edge.
    own: [S; MOST * MOST],
    /// Lines of sums that are not yet rounded.
    sums: [Eights<i16, 2>; MOST],
    /// Those between two lines, where the block is a mean of them and of others.
    half: Block<S>,
}
impl<S: Samples> Room<S> {
    pub fn new() -> Self {
        Self {
            work: Work {
                found: Found::default(),
                own: [S::default(); MOST * MOST],
                sums: [[[0; 8]; 2]; MOST],
                half: [[S::default(); 16]; 16],
            },
            apart: [[S::default(); 256]; 3],
        }
    }
}
/// Where blocks go: from the first sample of each `out` on.
pub(super) struct To<'a, S, const P: usize> {
    pub out: [&'a mut [S]; P],
    pub stride: usize,
    /// There is one already: what is left is the mean of the two.
    pub second: bool,
    /// The largest sample.
    pub top: i32,
}
impl<'a, S, const P: usize> To<'a, S, P> {
    pub fn new(out: [&'a mut [S]; P], stride: usize, second: bool, top: i32) -> Self {
        Self {
            out,
            stride,
            second,
            top,
        }
    }
}

/// The ways from samples to what lies between them, for those of up to 10 bits.
pub(super) trait Between: Sample {
    /// A line that is one of six in a sum, and such sums ([`Kit::sixes`]).
    type Line<K: Kit, const E: usize>: Copy;
    type Sums<K: Kit, const E: usize>: Copy;
    fn line<K: Kit, const E: usize>(kit: K, v: &Eights<Self, E>) -> Self::Line<K, E>;
    fn sums<K: Kit, const E: usize>(kit: K, of: [Self::Line<K, E>; 6]) -> Self::Sums<K, E>;
    /// To be kept, and as they were kept.
    fn kept<K: Kit, const E: usize>(kit: K, sums: Self::Sums<K, E>) -> Eights<i16, E>;
    fn again<K: Kit, const E: usize>(kit: K, sums: &Eights<i16, E>) -> Self::Sums<K, E>;
    /// Half way between two samples.
    fn half_way<K: Kit, const E: usize>(
        kit: K,
        sums: Self::Sums<K, E>,
        top: i32,
    ) -> Eights<Self, E>;
    /// Half way between four.
    fn in_the_middle<K: Kit, const E: usize>(
        kit: K,
        of: [Self::Sums<K, E>; 6],
        top: i32,
    ) -> Eights<Self, E>;
    /// So many parts of 64 of each, all together.
    fn blended<K: Kit, const N: usize, const E: usize>(
        kit: K,
        of: [Eights<Self, E>; N],
        by: [u8; N],
    ) -> Eights<Self, E>;
    /// The same of two of which one may be less than nothing.
    fn balanced<K: Kit, const E: usize>(
        kit: K,
        of: [&Eights<Self, E>; 2],
        by: [i16; 2],
        top: i32,
    ) -> Eights<Self, E>;
}
impl Between for u8 {
    type Line<K: Kit, const E: usize> = K::Six<E>;
    type Sums<K: Kit, const E: usize> = K::Sixes<E>;
    #[inline(always)]
    fn line<K: Kit, const E: usize>(kit: K, v: &Eights<u8, E>) -> K::Six<E> {
        kit.six(v)
    }
    #[inline(always)]
    fn sums<K: Kit, const E: usize>(kit: K, of: [K::Six<E>; 6]) -> K::Sixes<E> {
        kit.sixes(of)
    }
    #[inline(always)]
    fn kept<K: Kit, const E: usize>(kit: K, sums: K::Sixes<E>) -> Eights<i16, E> {
        kit.kept(sums)
    }
    #[inline(always)]
    fn again<K: Kit, const E: usize>(kit: K, sums: &Eights<i16, E>) -> K::Sixes<E> {
        kit.again(sums)
    }
    #[inline(always)]
    fn half_way<K: Kit, const E: usize>(kit: K, sums: K::Sixes<E>, _: i32) -> Eights<u8, E> {
        kit.half_way(sums)
    }
    #[inline(always)]
    fn in_the_middle<K: Kit, const E: usize>(
        kit: K,
        of: [K::Sixes<E>; 6],
        _: i32,
    ) -> Eights<u8, E> {
        kit.in_the_middle(of)
    }
    #[inline(always)]
    fn blended<K: Kit, const N: usize, const E: usize>(
        kit: K,
        of: [Eights<u8, E>; N],
        by: [u8; N],
    ) -> Eights<u8, E> {
        kit.blended(of, by)
    }
    #[inline(always)]
    fn balanced<K: Kit, const E: usize>(
        kit: K,
        of: [&Eights<u8, E>; 2],
        by: [i16; 2],
        _: i32,
    ) -> Eights<u8, E> {
        kit.balanced(of, by)
    }
}
/// (Sums of samples of 10 bits are kept with so much less, for 16 bits to hold them.)
const LESS: i16 = 1 << 14;
impl Between for u16 {
    type Line<K: Kit, const E: usize> = [I16x8; E];
    type Sums<K: Kit, const E: usize> = [I16x8; E];
    #[inline(always)]
    fn line<K: Kit, const E: usize>(_: K, v: &Eights<u16, E>) -> [I16x8; E] {
        let mut out = [I16x8::all(0); E];
        for (out, v) in out.iter_mut().zip(v) {
            *out = I16x8::of(v.map(|v| v as i16));
        }
        out
    }
    #[inline(always)]
    fn sums<K: Kit, const E: usize>(_: K, [a, b, c, d, e, f]: [[I16x8; E]; 6]) -> [I16x8; E] {
        let mut out = [I16x8::all(0); E];
        for (h, out) in out.iter_mut().enumerate() {
            let (outer, beside, middle) = (a[h].add(f[h]), b[h].add(e[h]), c[h].add(d[h]));
            let sum = outer.add(middle.mul(I16x8::all(20)));
            *out = sum.sub(beside.mul(I16x8::all(5))).sub(I16x8::all(LESS));
        }
        out
    }
    #[inline(always)]
    fn kept<K: Kit, const E: usize>(_: K, sums: [I16x8; E]) -> Eights<i16, E> {
        let mut out = [[0; 8]; E];
        for (out, sum) in out.iter_mut().zip(sums) {
            *out = sum.get();
        }
        out
    }
    #[inline(always)]
    fn again<K: Kit, const E: usize>(_: K, sums: &Eights<i16, E>) -> [I16x8; E] {
        let mut out = [I16x8::all(0); E];
        for (out, sum) in out.iter_mut().zip(sums) {
            *out = I16x8::of(*sum);
        }
        out
    }
    #[inline(always)]
    fn half_way<K: Kit, const E: usize>(_: K, sums: [I16x8; E], top: i32) -> Eights<u16, E> {
        let mut out = [[0; 8]; E];
        for (out, sum) in out.iter_mut().zip(sums) {
            let v = sum
                .add(I16x8::all(16))
                .down::<5>()
                .add(I16x8::all(LESS >> 5));
            *out = Self::of_lanes(v.within(I16x8::all(0), I16x8::all(top as i16)));
        }
        out
    }
    #[inline(always)]
    fn in_the_middle<K: Kit, const E: usize>(
        _: K,
        [a, b, c, d, e, f]: [[I16x8; E]; 6],
        top: i32,
    ) -> Eights<u16, E> {
        let by = [[1, -5], [20, 20], [-5, 1]].map(Pair::of);
        let mut out = [[0; 8]; E];
        for (h, out) in out.iter_mut().enumerate() {
            let sums = a[h].weighed(b[h], by[0]);
            let sums = c[h].more_weighed(d[h], by[1], sums);
            let sums = e[h].more_weighed(f[h], by[2], sums);
            let v = sums[0].narrow_rounded::<10>(sums[1]);
            let v = v.add(I16x8::all(LESS >> 5));
            *out = Self::of_lanes(v.within(I16x8::all(0), I16x8::all(top as i16)));
        }
        out
    }
    #[inline(always)]
    fn blended<K: Kit, const N: usize, const E: usize>(
        _: K,
        of: [Eights<u16, E>; N],
        by: [u8; N],
    ) -> Eights<u16, E> {
        let mut out = [[0; 8]; E];
        for (h, out) in out.iter_mut().enumerate() {
            let mut sum = I16x8::all(32);
            for k in 0..N {
                sum = sum.add(Self::lanes(&of[k][h]).mul(I16x8::all(i16::from(by[k]))));
            }
            *out = Self::of_lanes(sum.down_unsigned::<6>());
        }
        out
    }
    #[inline(always)]
    fn balanced<K: Kit, const E: usize>(
        _: K,
        [one, other]: [&Eights<u16, E>; 2],
        by: [i16; 2],
        top: i32,
    ) -> Eights<u16, E> {
        let mut out = [[0; 8]; E];
        for (h, out) in out.iter_mut().enumerate() {
            let sums = Self::lanes(&one[h]).weighed(Self::lanes(&other[h]), Pair::of(by));
            let v = sums[0].narrow_rounded::<6>(sums[1]);
            *out = Self::of_lanes(v.within(I16x8::all(0), I16x8::all(top as i16)));
        }
        out
    }
}

/// Those of a line from one on.
#[inline(always)]
fn eights<S, const E: usize>(line: &[S], from: usize) -> &Eights<S, E> {
    &line[from..].as_chunks().0.as_chunks().0[0]
}
/// The first `N` of what was worked out go there, or the mean of them and of what was there.
#[inline(always)]
fn store<S: Samples, const E: usize, const N: usize>(
    out: &mut [S; N],
    made: &Eights<S, E>,
    second: bool,
) {
    if N == 8 * E {
        return put(
            &mut out.as_chunks_mut().0.as_chunks_mut().0[0],
            made,
            second,
        );
    }
    let mut made = [made[0]];
    if second {
        let mut old = [[S::default(); 8]];
        old[0][..N].copy_from_slice(out);
        made = S::means(&old, &made);
    }
    out.copy_from_slice(&made[0][..N]);
}
/// Lines as they are, `N` samples of each.
#[inline(always)]
fn copy<S: Samples, const N: usize>(lines: Lines<S>, out: &mut [S], stride: usize, second: bool) {
    for (y, lines) in lines.parts::<N>() {
        let out = RowsMut::<S, N>::new(&mut out[y * stride..], stride, lines.many());
        for (line, out) in lines.onto(out) {
            match N {
                16 => store::<S, 2, N>(out, eights(line, 0), second),
                8 => store::<S, 1, N>(out, eights(line, 0), second),
                _ if !second => *out = *line,
                _ => {
                    let mut few = [[S::default(); 8]];
                    few[0][..N].copy_from_slice(line);
                    store::<S, 1, N>(out, &few, second);
                }
            }
        }
    }
}
/// Hands over every six lines that follow each other, made ready by `of`, and where the block's line
/// goes that lies between the third and the fourth. A new line takes the place of the oldest, six steps
/// written out: so all stay where they are, in registers.
macro_rules! by_sixes {
    ($lines:expr, $outs:expr, |$line:ident| $of:expr, |$all:ident, $out:ident| $with:expr) => {{
        let (mut lines, mut outs) = ($lines, $outs);
        macro_rules! next {
            () => {
                match lines.next() {
                    Some($line) => $of,
                    None => break,
                }
            };
        }
        #[allow(clippy::never_loop)]
        loop {
            let (mut a, mut b, mut c, mut d, mut e) = (next!(), next!(), next!(), next!(), next!());
            let mut f;
            macro_rules! step {
                ($first:ident $two:ident $three:ident $four:ident $five:ident $new:ident) => {
                    let Some($out) = outs.next() else {
                        break;
                    };
                    $new = next!();
                    let $all = [$first, $two, $three, $four, $five, $new];
                    $with;
                };
            }
            loop {
                step!(a b c d e f);
                step!(b c d e f a);
                step!(c d e f a b);
                step!(d e f a b c);
                step!(e f a b c d);
                step!(f a b c d e);
            }
            break;
        }
    }};
}

/// A block of one plane.
struct Strip<'a, 'b, S> {
    /// What it is made of: from two samples before it on where it lies between samples, and from two
    /// lines above it on where it lies between lines.
    lines: Lines<'a, S>,
    /// How many quarters it lies between them, across and down.
    part: [usize; 2],
    high: usize,
    to: To<'b, S, 1>,
}
/// Luma, or a plane of chroma that is made like it: `wide` x `high` samples at `at`, which is in quarters of
/// a sample.
pub(super) fn luma<S: Samples>(
    from: &Reference<S>,
    c: usize,
    at: (i32, i32),
    (wide, high): (usize, usize),
    to: To<S, 1>,
    work: &mut Work<S>,
) {
    if !S::SMALL && to.top > 1023 {
        return luma_slowly(from, c, at, (wide, high), to);
    }
    match wide {
        16 => strip::<S, 2, 16, 21, 16>(from, c, at, high, to, work),
        8 => strip::<S, 1, 8, 13, 8>(from, c, at, high, to, work),
        _ => strip::<S, 1, 8, 13, 4>(from, c, at, high, to, work),
    }
}
/// `W` samples, which are `E` times eight, are worked out at once, `L` read for them, and the first `N` kept.
#[inline(never)]
fn strip<S: Samples, const E: usize, const W: usize, const L: usize, const N: usize>(
    from: &Reference<S>,
    c: usize,
    at: (i32, i32),
    high: usize,
    to: To<S, 1>,
    work: &mut Work<S>,
) {
    let part = [at.0, at.1].map(|v| (v & 3) as usize);
    let [left, above] = part.map(|part| if part == 0 { 0 } else { BEFORE as i32 });
    let at = ((at.0 >> 2) - left, (at.1 >> 2) - above);
    let many = high + if above == 0 { 0 } else { MORE };
    let Work {
        found,
        own,
        sums,
        half,
    } = work;
    let (frame, of) = (&from.frame, from.part);
    let [lines] = match left {
        0 => frame.lines::<W, 1>(of, [c], at, many, own),
        _ => frame.lines::<L, 1>(of, [c], at, many, own),
    };
    let strip = Strip {
        lines,
        part,
        high,
        to,
    };
    go!(
        found,
        cfg!(target_arch = "x86_64"),
        usual / best::<S, E, W, L, N>(strip, sums, half)
    );
}
#[cfg_attr(target_arch = "x86_64", inline(never))]
#[cfg_attr(not(target_arch = "x86_64"), inline(always))]
fn usual<S: Samples, const E: usize, const W: usize, const L: usize, const N: usize>(
    strip: Strip<S>,
    sums: &mut [Eights<i16, 2>; MOST],
    half: &mut Block<S>,
) {
    made::<S, Usual, E, W, L, N>(Usual, strip, sums, half);
}
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2"))]
#[cfg_attr(target_arch = "aarch64", target_feature(enable = "dotprod"))]
#[inline(never)]
fn best<S: Samples, const E: usize, const W: usize, const L: usize, const N: usize>(
    kit: Best,
    strip: Strip<S>,
    sums: &mut [Eights<i16, 2>; MOST],
    half: &mut Block<S>,
) {
    made::<S, Best, E, W, L, N>(kit, strip, sums, half);
}
/// Half way between the samples of a line, of which the first is two before the block.
#[inline(always)]
fn across<S: Samples, K: Kit, const E: usize>(kit: K, line: &[S]) -> S::Sums<K, E> {
    let of = [
        S::line(kit, eights(line, 0)),
        S::line(kit, eights(line, 1)),
        S::line(kit, eights(line, 2)),
        S::line(kit, eights(line, 3)),
        S::line(kit, eights(line, 4)),
        S::line(kit, eights(line, 5)),
    ];
    S::sums(kit, of)
}
#[inline(always)]
fn made<S: Samples, K: Kit, const E: usize, const W: usize, const L: usize, const N: usize>(
    kit: K,
    strip: Strip<S>,
    sums: &mut [Eights<i16, 2>; MOST],
    half: &mut Block<S>,
) {
    let Strip {
        lines,
        part: [dx, dy],
        high,
        to:
            To {
                out: [out],
                stride,
                second,
                top,
            },
    } = strip;
    // A quarter is the mean of the two nearest ones there are otherwise: of those to its right, or below it.
    let (right, below) = (dx / 2, dy / 2);
    match (dx, dy) {
        (0, 0) => copy::<S, N>(lines, out, stride, second),
        (_, 0) => {
            for (y, lines) in lines.parts::<L>() {
                let out = RowsMut::<S, N>::new(&mut out[y * stride..], stride, lines.many());
                for (line, out) in lines.onto(out) {
                    let mut v = S::half_way(kit, across::<S, K, E>(kit, line), top);
                    if dx != 2 {
                        v = S::means(&v, eights(line, BEFORE + right));
                    }
                    store(out, &v, second);
                }
            }
        }
        (0, _) => {
            let outs = RowsMut::<S, N>::new(out, stride, high);
            by_sixes!(
                lines.all::<W>(),
                outs,
                |line| (line, S::line::<K, E>(kit, eights(line, 0))),
                |all, out| {
                    let [a, b, c, d, e, f] = all;
                    let of = [a.1, b.1, c.1, d.1, e.1, f.1];
                    let mut v = S::half_way(kit, S::sums(kit, of), top);
                    if dy != 2 {
                        v = S::means(&v, eights(if below == 0 { c.0 } else { d.0 }, 0));
                    }
                    store(out, &v, second);
                }
            );
        }
        (2, _) | (_, 2) => {
            // (Those between two lines first, which have a way of their own.)
            if dx != 2 {
                let outs = half[..high].iter_mut();
                by_sixes!(
                    lines.all::<L>(),
                    outs,
                    |line| S::line::<K, E>(kit, eights(line, BEFORE + right)),
                    |all, out| {
                        let v = S::half_way::<K, E>(kit, S::sums(kit, all), top);
                        out.as_chunks_mut::<8>().0[..E].copy_from_slice(&v);
                    }
                );
            }
            let sums = &mut sums[..high + MORE];
            for (line, out) in lines.all::<L>().zip(&mut *sums) {
                let v = S::kept::<K, E>(kit, across(kit, line));
                out[..E].copy_from_slice(&v);
            }
            let outs = RowsMut::<S, N>::new(out, stride, high).zip(&*half);
            by_sixes!(
                sums.iter(),
                outs,
                |line| S::again::<K, E>(kit, &line.as_chunks().0[0]),
                |all, to| {
                    let (out, half) = to;
                    let mut v = S::in_the_middle(kit, all, top);
                    if dx != 2 {
                        v = S::means(&v, eights(half, 0));
                    } else if dy != 2 {
                        v = S::means(&v, &S::half_way(kit, all[2 + below], top));
                    }
                    store(out, &v, second);
                }
            );
        }
        _ => {
            let outs = RowsMut::<S, N>::new(out, stride, high);
            by_sixes!(
                lines.all::<L>(),
                outs,
                |line| (line, S::line::<K, E>(kit, eights(line, BEFORE + right))),
                |all, out| {
                    let [a, b, c, d, e, f] = all;
                    let of = [a.1, b.1, c.1, d.1, e.1, f.1];
                    let v = S::half_way(kit, S::sums(kit, of), top);
                    let line = if below == 0 { c.0 } else { d.0 };
                    let other = S::half_way(kit, across::<S, K, E>(kit, line), top);
                    store(out, &S::means(&v, &other), second);
                }
            );
        }
    }
}

/// Both planes of chroma at once: `wide` (up to 8) x `high` samples of each at `at`, which is in eighths
/// of a sample.
pub(super) fn chroma<S: Samples>(
    from: &Reference<S>,
    at: (i32, i32),
    (wide, high): (usize, usize),
    to: To<S, 2>,
    work: &mut Work<S>,
) {
    if !S::SMALL && to.top > 1023 {
        return chroma_slowly(from, at, (wide, high), to);
    }
    match wide {
        8 => both::<S, 2, 8, 9, 8>(from, at, high, to, work),
        4 => both::<S, 1, 4, 5, 4>(from, at, high, to, work),
        _ => both::<S, 1, 4, 5, 2>(from, at, high, to, work),
    }
}
/// `W` samples of each plane, which are `E` times eight together, are worked out at once, `L` read for them,
/// and the first `N` kept.
#[inline(never)]
fn both<S: Samples, const E: usize, const W: usize, const L: usize, const N: usize>(
    from: &Reference<S>,
    at: (i32, i32),
    high: usize,
    to: To<S, 2>,
    work: &mut Work<S>,
) {
    let part = [at.0, at.1].map(|v| (v & 7) as u8);
    let at = (at.0 >> 3, at.1 >> 3);
    let many = high + usize::from(part[1] > 0);
    let Work { found, own, .. } = work;
    let (frame, of) = (&from.frame, from.part);
    let lines = match part[0] {
        0 => frame.lines::<W, 2>(of, [1, 2], at, many, own),
        _ => frame.lines::<L, 2>(of, [1, 2], at, many, own),
    };
    go!(
        found,
        cfg!(target_arch = "x86_64"),
        usual_both / best_both::<S, E, W, L, N>(lines, part, high, to)
    );
}
#[cfg_attr(target_arch = "x86_64", inline(never))]
#[cfg_attr(not(target_arch = "x86_64"), inline(always))]
fn usual_both<S: Samples, const E: usize, const W: usize, const L: usize, const N: usize>(
    lines: [Lines<S>; 2],
    part: [u8; 2],
    high: usize,
    to: To<S, 2>,
) {
    made_both::<S, Usual, E, W, L, N>(Usual, lines, part, high, to);
}
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_endian = "little")
))]
#[cfg_attr(target_arch = "x86_64", target_feature(enable = "avx2"))]
#[cfg_attr(target_arch = "aarch64", target_feature(enable = "dotprod"))]
#[inline(never)]
fn best_both<S: Samples, const E: usize, const W: usize, const L: usize, const N: usize>(
    kit: Best,
    lines: [Lines<S>; 2],
    part: [u8; 2],
    high: usize,
    to: To<S, 2>,
) {
    made_both::<S, Best, E, W, L, N>(kit, lines, part, high, to);
}
/// Samples of both planes, from one of a line on: eight of each, or four and four.
#[inline(always)]
fn of_both<S: Samples, const E: usize>(u: &[S], v: &[S], from: usize) -> Eights<S, E> {
    let mut all = [[S::default(); 8]; E];
    if E == 2 {
        all[0].copy_from_slice(&u[from..from + 8]);
        all[E - 1].copy_from_slice(&v[from..from + 8]);
    } else {
        all[0][..4].copy_from_slice(&u[from..from + 4]);
        all[0][4..].copy_from_slice(&v[from..from + 4]);
    }
    all
}
#[inline(always)]
fn made_both<S: Samples, K: Kit, const E: usize, const W: usize, const L: usize, const N: usize>(
    kit: K,
    [us, vs]: [Lines<S>; 2],
    [dx, dy]: [u8; 2],
    high: usize,
    to: To<S, 2>,
) {
    let To {
        out: [u, v],
        stride,
        second,
        ..
    } = to;
    if dx == 0 && dy == 0 {
        copy::<S, N>(us, u, stride, second);
        return copy::<S, N>(vs, v, stride, second);
    }
    let mut outs = RowsMut::<S, N>::new(u, stride, high).zip(RowsMut::<S, N>::new(v, stride, high));
    let mut store = |made: Eights<S, E>| {
        let Some((u, v)) = outs.next() else {
            return;
        };
        if E == 2 {
            store::<S, 1, N>(u, &[made[0]], second);
            store::<S, 1, N>(v, &[made[E - 1]], second);
            return;
        }
        let (one, other) = made[0].split_at(4);
        let mut half = [[S::default(); 8]];
        half[0][..4].copy_from_slice(one);
        store::<S, 1, N>(u, &half, second);
        half[0][..4].copy_from_slice(other);
        store::<S, 1, N>(v, &half, second);
    };
    // (Band by band: so where the lines of the next one are is asked no more often than there are bands.)
    let across = [8 - dx, dx];
    if dy == 0 {
        for ((_, us), (_, vs)) in us.parts::<L>().zip(vs.parts::<L>()) {
            for (u, v) in us.zip(vs) {
                let of = [of_both::<S, E>(u, v, 0), of_both::<S, E>(u, v, 1)];
                store(S::blended(kit, of, across.map(|by| by * 8)));
            }
        }
    } else if dx == 0 {
        let mut above = None;
        for ((_, us), (_, vs)) in us.parts::<W>().zip(vs.parts::<W>()) {
            for (u, v) in us.zip(vs) {
                let line = of_both::<S, E>(u, v, 0);
                if let Some(above) = above.replace(line) {
                    store(S::blended(kit, [above, line], [8 * (8 - dy), 8 * dy]));
                }
            }
        }
    } else {
        let by = [
            across[0] * (8 - dy),
            across[1] * (8 - dy),
            across[0] * dy,
            across[1] * dy,
        ];
        let mut above = None;
        for ((_, us), (_, vs)) in us.parts::<L>().zip(vs.parts::<L>()) {
            for (u, v) in us.zip(vs) {
                let line = [of_both::<S, E>(u, v, 0), of_both::<S, E>(u, v, 1)];
                if let Some([a, b]) = above.replace(line) {
                    store(S::blended(kit, [a, b, line[0], line[1]], by));
                }
            }
        }
    }
}

/// The same of samples of more than ten bits, one after the other. (No film has them.)
#[cold]
fn luma_slowly<S: Samples>(
    from: &Reference<S>,
    c: usize,
    at: (i32, i32),
    (wide, high): (usize, usize),
    to: To<S, 1>,
) {
    let mut around = [[S::default(); MOST]; MOST];
    let corner = ((at.0 >> 2) - BEFORE as i32, (at.1 >> 2) - BEFORE as i32);
    from.frame
        .copy(from.part, c, corner, &mut around[..high + MORE]);
    let part = [at.0 & 3, at.1 & 3];
    let To {
        out: [out],
        stride,
        second,
        top,
    } = to;
    for (y, line) in out.chunks_mut(stride).take(high).enumerate() {
        for (x, out) in line[..wide].iter_mut().enumerate() {
            let of = |dx: usize, dy: usize| around[y + dy][x + dx].get();
            let v = S::of(between(of, part, top));
            *out = if second { out.mean(v) } else { v };
        }
    }
}
/// A sample that lies so many quarters between others, as the standard says it (8.4.2.2.1). `of`: those
/// around it, from two before and two above on.
fn between(of: impl Fn(usize, usize) -> i32, [dx, dy]: [i32; 2], top: i32) -> i32 {
    let six =
        |of: &dyn Fn(usize) -> i32| of(0) - 5 * of(1) + 20 * of(2) + 20 * of(3) - 5 * of(4) + of(5);
    let half = |sum: i32| ((sum + 16) >> 5).clamp(0, top);
    // Between two samples of a line; and between two lines.
    let across = |y: usize| half(six(&|x| of(x, y)));
    let down = |x: usize| half(six(&|y| of(x, y)));
    let middle = || {
        let sum = six(&|y| six(&|x| of(x, y)));
        ((sum + 512) >> 10).clamp(0, top)
    };
    let mean = |a: i32, b: i32| (a + b + 1) >> 1;
    let (right, below) = (2 + dx as usize / 2, 2 + dy as usize / 2);
    match (dx, dy) {
        (0, 0) => of(2, 2),
        (2, 0) => across(2),
        (0, 2) => down(2),
        (2, 2) => middle(),
        (_, 0) => mean(of(right, 2), across(2)),
        (0, _) => mean(of(2, below), down(2)),
        (2, _) => mean(across(below), middle()),
        (_, 2) => mean(down(right), middle()),
        _ => mean(across(below), down(right)),
    }
}
#[cold]
fn chroma_slowly<S: Samples>(
    from: &Reference<S>,
    at: (i32, i32),
    (wide, high): (usize, usize),
    to: To<S, 2>,
) {
    let [dx, dy] = [at.0 & 7, at.1 & 7];
    for (c, out) in to.out.into_iter().enumerate() {
        let mut around = [[S::default(); 9]; 17];
        let lines = &mut around[..=high];
        from.frame
            .copy(from.part, 1 + c, (at.0 >> 3, at.1 >> 3), lines);
        for (y, line) in out.chunks_mut(to.stride).take(high).enumerate() {
            for (x, out) in line[..wide].iter_mut().enumerate() {
                let of = |i: usize, k: usize| around[y + k][x + i].get();
                let above = of(0, 0) * (8 - dx) + of(1, 0) * dx;
                let line = of(0, 1) * (8 - dx) + of(1, 1) * dx;
                let v = S::of((above * (8 - dy) + line * dy + 32) >> 6);
                *out = if to.second { out.mean(v) } else { v };
            }
        }
    }
}

/// What a block, or two mixed, are multiplied with and moved by.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Weight {
    pub by: [i32; 2],
    pub offset: [i32; 2],
    /// In parts of `2^shift`.
    pub shift: u32,
}
impl Weight {
    /// By how much both together are moved.
    fn offset(&self) -> i32 {
        (self.offset[0] + self.offset[1] + 1) >> 1
    }
    /// Two blocks count alike: what is left is their mean.
    fn even(&self) -> bool {
        self.by == [1 << self.shift; 2] && self.offset == [0; 2]
    }
}

/// Whether 16 bits hold whatever samples come to with these weights, before they are moved down by
/// `shift` and after `offset` is added: with 8 bits to a sample nearly any that a stream may have.
fn fits(by: [i32; 2], shift: u32, offset: i32, top: i32) -> bool {
    let most = by.map(|by| by.max(0) * top).iter().sum::<i32>() + ((1 << shift) >> 1);
    let least = by.map(|by| by.min(0) * top).iter().sum::<i32>();
    let all = [
        most,
        least,
        (most >> shift) + offset,
        (least >> shift) + offset,
    ];
    all.iter().all(|v| i16::try_from(*v).is_ok())
}
/// The two ways to weigh, in 16 and in 32 bits; `N` samples of each line.
macro_rules! weights {
    ($weigh:ident, $mix:ident, $int:ty) => {
        fn $weigh<S: Samples, const N: usize>(
            out: RowsMut<S, N>,
            (by, offset, shift): (i32, i32, u32),
            top: i32,
        ) {
            let [offset, half, top] = [offset, (1 << shift) >> 1, top].map(|v| v as $int);
            for v in out.flatten() {
                let v_by = <$int>::from(v.get() as i16).wrapping_mul(<$int>::from(by as i16));
                let moved = (v_by.wrapping_add(half) >> shift).wrapping_add(offset);
                *v = S::of(i32::from(moved.max(0).min(top)));
            }
        }
        fn $mix<S: Samples, const N: usize>(
            out: RowsMut<S, N>,
            other: &[S],
            weight: &Weight,
            top: i32,
        ) {
            let Weight { by, shift, .. } = weight;
            let [offset, half, top] = [weight.offset(), 1 << shift, top].map(|v| v as $int);
            let by = by.map(|by| by as i16);
            for (out, other) in out.zip(other.as_chunks::<16>().0) {
                for (v, w) in out.iter_mut().zip(other) {
                    let each = |v: S, by: i16| <$int>::from(v.get() as i16).wrapping_mul(by.into());
                    let sum = each(*v, by[0]).wrapping_add(each(*w, by[1]));
                    let moved = (sum.wrapping_add(half) >> (shift + 1)).wrapping_add(offset);
                    *v = S::of(i32::from(moved.max(0).min(top)));
                }
            }
        }
    };
}
weights!(weigh_16, mix_16, i16);
weights!(weigh_32, mix_32, i32);

/// Weighs a block of so many samples where it stands.
pub(super) fn weigh<S: Samples>(
    out: &mut [S],
    stride: usize,
    (wide, high): (usize, usize),
    weight: (i32, i32, u32),
    top: i32,
) {
    fn some<S: Samples, const N: usize>(
        out: &mut [S],
        (stride, high): (usize, usize),
        weight: (i32, i32, u32),
        top: i32,
    ) {
        let out = RowsMut::<S, N>::new(out, stride, high);
        let (by, offset, shift) = weight;
        match fits([by, 0], shift, offset, top) {
            true => weigh_16(out, weight, top),
            false => weigh_32(out, weight, top),
        }
    }
    let (by, offset, shift) = weight;
    // (Most change nothing: only a few pictures of a list are fainter than others.)
    if by == 1 << shift && offset == 0 {
        return;
    }
    match wide {
        16 => some::<S, 16>(out, (stride, high), weight, top),
        8 => some::<S, 8>(out, (stride, high), weight, top),
        4 => some::<S, 4>(out, (stride, high), weight, top),
        _ => some::<S, 2>(out, (stride, high), weight, top),
    }
}

/// Two blocks become one, in `out`; the lines of the other lie 16 samples apart.
pub(super) fn mix<S: Samples>(
    out: &mut [S],
    stride: usize,
    other: &[S],
    (wide, high): (usize, usize),
    weight: &Weight,
    top: i32,
) {
    match wide {
        16 => mix_of::<S, 2, 16>(out, stride, other, high, weight, top),
        8 => mix_of::<S, 1, 8>(out, stride, other, high, weight, top),
        4 => mix_of::<S, 1, 4>(out, stride, other, high, weight, top),
        _ => mix_of::<S, 1, 2>(out, stride, other, high, weight, top),
    }
}
fn mix_of<S: Samples, const E: usize, const N: usize>(
    out: &mut [S],
    stride: usize,
    other: &[S],
    high: usize,
    weight: &Weight,
    top: i32,
) {
    let out = RowsMut::<S, N>::new(out, stride, high);
    if weight.even() {
        for (out, other) in out.zip(other.as_chunks::<16>().0) {
            store::<S, E, N>(out, eights(other, 0), true);
        }
        return;
    }
    // (As pictures in between have it that are nearer to one of the two than to the other.)
    let near = weight.shift == 5 && weight.offset == [0; 2];
    if near && weight.by[0] + weight.by[1] == 64 && (-64..=128).contains(&weight.by[0]) {
        let by = weight.by.map(|by| by as i16);
        if S::SMALL || top <= 1023 {
            for (out, other) in out.zip(other.as_chunks::<16>().0) {
                let mut own = [[S::default(); 8]; E];
                own.as_flattened_mut()[..N].copy_from_slice(out);
                let made = S::balanced(Usual, [&own, eights(other, 0)], by, top);
                store(out, &made, false);
            }
            return;
        }
    }
    match fits(weight.by, weight.shift + 1, weight.offset(), top) {
        true => mix_16(out, other, weight, top),
        false => mix_32(out, other, weight, top),
    }
}

#[cfg(test)]
mod tests {
    use super::super::frame::{Band, Frame, Rows, Size};
    use super::*;
    use crate::bitstream::h264_dpb::Part;
    use crate::robust::Rng;
    use std::sync::Arc;

    /// Often as dark or as bright as can be, where sums are the largest.
    fn some<S: Samples>(rng: &mut Rng, top: i32) -> S {
        S::of(match rng.below(4) {
            0 => 0,
            1 => top,
            _ => rng.below(top as usize + 1) as i32,
        })
    }
    /// Blocks are what the standard says, wherever they lie between samples or beyond an edge, and whatever their
    /// size.
    #[test]
    fn blocks_are_taken_as_the_standard_says() {
        fn check<S: Samples + std::fmt::Debug>(rng: &mut Rng, top: i32) {
            let size = Size {
                columns: 4,
                rows: 4,
                planes: 3,
                halved: [1, 1],
            };
            let frame = Frame::<S>::new(size, 1, Rows::Single);
            for i in 0..size.rows {
                let mut band = Band::new(size, 1);
                for v in band.planes.iter_mut().flatten() {
                    *v = some(rng, top);
                }
                frame.give(i, band);
            }
            let from = Reference {
                frame: Arc::new(frame),
                part: Part::Whole,
                orders: [0; 2],
                long: false,
            };
            let mut room = Room::<S>::new();
            for round in 0..6000 {
                let wide = [16, 8, 4][rng.below(3)];
                let high = [16, 8, 4][rng.below(3)];
                let part = [round & 3, round >> 2 & 3];
                let at = part.map(|part| (rng.below(110) as i32 - 24) * 4 + part);
                let second = rng.below(2) == 1;
                let old: Vec<S> = (0..20 * 16).map(|_| some(rng, top)).collect();
                let mut out = old.clone();
                let to = To {
                    out: [&mut out[..]],
                    stride: 20,
                    second,
                    top,
                };
                luma(&from, 0, (at[0], at[1]), (wide, high), to, &mut room.work);
                let right = |c: usize, x: i32, y: i32| {
                    let last = [size.stride(c), size.lines(c)].map(|n| n as i32 - 1);
                    let (x, y) = (x.clamp(0, last[0]), y.clamp(0, last[1]));
                    from.frame.line(c, y as usize)[x as usize].get()
                };
                let mix = |new: i32, old: S| match second {
                    true => (new + old.get() + 1) >> 1,
                    false => new,
                };
                for (i, (out, old)) in out.iter().zip(&old).enumerate() {
                    let (x, y) = (i % 20, i / 20);
                    if x >= wide || y >= high {
                        assert_eq!(out.get(), old.get(), "{x} {y} is not part of it");
                        continue;
                    }
                    let place = [(at[0] >> 2) + x as i32, (at[1] >> 2) + y as i32];
                    let of = |dx: usize, dy: usize| {
                        right(0, place[0] + dx as i32 - 2, place[1] + dy as i32 - 2)
                    };
                    let v = mix(between(of, part, top), *old);
                    assert_eq!(
                        out.get(),
                        v,
                        "{at:?} {part:?} {wide} x {high}: {x} {y} of {top}"
                    );
                }

                let at = [0, 1].map(|i| {
                    let part = [round & 7, round >> 3 & 7][i];
                    (rng.below(70) as i32 - 18) * 8 + part
                });
                let (wide, high) = ([8, 4, 2][rng.below(3)], [16, 8, 4, 2][rng.below(4)]);
                let (mut u, mut v) = (old.clone(), old.clone());
                let to = To {
                    out: [&mut u[..], &mut v[..]],
                    stride: 20,
                    second,
                    top,
                };
                chroma(&from, (at[0], at[1]), (wide, high), to, &mut room.work);
                for (c, out) in [(1, &u), (2, &v)] {
                    for (i, (out, old)) in out.iter().zip(&old).enumerate() {
                        let (x, y) = (i % 20, i / 20);
                        if x >= wide || y >= high {
                            assert_eq!(out.get(), old.get(), "{x} {y} is not part of it");
                            continue;
                        }
                        let of = |i: i32, k: i32| {
                            right(c, (at[0] >> 3) + x as i32 + i, (at[1] >> 3) + y as i32 + k)
                        };
                        let [dx, dy] = at.map(|at| at & 7);
                        let line = |k: i32| of(0, k) * (8 - dx) + of(1, k) * dx;
                        let new = (line(0) * (8 - dy) + line(1) * dy + 32) >> 6;
                        assert_eq!(out.get(), mix(new, *old), "{at:?} {wide} x {high}: {x} {y}");
                    }
                }
            }
        }
        let mut rng = Rng(5);
        check::<u8>(&mut rng, 255);
        check::<u16>(&mut rng, 1023);
        check::<u16>(&mut rng, 16_383);
    }

    /// Blocks weigh what the standard says, whether 16 bits hold it or not.
    #[test]
    fn blocks_are_weighed_right() {
        fn check<S: Samples + std::fmt::Debug>(rng: &mut Rng, top: i32) {
            // (Often as pictures in between have them: 64 together.)
            let near = rng.below(3) == 0;
            let shift = if near { 5 } else { rng.below(8) as u32 };
            let mut by = || match rng.below(3) {
                0 => 1 << shift,
                _ => rng.below(256) as i32 - 128,
            };
            let mut by = [by(), by()];
            if near {
                by[0] = rng.below(193) as i32 - 64;
                by[1] = 64 - by[0];
            }
            let offset = [0, 1].map(|_| match near {
                true => 0,
                false => rng.below(3) as i32 * (rng.below(256) as i32 - 128) / 2,
            });
            let one: Vec<S> = (0..20 * 16).map(|_| some(rng, top)).collect();
            let two: Vec<S> = (0..256).map(|_| some(rng, top)).collect();
            let (wide, high) = ([16, 8, 4, 2][rng.below(4)], [16, 8, 4, 2][rng.below(4)]);
            let inside = |i: usize| i % 20 < wide && i / 20 < high;
            let half = (1 << shift) >> 1;
            let mut out = one.clone();
            weigh(&mut out, 20, (wide, high), (by[0], offset[0], shift), top);
            for (i, (out, v)) in out.iter().zip(&one).enumerate() {
                let right = ((v.get() * by[0] + half) >> shift) + offset[0];
                let right = if inside(i) {
                    right.clamp(0, top)
                } else {
                    v.get()
                };
                assert_eq!(out.get(), right, "{v:?} {by:?} {shift}");
            }
            let mut out = one.clone();
            let weight = Weight { by, offset, shift };
            mix(&mut out, 20, &two, (wide, high), &weight, top);
            for (i, (out, v)) in out.iter().zip(&one).enumerate() {
                let w = two[(i / 20 * 16 + i % 20) % 256];
                let sum = v.get() * by[0] + w.get() * by[1] + (1 << shift);
                let right = (sum >> (shift + 1)) + ((offset[0] + offset[1] + 1) >> 1);
                let right = if inside(i) {
                    right.clamp(0, top)
                } else {
                    v.get()
                };
                assert_eq!(out.get(), right, "{v:?} {w:?} {by:?} {shift}");
            }
        }
        let mut rng = Rng(7);
        for _ in 0..6000 {
            check::<u8>(&mut rng, 255);
            check::<u16>(&mut rng, 1023);
            check::<u16>(&mut rng, 16_383);
        }
    }
}
