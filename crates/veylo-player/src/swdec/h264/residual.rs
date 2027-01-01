//! What a macroblock adds to its prediction: coefficients, and the samples they stand for (8.5).

use super::super::bands::Sample;
use super::super::kit::widest;
use super::super::lanes::{for_each_of, turned, I16x8, I32x4};
use super::super::rows::RowsMut;
use super::tables::{NORM_ADJUST_4X4, NORM_ADJUST_8X8};
use crate::bitstream::h264::Pps;

/// What the coefficients are multiplied by, by quantiser and place: weight and step. (Like the blocks themselves,
/// where they go through a transform, column by column.)
pub(super) struct Factors {
    /// Of intra luma and the two of chroma, then of inter ones.
    pub of4: [[[i32; 16]; 6]; 6],
    /// Of intra luma, and of inter; then of the two of chroma, where these are made like luma.
    pub of8: [[[i32; 64]; 6]; 6],
}
impl Factors {
    pub fn new(pps: &Pps) -> Self {
        let mut f = Self {
            of4: [[[0; 16]; 6]; 6],
            of8: [[[0; 64]; 6]; 6],
        };
        for (list, of4) in f.of4.iter_mut().enumerate() {
            let weights = pps.scaling_lists.raster_4x4(list);
            for (m, of4) in of4.iter_mut().enumerate() {
                for (i, v) in of4.iter_mut().enumerate() {
                    let (x, y) = (i / 4, i % 4);
                    let class = match (y % 2, x % 2) {
                        (0, 0) => 0,
                        (1, 1) => 1,
                        _ => 2,
                    };
                    *v = i32::from(weights[y * 4 + x]) * i32::from(NORM_ADJUST_4X4[m][class]);
                }
            }
        }
        for (list, of8) in f.of8.iter_mut().enumerate() {
            let weights = pps.scaling_lists.raster_8x8(list);
            for (m, of8) in of8.iter_mut().enumerate() {
                for (i, v) in of8.iter_mut().enumerate() {
                    let (x, y) = (i / 8, i % 8);
                    let class = match (y % 4, x % 4) {
                        (0, 0) => 0,
                        (1 | 3, 1 | 3) => 1,
                        (2, 2) => 2,
                        (0, 1 | 3) | (1 | 3, 0) => 3,
                        (0, 2) | (2, 0) => 4,
                        _ => 5,
                    };
                    *v = i32::from(weights[y * 8 + x]) * i32::from(NORM_ADJUST_8X8[m][class]);
                }
            }
        }
        f
    }
}

/// A coefficient, or what becomes of it on its way to a sample.
pub(super) trait Number: Copy + Default + PartialEq {
    fn of(v: i32) -> Self;
    fn get(self) -> i32;
}
/// (16 bits hold what any stream that is right has for samples of 8.)
impl Number for i16 {
    #[inline(always)]
    fn of(v: i32) -> Self {
        v as Self
    }
    #[inline(always)]
    fn get(self) -> i32 {
        self.into()
    }
}
impl Number for i32 {
    /// (No stream that is right has more than 22 bits here: with that, no sum of them overflows.)
    #[inline(always)]
    fn of(v: i32) -> Self {
        const MOST: i32 = 1 << 22;
        v.clamp(-MOST, MOST)
    }
    #[inline(always)]
    fn get(self) -> i32 {
        self
    }
}

/// `v` times `by` and `2^(up - all)`, rounded: the quantiser is taken away.
#[inline(always)]
pub(super) fn scale<N: Number>(v: i32, by: i32, up: i32, all: i32) -> N {
    let v = v.wrapping_mul(by.wrapping_shl(up as u32));
    N::of(v.wrapping_add(1 << all >> 1) >> all)
}

