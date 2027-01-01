//! The same for 32-bit ARM, as televisions have it: by NEON, which every such processor has that Veylo
//! is built for (`tools/native/apk.sh` and `ipk.sh` say so).
//!
//! Rust has no names yet for these instructions there, so they are written out, each by itself: the
//! compiler still chooses the registers, and leaves out what nobody asks for. It knows half a register
//! as an `f64`, of which here only the bits count; where an instruction wants a whole one it is always
//! the first, or the first two.
use std::arch::asm;
use std::mem::transmute;

/// Half a register: eight bytes, four numbers of 16 bits or two of 32.
type Half = f64;
type Whole = [Half; 2];
pub(super) type I16x8 = Whole;
pub(super) type I32x4 = Whole;
pub(super) type Pair = [Half; 2];
pub(super) type Times = Half;
pub(super) type Taps = [Half; 8];
pub(super) type U8x16 = Whole;
pub(super) type Weighed = Whole;
pub(super) type Tap = Half;

/// One instruction: half a register made of one (and a number), or of two.
macro_rules! half {
    ($what:literal, $a:expr) => {{
        let out: Half;
        asm!(
            concat!($what, " {out}, {a}"), out = lateout(dreg) out, a = in(dreg) $a,
            options(pure, nomem, nostack, preserves_flags),
        );
        out
    }};
    ($what:literal, $a:expr, # $by:expr) => {{
        let out: Half;
        asm!(
            concat!($what, " {out}, {a}, #{by}"),
            out = lateout(dreg) out, a = in(dreg) $a, by = const $by,
            options(pure, nomem, nostack, preserves_flags),
        );
        out
    }};
    ($what:literal, $a:expr, $b:expr) => {{
        let out: Half;
        asm!(
            concat!($what, " {out}, {a}, {b}"),
            out = lateout(dreg) out, a = in(dreg) $a, b = in(dreg) $b,
            options(pure, nomem, nostack, preserves_flags),
        );
        out
    }};
    ($what:literal, $a:expr, $b:expr, # $by:expr) => {{
        let out: Half;
        asm!(
            concat!($what, " {out}, {a}, {b}, #{by}"),
            out = lateout(dreg) out, a = in(dreg) $a, b = in(dreg) $b, by = const $by,
            options(pure, nomem, nostack, preserves_flags),
        );
        out
    }};
}
/// The same for both halves.
macro_rules! whole {
    ($what:literal, $a:expr) => {{
        let a = $a;
        [half!($what, a[0]), half!($what, a[1])]
    }};
    ($what:literal, $a:expr, # $by:expr) => {{
        let a = $a;
        [half!($what, a[0], # $by), half!($what, a[1], # $by)]
    }};
    ($what:literal, $a:expr, $b:expr) => {{
        let (a, b) = ($a, $b);
        [half!($what, a[0], b[0]), half!($what, a[1], b[1])]
    }};
}
/// One that works on two halves in their place: the places of both taken in turns, or sorted.
macro_rules! mixed {
    ($what:literal, $a:expr, $b:expr) => {{
        let (mut a, mut b): (Half, Half) = ($a, $b);
        asm!(
            concat!($what, " {a}, {b}"), a = inout(dreg) a, b = inout(dreg) b,
            options(pure, nomem, nostack, preserves_flags),
        );
        [a, b]
    }};
}
/// A whole register of one half, or of two.
macro_rules! widened {
    ($what:literal, $a:expr $(, $b:expr)?) => {{
        let (low, high): (Half, Half);
        asm!(
            concat!($what, " q0, {a}" $(, widened!(@ $b))?), a = in(dreg) $a, $(b = in(dreg) $b,)?
            lateout("d0") low, lateout("d1") high,
            options(pure, nomem, nostack, preserves_flags),
        );
        [low, high]
    }};
    (@ $b:expr) => { ", {b}" };
}
/// The products of two halves, more or less than what there is.
macro_rules! gathered {
    ($what:literal, $sum:expr, $a:expr, $b:expr) => {{
        let sum: Whole = $sum;
        let (low, high): (Half, Half);
        asm!(
            concat!($what, " q0, {a}, {b}"), a = in(dreg) $a, b = in(dreg) $b,
            inlateout("d0") sum[0] => low, inlateout("d1") sum[1] => high,
            options(pure, nomem, nostack, preserves_flags),
        );
        [low, high]
    }};
}
/// Half a register of a whole one.
macro_rules! narrowed {
    ($what:literal, $v:expr $(, # $by:expr)?) => {{
        let v: Whole = $v;
        let out: Half;
        asm!(
            concat!($what, " {out}, q0" $(, narrowed!(@ $by))?),
            out = lateout(dreg) out, in("d0") v[0], in("d1") v[1], $(by = const $by,)?
            options(pure, nomem, nostack, preserves_flags),
        );
        out
    }};
    (@ $by:expr) => { ", #{by}" };
}

/// The same byte, number of 16 bits or number of 32 in every place.
#[inline(always)]
fn bytes_of(v: u8) -> Half {
    words_of(u32::from(v) * 0x0101_0101)
}
#[inline(always)]
fn numbers_of(v: i16) -> Half {
    words_of(u32::from(v as u16) * 0x0001_0001)
}
#[inline(always)]
fn words_of(v: u32) -> Half {
    Half::from_bits(u64::from(v) << 32 | u64::from(v))
}
/// Each byte less 128, as one with a sign.
#[inline(always)]
fn around(v: Half) -> Half {
    unlike(v, bytes_of(128))
}
#[inline(always)]
fn unlike(a: Half, b: Half) -> Half {
    // SAFETY: an instruction of NEON on registers alone.
    unsafe { half!("veor", a, b) }
}
#[inline(always)]
fn bits(v: Whole) -> u32 {
    // SAFETY: as above.
    let some = unsafe { half!("vorr", v[0], v[1]) }.to_bits();
    some as u32 | (some >> 32) as u32
}
/// Sums of each two neighbours.
#[inline(always)]
fn by_twos(a: Whole, b: Whole) -> Whole {
    // SAFETY: as above.
    unsafe {
        [
            half!("vpadd.i16", a[0], a[1]),
            half!("vpadd.i16", b[0], b[1]),
        ]
    }
}
#[inline(always)]
fn by_twos_32(a: Whole, b: Whole) -> Whole {
    // SAFETY: as above.
    unsafe {
        [
            half!("vpadd.i32", a[0], a[1]),
            half!("vpadd.i32", b[0], b[1]),
        ]
    }
}
#[inline(always)]
pub(super) fn sums<const N: usize>(from: [Weighed; N], by: [Tap; N]) -> [I16x8; 2] {
    [sums_of_half(&from, by, 0), sums_of_half(&from, by, 1)]
}
#[inline(always)]
pub(super) fn sums_half<const N: usize>(from: [Weighed; N], by: [Tap; N]) -> I16x8 {
    sums_of_half(&from, by, 0)
}
#[inline(always)]
fn sums_of_half<const N: usize>(from: &[Weighed; N], by: [Tap; N], half: usize) -> I16x8 {
    // SAFETY: as above.
    unsafe {
        let mut sum = widened!("vmull.s8", from[0][half], by[0]);
        for k in 1..N {
            sum = gathered!("vmlal.s8", sum, from[k][half], by[k]);
        }
        sum
    }
}
/// The bytes of a table that stand at these places.
#[inline(always)]
fn looked_up(table: Half, places: Half) -> Half {
    let out: Half;
    // SAFETY: as above.
    unsafe {
        asm!(
            "vtbl.8 {out}, {{{table}}}, {places}",
            out = lateout(dreg) out, table = in(dreg) table, places = in(dreg) places,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    out
}
#[inline(always)]
fn looked_up_in_whole(table: Whole, places: Half) -> Half {
    let out: Half;
    // SAFETY: as above.
    unsafe {
        asm!(
            "vtbl.8 {out}, {{d0, d1}}, {places}", out = lateout(dreg) out,
            places = in(dreg) places, in("d0") table[0], in("d1") table[1],
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    out
}
/// The bits of one where there are some, those of the other elsewhere.
#[inline(always)]
fn chosen(which: Half, a: Half, b: Half) -> Half {
    let mut out = which;
    // SAFETY: as above.
    unsafe {
        asm!(
            "vbsl {out}, {a}, {b}", out = inout(dreg) out, a = in(dreg) a, b = in(dreg) b,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    out
}
/// The first of four numbers, four times.
#[inline(always)]
fn first(v: Half) -> Half {
    let out: Half;
    // SAFETY: as above.
    unsafe {
        asm!(
            "vdup.16 {out}, {v}[0]", out = lateout(dreg) out, v = in(dreg) v,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    out
}
/// Eight bytes from the place `N` on, of sixteen.
macro_rules! from_on {
    ($a:expr, $b:expr, $n:literal) => {
        half!("vext.8", $a, $b, # $n)
    };
}
/// Eight halves of sixteen bytes: those from the first eight places on.
#[inline(always)]
fn steps(a: Half, b: Half) -> [Half; 8] {
    // SAFETY: as above.
    unsafe {
        [
            a,
            from_on!(a, b, 1),
            from_on!(a, b, 2),
            from_on!(a, b, 3),
            from_on!(a, b, 4),
            from_on!(a, b, 5),
            from_on!(a, b, 6),
            from_on!(a, b, 7),
        ]
    }
}
/// Sums of eight halves, each times its weight, divided by 128 and rounded, as bytes with a sign.
#[inline(always)]
fn tapped_eight(v: [Half; 8], by: Taps) -> Half {
    let out: Half;
    // SAFETY: as above.
    unsafe {
        asm!(
            "vmull.s8 q0, {a}, {ka}",
            "vmlal.s8 q0, {b}, {kb}",
            "vmlal.s8 q0, {c}, {kc}",
            "vmlal.s8 q0, {d}, {kd}",
            "vmlal.s8 q0, {e}, {ke}",
            "vmlal.s8 q0, {f}, {kf}",
            "vmlal.s8 q0, {g}, {kg}",
            "vmlal.s8 q0, {h}, {kh}",
            "vqrshrn.s16 d0, q0, #7",
            a = in(dreg) v[0], b = in(dreg) v[1], c = in(dreg) v[2], d = in(dreg) v[3],
            e = in(dreg) v[4], f = in(dreg) v[5], g = in(dreg) v[6], h = in(dreg) v[7],
            ka = in(dreg) by[0], kb = in(dreg) by[1], kc = in(dreg) by[2], kd = in(dreg) by[3],
            ke = in(dreg) by[4], kf = in(dreg) by[5], kg = in(dreg) by[6], kh = in(dreg) by[7],
            out("d0") out, out("d1") _,
            options(pure, nomem, nostack, preserves_flags),
        );
    }
    out
}
#[inline(always)]
pub(super) fn slide<const N: i32>(a: I16x8, b: I16x8) -> I16x8 {
    // SAFETY: as above.
    unsafe {
        match N {
            1 => [
                half!("vext.16", a[1], b[0], #3),
                half!("vext.16", b[0], b[1], #3),
            ],
            2 => [
                half!("vext.16", a[1], b[0], #2),
                half!("vext.16", b[0], b[1], #2),
            ],
            3 => [
                half!("vext.16", a[1], b[0], #1),
                half!("vext.16", b[0], b[1], #1),
            ],
            4 => [a[1], b[0]],
            5 => [
                half!("vext.16", a[0], a[1], #3),
                half!("vext.16", a[1], b[0], #3),
            ],
            6 => [
                half!("vext.16", a[0], a[1], #2),
                half!("vext.16", a[1], b[0], #2),
            ],
            _ => [
                half!("vext.16", a[0], a[1], #1),
                half!("vext.16", a[1], b[0], #1),
            ],
        }
    }
}
#[inline(always)]
pub(super) fn narrow_down<const N: i32>(a: I32x4, b: I32x4) -> I16x8 {
    // (The upper halves of all, and what is left to go.)
    // SAFETY: as above.
    let v = unsafe {
        [
            narrowed!("vshrn.i32", a, #16),
            narrowed!("vshrn.i32", b, #16),
        ]
    };
    match N {
        16 => v,
        _ => down_by(v, N as u32 - 16),
    }
}

instructions! {
    tap(by: i8) -> Tap = bytes_of(by as u8);
    rounded_by<const N>(v: I16x8) -> I16x8 = whole!("vrshr.s16", v, # N);
    // (It gives those of twice the product.)
    upper<const BY>(v: I16x8) -> I16x8 = match BY % 2 {
        0 => whole!("vqdmulh.s16", v, [numbers_of((BY / 2) as i16); 2]),
        _ => whole!("vshr.s16", whole!("vqdmulh.s16", v, [numbers_of(BY as i16); 2]), #1),
    };
    own_sums(line: &[u8; 16], by: [&[i8; 8]; 8]) -> I16x8 = {
        let v = weighed(*line);
        let places = steps(v[0], v[1]);
        macro_rules! one {
            ($i:literal) => {
                widened!("vmull.s8", places[$i], transmute::<[i8; 8], Half>(*by[$i]))
            };
        }
        let (a, b) = (by_twos(one!(0), one!(1)), by_twos(one!(2), one!(3)));
        let (c, d) = (by_twos(one!(4), one!(5)), by_twos(one!(6), one!(7)));
        by_twos(by_twos(a, b), by_twos(c, d))
    };
    own_sums_16(line: &[i16; 16], by: [&[i8; 8]; 8]) -> [I32x4; 2] = {
        let [a, b, c, d] = transmute::<[i16; 16], [Half; 4]>(*line);
        macro_rules! one {
            ($i:literal, $x:expr, $y:expr) => {{
                let by = widened!("vmovl.s8", transmute::<[i8; 8], Half>(*by[$i]));
                gathered!("vmlal.s16", widened!("vmull.s16", $x, by[0]), $y, by[1])
            }};
        }
        macro_rules! on {
            ($a:expr, $b:expr, $n:literal) => { half!("vext.16", $a, $b, # $n) };
        }
        let (ab1, bc1, cd1) = (on!(a, b, 1), on!(b, c, 1), on!(c, d, 1));
        let (ab2, bc2, cd2) = (on!(a, b, 2), on!(b, c, 2), on!(c, d, 2));
        let (ab3, bc3, cd3) = (on!(a, b, 3), on!(b, c, 3), on!(c, d, 3));
        let two = by_twos_32(one!(0, a, b), one!(1, ab1, bc1));
        let four = by_twos_32(one!(2, ab2, bc2), one!(3, ab3, bc3));
        let six = by_twos_32(one!(4, b, c), one!(5, bc1, cd1));
        let eight = by_twos_32(one!(6, bc2, cd2), one!(7, bc3, cd3));
        [by_twos_32(two, four), by_twos_32(six, eight)]
    };
    own_sums_down(rows: [I16x8; 8], by: [&[i8; 8]; 8]) -> [I32x4; 2] = {
        // The weights turned: those of all places for each line.
        let of = |i: usize| transmute::<[i8; 8], Half>(*by[i]);
        let ([a, b], [c, d]) = (mixed!("vtrn.8", of(0), of(1)), mixed!("vtrn.8", of(2), of(3)));
        let ([e, f], [g, h]) = (mixed!("vtrn.8", of(4), of(5)), mixed!("vtrn.8", of(6), of(7)));
        let ([a, c], [b, d]) = (mixed!("vtrn.16", a, c), mixed!("vtrn.16", b, d));
        let ([e, g], [f, h]) = (mixed!("vtrn.16", e, g), mixed!("vtrn.16", f, h));
        let ([a, e], [b, f]) = (mixed!("vtrn.32", a, e), mixed!("vtrn.32", b, f));
        let ([c, g], [d, h]) = (mixed!("vtrn.32", c, g), mixed!("vtrn.32", d, h));
        let by = [a, b, c, d, e, f, g, h];
        let first = widened!("vmovl.s8", by[0]);
        let mut low = widened!("vmull.s16", rows[0][0], first[0]);
        let mut high = widened!("vmull.s16", rows[0][1], first[1]);
        for i in 1..8 {
            let by = widened!("vmovl.s8", by[i]);
            low = gathered!("vmlal.s16", low, rows[i][0], by[0]);
            high = gathered!("vmlal.s16", high, rows[i][1], by[1]);
        }
        [low, high]
    };
    parts_of_range(odds: &[u16; 8], range: u16, value: u16, least: &[u16; 8]) -> ([u16; 8], I16x8) = {
        let odds = whole!("vshr.u16", transmute::<[u16; 8], Whole>(*odds), #6);
        let range = numbers_of((range >> 8) as i16);
        let parts = [
            narrowed!("vshrn.i32", widened!("vmull.u16", odds[0], range), #1),
            narrowed!("vshrn.i32", widened!("vmull.u16", odds[1], range), #1),
        ];
        let parts = add(parts, transmute::<[u16; 8], Whole>(*least));
        let above = whole!("vcgt.u16", parts, all(value as i16));
        (transmute::<Whole, [u16; 8]>(parts), above)
    };
    first_chosen(which: I16x8) -> usize =
        narrowed!("vmovn.i16", which).to_bits().trailing_ones() as usize / 8;
    followed(odds: &[u16; 8], which: I16x8, rate: u32) -> [u16; 8] = {
        // (How far each is from where it goes: that is what grows less.)
        let to = and(which, all(i16::MIN));
        let far = whole!("vabd.u16", transmute::<[u16; 8], Whole>(*odds), to);
        let far = sub(far, whole!("vshl.u16", far, all(-(rate as i16))));
        transmute::<Whole, [u16; 8]>(whole!("vabd.u16", far, to))
    };
    four_followed(odds: &[u16; 4], up: usize, rate: u32) -> [u16; 4] = {
        const TO: [[u16; 4]; 4] = [
            [0; 4],
            [1 << 15, 0, 0, 0],
            [1 << 15, 1 << 15, 0, 0],
            [1 << 15, 1 << 15, 1 << 15, 0],
        ];
        let to = transmute::<[u16; 4], Half>(TO[up & 3]);
        let far = half!("vabd.u16", transmute::<[u16; 4], Half>(*odds), to);
        let far = half!("vsub.i16", far, half!("vshl.u16", far, numbers_of(-(rate as i16))));
        transmute::<Half, [u16; 4]>(half!("vabd.u16", far, to))
    };
    moved_up(both: [I16x8; 2]) -> [u8; 16] = transmute::<Whole, [u8; 16]>([
        around(narrowed!("vqmovn.s16", both[0])),
        around(narrowed!("vqmovn.s16", both[1])),
    ]);
    settled_by<const N>(sums: [I16x8; 2]) -> [u8; 16] = transmute::<Whole, [u8; 16]>([
        around(narrowed!("vqrshrn.s16", sums[0], # N)),
        around(narrowed!("vqrshrn.s16", sums[1], # N)),
    ]);
    means(a: [u8; 8], b: [u8; 8]) -> [u8; 8] = {
        let [a, b] = transmute::<[[u8; 8]; 2], Whole>([a, b]);
        Half::to_ne_bytes(half!("vrhadd.u8", a, b))
    };
    all_8(v: u8) -> U8x16 = [bytes_of(v); 2];
    halves_8(v: [&[u8; 8]; 2]) -> U8x16 =
        [Half::from_ne_bytes(*v[0]), Half::from_ne_bytes(*v[1])];
    of_8(v: [u8; 16]) -> U8x16 = transmute::<[u8; 16], Whole>(v);
    get_8(v: U8x16) -> [u8; 16] = transmute::<Whole, [u8; 16]>(v);
    of_words(v: [u32; 4]) -> U8x16 = transmute::<[u32; 4], Whole>(v);
    words(v: U8x16) -> [u32; 4] = transmute::<Whole, [u32; 4]>(v);
    twos(v: U8x16) -> [u16; 8] = transmute::<Whole, [u16; 8]>(v);
    wide(v: U8x16) -> [I16x8; 2] = [widened!("vmovl.u8", v[0]), widened!("vmovl.u8", v[1])];
    wide_sums(a: U8x16, b: U8x16) -> [I16x8; 2] =
        [widened!("vaddl.u8", a[0], b[0]), widened!("vaddl.u8", a[1], b[1])];
    apart(a: U8x16, b: U8x16) -> U8x16 = whole!("vabd.u8", a, b);
    max_8(a: U8x16, b: U8x16) -> U8x16 = whole!("vmax.u8", a, b);
    min_8(a: U8x16, b: U8x16) -> U8x16 = whole!("vmin.u8", a, b);
    above_8(a: U8x16, b: U8x16) -> U8x16 = whole!("vqsub.u8", a, b);
    unlike_8(a: U8x16, b: U8x16) -> U8x16 = whole!("veor", a, b);
    down_by_8(v: U8x16, by: u32) -> U8x16 = whole!("vshl.u8", v, all_8((by as u8).wrapping_neg()));
    add_most_8(a: U8x16, b: U8x16) -> U8x16 = whole!("vqadd.u8", a, b);
    up_to(a: U8x16, b: U8x16) -> U8x16 = whole!("vcge.u8", b, a);
    and_8(a: U8x16, b: U8x16) -> U8x16 = whole!("vand", a, b);
    and_not(a: U8x16, b: U8x16) -> U8x16 = whole!("vbic", a, b);
    mix_low_8(a: U8x16, b: U8x16) -> U8x16 = mixed!("vzip.8", a[0], b[0]);
    mix_high_8(a: U8x16, b: U8x16) -> U8x16 = mixed!("vzip.8", a[1], b[1]);
    evens(a: U8x16, b: U8x16) -> U8x16 =
        [mixed!("vuzp.8", a[0], a[1])[0], mixed!("vuzp.8", b[0], b[1])[0]];
    odds(a: U8x16, b: U8x16) -> U8x16 =
        [mixed!("vuzp.8", a[0], a[1])[1], mixed!("vuzp.8", b[0], b[1])[1]];
    add_signed(a: U8x16, b: U8x16) -> U8x16 = whole!("vqadd.s8", a, b);
    sub_signed(a: U8x16, b: U8x16) -> U8x16 = whole!("vqsub.s8", a, b);
    add_8(a: U8x16, b: U8x16) -> U8x16 = whole!("vadd.i8", a, b);
    sub_8(a: U8x16, b: U8x16) -> U8x16 = whole!("vsub.i8", a, b);
    half_sum(a: U8x16, b: U8x16) -> U8x16 = whole!("vhadd.s8", a, b);
    mean_8(a: U8x16, b: U8x16) -> U8x16 = whole!("vrhadd.u8", a, b);
    mean_down_8(a: U8x16, b: U8x16) -> U8x16 = whole!("vhadd.u8", a, b);
    around_half(v: U8x16) -> U8x16 = [around(v[0]), around(v[1])];
    half_8(v: U8x16) -> U8x16 = whole!("vshr.u8", v, #1);
    down_signed<const N>(v: U8x16) -> U8x16 = whole!("vshr.s8", v, # N);
    any_8(v: U8x16) -> bool = bits(v) != 0;
    choose_8(which: U8x16, a: U8x16, b: U8x16) -> U8x16 = choose(which, a, b);
    all(v: i16) -> I16x8 = [numbers_of(v); 2];
    of(v: [i16; 8]) -> I16x8 = transmute::<[i16; 8], Whole>(v);
    get(v: I16x8) -> [i16; 8] = transmute::<Whole, [i16; 8]>(v);
    of_bytes(v: [u8; 8]) -> I16x8 = widened!("vmovl.u8", Half::from_ne_bytes(v));
    bytes(v: I16x8) -> [u8; 8] = Half::to_ne_bytes(narrowed!("vqmovun.s16", v));
    add(a: I16x8, b: I16x8) -> I16x8 = whole!("vadd.i16", a, b);
    sub(a: I16x8, b: I16x8) -> I16x8 = whole!("vsub.i16", a, b);
    add_most(a: I16x8, b: I16x8) -> I16x8 = whole!("vqadd.s16", a, b);
    sub_most(a: I16x8, b: I16x8) -> I16x8 = whole!("vqsub.s16", a, b);
    mul(a: I16x8, b: I16x8) -> I16x8 = whole!("vmul.i16", a, b);
    min(a: I16x8, b: I16x8) -> I16x8 = whole!("vmin.s16", a, b);
    max(a: I16x8, b: I16x8) -> I16x8 = whole!("vmax.s16", a, b);
    mean(a: I16x8, b: I16x8) -> I16x8 = whole!("vrhadd.s16", a, b);
    above(a: I16x8, b: I16x8) -> I16x8 = whole!("vqsub.u16", a, b);
    away(a: I16x8, b: I16x8) -> I16x8 = whole!("vabd.s16", a, b);
    not_above(a: I16x8, b: I16x8) -> I16x8 = whole!("vcge.s16", b, a);
    less(a: I16x8, b: I16x8) -> I16x8 = whole!("vcgt.s16", b, a);
    and(a: I16x8, b: I16x8) -> I16x8 = whole!("vand", a, b);
    abs(v: I16x8) -> I16x8 = whole!("vabs.s16", v);
    up<const N>(v: I16x8) -> I16x8 = whole!("vshl.i16", v, # N);
    down<const N>(v: I16x8) -> I16x8 = whole!("vshr.s16", v, # N);
    down_by(v: I16x8, by: u32) -> I16x8 = whole!("vshl.s16", v, all(-(by as i16)));
    down_unsigned<const N>(v: I16x8) -> I16x8 = whole!("vshr.u16", v, # N);
    choose(which: I16x8, a: I16x8, b: I16x8) -> I16x8 =
        [chosen(which[0], a[0], b[0]), chosen(which[1], a[1], b[1])];
    mix_low(a: I16x8, b: I16x8) -> I16x8 = mixed!("vzip.16", a[0], b[0]);
    mix_high(a: I16x8, b: I16x8) -> I16x8 = mixed!("vzip.16", a[1], b[1]);
    mix_low_2(a: I16x8, b: I16x8) -> I16x8 = mixed!("vtrn.32", a[0], b[0]);
    mix_high_2(a: I16x8, b: I16x8) -> I16x8 = mixed!("vtrn.32", a[1], b[1]);
    mix_low_4(a: I16x8, b: I16x8) -> I16x8 = [a[0], b[0]];
    mix_high_4(a: I16x8, b: I16x8) -> I16x8 = [a[1], b[1]];
    first_of_four(v: I16x8) -> I16x8 = [first(v[0]), first(v[1])];
    turned_in_four(v: I16x8) -> I16x8 = whole!("vrev64.16", v);
    any(v: I16x8) -> bool = bits(v) != 0;
    pair(by: [i16; 2]) -> Pair = [numbers_of(by[0]), numbers_of(by[1])];
    times(by: u8) -> Times = bytes_of(by);
    products(a: I16x8, b: I16x8, by: Pair) -> [I32x4; 2] = [
        gathered!("vmlal.s16", widened!("vmull.s16", a[0], by[0]), b[0], by[1]),
        gathered!("vmlal.s16", widened!("vmull.s16", a[1], by[0]), b[1], by[1]),
    ];
    each_by(a: I16x8, by: I16x8, b: I16x8, rest: I16x8) -> [I32x4; 2] = [
        gathered!("vmlal.s16", widened!("vmull.s16", a[0], by[0]), b[0], rest[0]),
        gathered!("vmlal.s16", widened!("vmull.s16", a[1], by[1]), b[1], rest[1]),
    ];
    more_products(a: I16x8, b: I16x8, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] = [
        gathered!("vmlal.s16", gathered!("vmlal.s16", sums[0], a[0], by[0]), b[0], by[1]),
        gathered!("vmlal.s16", gathered!("vmlal.s16", sums[1], a[1], by[0]), b[1], by[1]),
    ];
    weighed_16(a: I16x8, b: I16x8, by: Pair) -> [I32x4; 2] = products(a, b, by);
    more_weighed_16(a: I16x8, b: I16x8, by: Pair, sums: [I32x4; 2]) -> [I32x4; 2] =
        more_products(a, b, by, sums);
    few_weighed(a: I16x8, b: I16x8, by: Pair) -> I32x4 =
        gathered!("vmlal.s16", widened!("vmull.s16", a[0], by[0]), b[0], by[1]);
    more_few_weighed(a: I16x8, b: I16x8, by: Pair, sum: I32x4) -> I32x4 =
        gathered!("vmlal.s16", gathered!("vmlal.s16", sum, a[0], by[0]), b[0], by[1]);
    add_bytes(sum: I16x8, v: [u8; 8], by: Times) -> I16x8 =
        gathered!("vmlal.u8", sum, Half::from_ne_bytes(v), by);
    sub_bytes(sum: I16x8, v: [u8; 8], by: Times) -> I16x8 =
        gathered!("vmlsl.u8", sum, Half::from_ne_bytes(v), by);
    add_bytes_twice(sums: [I16x8; 2], v: [u8; 16], by: Times) -> [I16x8; 2] = {
        let v = of_8(v);
        [gathered!("vmlal.u8", sums[0], v[0], by), gathered!("vmlal.u8", sums[1], v[1], by)]
    };
    sub_bytes_twice(sums: [I16x8; 2], v: [u8; 16], by: Times) -> [I16x8; 2] = {
        let v = of_8(v);
        [gathered!("vmlsl.u8", sums[0], v[0], by), gathered!("vmlsl.u8", sums[1], v[1], by)]
    };
    rounded_bytes<const N>(v: I16x8) -> [u8; 8] =
        Half::to_ne_bytes(narrowed!("vqrshrun.s16", v, # N));
    both_rounded<const N>(both: [I16x8; 2]) -> [u8; 16] = transmute::<Whole, [u8; 16]>([
        narrowed!("vqrshrun.s16", both[0], # N),
        narrowed!("vqrshrun.s16", both[1], # N),
    ]);
    rounded(v: I16x8, by: u32) -> I16x8 = whole!("vrshl.s16", v, all(-(by as i16)));
    rounded_up(v: I16x8, by: u32) -> I16x8 = rounded(v, by);
    moved_bytes(v: [u8; 16], others: [[u8; 16]; 2], by: [i8; 4]) -> [u8; 16] = {
        let [v, a, b] = [of_8(v), of_8(others[0]), of_8(others[1])];
        // (All ones is one less than nothing.)
        let sign = |other: U8x16| sub_8(whole!("vcgt.u8", other, v), whole!("vcgt.u8", v, other));
        let place = add_8(add_8(sign(a), sign(b)), all_8(2));
        let [low, lower, higher, high] = by;
        let table = transmute::<[i8; 8], Half>([low, lower, 0, higher, high, 0, 0, 0]);
        let more = [looked_up(table, place[0]), looked_up(table, place[1])];
        get_8(around_half(add_signed(around_half(v), more)))
    };
    by_place(v: I16x8, others: [I16x8; 2], by: [i16; 4]) -> I16x8 = {
        let sign = |other: I16x8| sub(less(v, other), less(other, v));
        let place = add(sign(others[0]), sign(others[1]));
        // The bytes of the number in that place of the table.
        let bytes = add(all(0x0504), mul(place, all(0x0202)));
        let [low, lower, higher, high] = by;
        let table = of([low, lower, 0, higher, high, 0, 0, 0]);
        [looked_up_in_whole(table, bytes[0]), looked_up_in_whole(table, bytes[1])]
    };
    all_32(v: i32) -> I32x4 = [words_of(v as u32); 2];
    of_32(v: [i32; 4]) -> I32x4 = transmute::<[i32; 4], Whole>(v);
    get_32(v: I32x4) -> [i32; 4] = transmute::<Whole, [i32; 4]>(v);
    sums_32(v: [I32x4; 4]) -> I32x4 = by_twos_32(by_twos_32(v[0], v[1]), by_twos_32(v[2], v[3]));
    turned_32(v: [I32x4; 4]) -> [I32x4; 4] = {
        let [a, b, c, d] = v;
        let (ab, cd) = (mixed!("vtrn.32", a[0], b[0]), mixed!("vtrn.32", c[0], d[0]));
        let (ab2, cd2) = (mixed!("vtrn.32", a[1], b[1]), mixed!("vtrn.32", c[1], d[1]));
        [[ab[0], cd[0]], [ab[1], cd[1]], [ab2[0], cd2[0]], [ab2[1], cd2[1]]]
    };
    add_32(a: I32x4, b: I32x4) -> I32x4 = whole!("vadd.i32", a, b);
    sub_32(a: I32x4, b: I32x4) -> I32x4 = whole!("vsub.i32", a, b);
    down_32(v: I32x4, by: u32) -> I32x4 = whole!("vshl.s32", v, all_32(-(by as i32)));
    narrow(a: I32x4, b: I32x4) -> I16x8 =
        [narrowed!("vqmovn.s32", a), narrowed!("vqmovn.s32", b)];
    few_within<const N>(a: I32x4, top: I16x8) -> I16x8 =
        [half!("vmin.u16", narrowed!("vqrshrun.s32", a, # N), top[0]), 0.];
    narrow_within<const N>(a: I32x4, b: I32x4, top: I16x8) -> I16x8 = {
        let v = [narrowed!("vqrshrun.s32", a, # N), narrowed!("vqrshrun.s32", b, # N)];
        whole!("vmin.u16", v, top)
    };
    narrow_rounded<const N>(a: I32x4, b: I32x4) -> I16x8 =
        [narrowed!("vqrshrn.s32", a, # N), narrowed!("vqrshrn.s32", b, # N)];
    taps(by: &[i16; 8]) -> Taps = {
        let [a, b, c, d, e, f, g, h] = *by;
        let of = |by: i16| bytes_of(by as u8);
        [of(a), of(b), of(c), of(d), of(e), of(f), of(g), of(h)]
    };
    // Bytes less 128 are signed ones, and so 16 bits hold their sums: that is 128 less, too.
    weighed(v: [u8; 16]) -> Weighed = around_half(of_8(v));
    tapped(v: [Weighed; 8], by: Taps) -> [u8; 16] = {
        let [a, b, c, d, e, f, g, h] = v;
        let low = tapped_eight([a[0], b[0], c[0], d[0], e[0], f[0], g[0], h[0]], by);
        let high = tapped_eight([a[1], b[1], c[1], d[1], e[1], f[1], g[1], h[1]], by);
        get_8(around_half([low, high]))
    };
    tapped_half(v: [Weighed; 8], by: Taps) -> [u8; 8] = {
        let [a, b, c, d, e, f, g, h] = v;
        let low = tapped_eight([a[0], b[0], c[0], d[0], e[0], f[0], g[0], h[0]], by);
        Half::to_ne_bytes(around(low))
    };
    places(v: &[u8; 24]) -> [Weighed; 8] = {
        let [a, b, c] = transmute::<[u8; 24], [Half; 3]>(*v);
        let [a, b, c] = [around(a), around(b), around(c)];
        let ([a0, a1, a2, a3, a4, a5, a6, a7], [b0, b1, b2, b3, b4, b5, b6, b7]) =
            (steps(a, b), steps(b, c));
        [[a0, b0], [a1, b1], [a2, b2], [a3, b3], [a4, b4], [a5, b5], [a6, b6], [a7, b7]]
    };
    places_half(v: &[u8; 16]) -> [Weighed; 8] = {
        let [a, b] = weighed(*v);
        let ([a0, a1, a2, a3, a4, a5, a6, a7], [b0, b1, b2, b3, b4, b5, b6, b7]) =
            (steps(a, b), steps(b, a));
        [[a0, b0], [a1, b1], [a2, b2], [a3, b3], [a4, b4], [a5, b5], [a6, b6], [a7, b7]]
    };
    tapped_along(v: &[u8; 24], by: Taps) -> [u8; 16] = tapped(places(v), by);
    tapped_along_half(v: &[u8; 16], by: Taps) -> [u8; 8] = tapped_half(places_half(v), by);
}
