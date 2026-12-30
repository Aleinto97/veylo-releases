//! Light and two colours made red, green and blue, and lines made twice as wide.

use crate::swdec::lanes::{threes_of, I16x8, I32x4, Pair, U8x16};

/// Which light and colours they are: both BT.601.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Kind {
    /// JPEG's (JFIF 1.02): light from 0 to 255.
    Whole,
    /// WebP's: light from 16 to 235.
    Video,
}
/// Eight points: red, green and blue.
#[inline(always)]
fn eight(kind: Kind, y: &[u8; 8], u: &[u8; 8], v: &[u8; 8]) -> [[u8; 8]; 3] {
    let half = I16x8::all(128);
    let (y, u) = (I16x8::of_bytes(*y), I16x8::of_bytes(*u).sub(half));
    let v = I16x8::of_bytes(*v).sub(half);
    // (All in parts of 2^14.)
    if kind == Kind::Whole {
        let one = |by: [i16; 2]| {
            let [low, high] = u.products(v, Pair::of(by));
            y.add(low.narrow_rounded::<14>(high)).bytes()
        };
        return [one([0, 22_970]), one([-5_638, -11_700]), one([29_032, 0])];
    }
    const LIGHT: i16 = 19_077;
    let y = y.sub(I16x8::all(16));
    let one = |[low, high]: [I32x4; 2]| low.narrow_rounded::<14>(high).bytes();
    let green = y.products(u, Pair::of([LIGHT, -6_419]));
    let green = v.more_products(v, Pair::of([-13_320, 0]), green);
    // (Twice the half of 33,050, which is too large.)
    let blue = y.products(u.add(u), Pair::of([LIGHT, 16_525]));
    [
        one(y.products(v, Pair::of([LIGHT, 26_149]))),
        one(green),
        one(blue),
    ]
}
#[inline(always)]
fn sixteen(kind: Kind, [y, u, v]: [&[u8; 16]; 3]) -> [u8; 48] {
    let halves = |line: &'_ [u8; 16]| {
        let (low, high) = line.split_at(8);
        let half = |of: &[u8]| *of.first_chunk::<8>().expect("eight");
        (half(low), half(high))
    };
    let (y, u, v) = (halves(y), halves(u), halves(v));
    let [red, green, blue] = eight(kind, &y.0, &u.0, &v.0);
    let [red_, green_, blue_] = eight(kind, &y.1, &u.1, &v.1);
    let one = |low, high| U8x16::halves([low, high]);
    threes_of([one(&red, &red_), one(&green, &green_), one(&blue, &blue_)])
}
/// Three bytes to each point.
pub(super) fn to_rgb(kind: Kind, parts: [&[u8]; 3], out: &mut [u8]) {
    let (many, rest) = out.as_chunks_mut::<48>();
    let [(ys, y), (us, u), (vs, v)] = parts.map(|line| line.as_chunks::<16>());
    for (((out, y), u), v) in many.iter_mut().zip(ys).zip(us).zip(vs) {
        *out = sixteen(kind, [y, u, v]);
    }
    let last = [y, u, v].map(|rest| {
        let mut last = [0; 16];
        let many = rest.len().min(16);
        last[..many].copy_from_slice(&rest[..many]);
        last
    });
    rest.copy_from_slice(&sixteen(kind, last.each_ref())[..rest.len()]);
}

/// Two samples for each, of it and of the one beside it, in parts of `2^BITS`.
#[inline(always)]
pub(super) fn widen<const BITS: u32>(from: &[u16], more: [u16; 2], out: &mut [u8]) {
    let one = |near: u16, far: u16, more: u16| ((3 * near + far + more) >> BITS) as u8;
    let last = from.len() - 1;
    out[0] = one(from[0], from[0], more[0]);
    let middle = out[1..].as_chunks_mut::<2>().0;
    for (out, pair) in middle.iter_mut().zip(from.windows(2)) {
        *out = [
            one(pair[0], pair[1], more[1]),
            one(pair[1], pair[0], more[0]),
        ];
    }
    out[2 * last + 1] = one(from[last], from[last], more[1]);
}