/// The sixteen averages of a whole macroblock (8.5.10).
pub(super) fn hadamard(c: &mut [i32; 16]) {
    let turn = |a: i32, b: i32, c: i32, d: i32| {
        let (e, f, g, h) = (a + b, a - b, c + d, c - d);
        [e + g, e - g, f - h, f + h]
    };
    for r in 0..4 {
        let row = turn(c[r * 4], c[r * 4 + 1], c[r * 4 + 2], c[r * 4 + 3]);
        c[r * 4..r * 4 + 4].copy_from_slice(&row);
    }
    for x in 0..4 {
        let column = turn(c[x], c[4 + x], c[8 + x], c[12 + x]);
        for (r, v) in column.into_iter().enumerate() {
            c[r * 4 + x] = v;
        }
    }
}

/// Samples, and the numbers that become them.
pub(super) trait Transformed: Sample {
    type Number: Number;
    /// Adds what the coefficients of a block stand for (8.5.12.2 and 8.5.13). They stand column by column.
    fn add_4x4(out: &mut [Self], stride: usize, c: &[Self::Number; 16], top: i32);
    fn add_8x8(out: &mut [Self], stride: usize, c: &[Self::Number; 64], top: i32);
    /// The same for `N` x `N` samples where only the average is there.
    fn add_average<const N: usize>(out: &mut [Self], stride: usize, v: i32, top: i32);
}
/// Numbers beside each other that go through a transform together.
trait Beside: Copy {
    fn add(self, other: Self) -> Self;
    fn sub(self, other: Self) -> Self;
    /// Divided by `2^BY`, rounded down.
    fn down<const BY: i32>(self) -> Self;
}
impl Beside for I16x8 {
    #[inline(always)]
    fn add(self, other: Self) -> Self {
        self.add(other)
    }
    #[inline(always)]
    fn sub(self, other: Self) -> Self {
        self.sub(other)
    }
    #[inline(always)]
    fn down<const BY: i32>(self) -> Self {
        self.down::<BY>()
    }
}
/// `N` times four numbers of 32 bits.
#[derive(Clone, Copy)]
struct Wide<const N: usize>([I32x4; N]);
impl<const N: usize> Beside for Wide<N> {
    #[inline(always)]
    fn add(mut self, other: Self) -> Self {
        for (v, other) in self.0.iter_mut().zip(other.0) {
            *v = v.add(other);
        }
        self
    }
    #[inline(always)]
    fn sub(mut self, other: Self) -> Self {
        for (v, other) in self.0.iter_mut().zip(other.0) {
            *v = v.sub(other);
        }
        self
    }
    #[inline(always)]
    fn down<const BY: i32>(mut self) -> Self {
        for v in &mut self.0 {
            *v = v.down(BY as u32);
        }
        self
    }
}
/// [`eight`] of eight places. (One half after the other where there are registers for no more.)
#[inline(always)]
fn eight_wide(c: [Wide<2>; 8]) -> [Wide<2>; 8] {
    if !cfg!(target_arch = "arm") {
        return eight(c);
    }
    let low = eight(for_each_of!(8, Wide([c[0].0[0]]), |i| Wide([c[i].0[0]])));
    let high = eight(for_each_of!(8, Wide([c[0].0[0]]), |i| Wide([c[i].0[1]])));
    for_each_of!(8, c[0], |i| Wide([low[i].0[0], high[i].0[0]]))
}
/// Rows for columns.
#[inline(always)]
fn across_4(c: [Wide<1>; 4]) -> [Wide<1>; 4] {
    let [a, b, c, d] = I32x4::turned([c[0].0[0], c[1].0[0], c[2].0[0], c[3].0[0]]);
    [Wide([a]), Wide([b]), Wide([c]), Wide([d])]
}
#[inline(always)]
fn across_8(c: [Wide<2>; 8]) -> [Wide<2>; 8] {
    let square = |x: usize, h: usize| {
        I32x4::turned([c[x].0[h], c[x + 1].0[h], c[x + 2].0[h], c[x + 3].0[h]])
    };
    let (a, b, c, d) = (square(0, 0), square(4, 0), square(0, 1), square(4, 1));
    [
        Wide([a[0], b[0]]),
        Wide([a[1], b[1]]),
        Wide([a[2], b[2]]),
        Wide([a[3], b[3]]),
        Wide([c[0], d[0]]),
        Wide([c[1], d[1]]),
        Wide([c[2], d[2]]),
        Wide([c[3], d[3]]),
    ]
}
#[inline(always)]
fn four<T: Beside>([a, b, c, d]: [T; 4]) -> [T; 4] {
    let (e, f) = (a.add(c), a.sub(c));
    let (g, h) = (b.down::<1>().sub(d), b.add(d.down::<1>()));
    [e.add(h), f.add(g), f.sub(g), e.sub(h)]
}
#[inline(always)]
fn eight<T: Beside>(d: [T; 8]) -> [T; 8] {
    let (a, b) = (d[0].add(d[4]), d[0].sub(d[4]));
    let (e, f) = (d[2].down::<1>().sub(d[6]), d[2].add(d[6].down::<1>()));
    let even = [a.add(f), b.add(e), b.sub(e), a.sub(f)];
    let p = d[5].sub(d[3]).sub(d[7]).sub(d[7].down::<1>());
    let q = d[1].add(d[7]).sub(d[3]).sub(d[3].down::<1>());
    let r = d[7].sub(d[1]).add(d[5]).add(d[5].down::<1>());
    let s = d[3].add(d[5]).add(d[1]).add(d[1].down::<1>());
    let odd = [
        s.sub(p.down::<2>()),
        q.down::<2>().sub(r),
        q.add(r.down::<2>()),
        p.add(s.down::<2>()),
    ];
    [
        even[0].add(odd[0]),
        even[1].add(odd[1]),
        even[2].add(odd[2]),
        even[3].add(odd[3]),
        even[3].sub(odd[3]),
        even[2].sub(odd[2]),
        even[1].sub(odd[1]),
        even[0].sub(odd[0]),
    ]
}

impl Transformed for u8 {
    type Number = i16;
    #[inline(always)]
    fn add_4x4(out: &mut [u8], stride: usize, c: &[i16; 16], _: i32) {
        // (Two of four in each: the upper two are taken apart from the lower ones.)
        let two = |c: [I16x8; 2]| {
            let [one, other] = c;
            [one, one.mix_high_4(one), other, other.mix_high_4(other)]
        };
        let [a, b] = c.as_chunks().0 else {
            return;
        };
        let [a, b, c, d] = four(two([I16x8::of(*a), I16x8::of(*b)]));
        let (one, other) = (a.mix_low(c), b.mix_low(d));
        let [a, b, c, d] = four(two([one.mix_low(other), one.mix_high(other)]));
        let made = [a.mix_low_4(b), c.mix_low_4(d)].map(I16x8::rounded_by::<6>);
        let mut lines = RowsMut::<u8, 4>::new(out, stride, 4);
        for more in made {
            let Some([one, other]) = lines.some() else {
                return;
            };
            // (Each four as one number: a processor takes them at once then.)
            let [a, b] = [&*one, &*other].map(|four| u64::from(u32::from_le_bytes(*four)));
            let both = (a | b << 32).to_le_bytes();
            let both = u64::from_le_bytes(I16x8::of_bytes(both).add(more).bytes());
            *one = (both as u32).to_le_bytes();
            *other = ((both >> 32) as u32).to_le_bytes();
        }
    }
    #[inline(always)]
    fn add_8x8(out: &mut [u8], stride: usize, c: &[i16; 64], _: i32) {
        let c = c.as_chunks().0;
        let columns = std::array::from_fn(|x| I16x8::of(c[x]));
        let made = eight(turned(eight(columns)));
        for (line, more) in RowsMut::<u8, 8>::new(out, stride, 8).zip(made) {
            *line = I16x8::of_bytes(*line).add(more.rounded_by::<6>()).bytes();
        }
    }
    #[inline(always)]
    fn add_average<const N: usize>(out: &mut [u8], stride: usize, v: i32, _: i32) {
        let v = (v + 32) >> 6;
        let [more, less] = [v, -v].map(|v| v.clamp(0, 255) as u8);
        for line in RowsMut::<u8, N>::new(out, stride, N) {
            for o in line {
                *o = o.saturating_add(more).saturating_sub(less);
            }
        }
    }
}
impl Transformed for u16 {
    type Number = i32;
    fn add_4x4(out: &mut [u16], stride: usize, c: &[i32; 16], top: i32) {
        let mut columns = [Wide([I32x4::all(0)]); 4];
        for (column, c) in columns.iter_mut().zip(c.as_chunks().0) {
            column.0 = [I32x4::of(*c)];
        }
        let rows = four(across_4(four(columns)));
        let lines = RowsMut::<u16, 4>::new(out, stride, 4);
        for (line, Wide([row])) in lines.zip(rows) {
            let more = row.narrow_rounded::<6>(row);
            let mut eight = [0; 8];
            eight[..4].copy_from_slice(line);
            line.copy_from_slice(&added(&eight, more, top)[..4]);
        }
    }
    #[inline(never)]
    fn add_8x8(out: &mut [u16], stride: usize, c: &[i32; 64], top: i32) {
        widest(
            #[inline(always)]
            || {
                let mut columns = [Wide([I32x4::all(0); 2]); 8];
                for (column, c) in columns.iter_mut().zip(c.as_chunks::<8>().0) {
                    let halves = c.as_chunks().0;
                    column.0 = [I32x4::of(halves[0]), I32x4::of(halves[1])];
                }
                let rows = eight_wide(across_8(eight_wide(columns)));
                let lines = RowsMut::<u16, 8>::new(out, stride, 8);
                for (line, Wide([one, other])) in lines.zip(rows) {
                    *line = added(line, one.narrow_rounded::<6>(other), top);
                }
            },
        );
    }
    fn add_average<const N: usize>(out: &mut [u16], stride: usize, v: i32, top: i32) {
        let more = I32x4::all(v);
        let more = more.narrow_rounded::<6>(more);
        for line in RowsMut::<u16, N>::new(out, stride, N) {
            let mut eight = [0; 8];
            eight[..N].copy_from_slice(line);
            line.copy_from_slice(&added(&eight, more, top)[..N]);
        }
    }
}
/// Eight samples with something added to each. (In 16 bits, which hold what any stream that is right adds.)
#[inline(always)]
fn added(line: &[u16; 8], more: I16x8, top: i32) -> [u16; 8] {
    let sum = I16x8::of(line.map(|v| v as i16)).add_most(more);
    let v = sum.within(I16x8::all(0), I16x8::all(top as i16)).get();
    v.map(|v| v as u16)
}

/// What a block without a transform says of each of its samples, line by line. `along`: each says only how it
/// differs from the one before it: above it (`false`) or beside it.
pub(super) fn add_plain<S: Sample>(
    out: &mut [S],
    stride: usize,
    (c, wide): (&mut [i32], usize),
    along: Option<bool>,
    top: i32,
) {
    match along {
        Some(true) => {
            for line in c.chunks_exact_mut(wide) {
                for x in 1..wide {
                    line[x] = line[x].wrapping_add(line[x - 1]);
                }
            }
        }
        Some(false) => {
            for i in wide..c.len() {
                c[i] = c[i].wrapping_add(c[i - wide]);
            }
        }
        None => {}
    }
    for (line, c) in out.chunks_mut(stride).zip(c.chunks_exact(wide)) {
        for (o, more) in line.iter_mut().zip(c) {
            *o = S::of(o.get().saturating_add(*more).clamp(0, top));
        }
    }
}
