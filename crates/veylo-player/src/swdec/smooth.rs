//! Samples across an edge, smoothed as VP9 and AV1 do it, sixteen times beside each other.

use super::bands::Sample;
use super::lanes::{
    columns_of, few_columns_of, few_rows_of, for_each_of, pairs_of, rows_of, turned, I16x8, U8x16,
};

/// Samples the filter works on.
pub(super) trait Smoothed: Sample {
    type Row: Row;
    fn row(v: &[Self; 16]) -> Self::Row;
    /// Of two times eight.
    fn halves(v: [&[Self; 8]; 2]) -> Self::Row;
    fn out(row: Self::Row) -> [Self; 16];
    /// Of sixteen lines of eight, and the way back.
    fn columns(rows: [[Self; 8]; 16]) -> [Self::Row; 8];
    fn rows(columns: [Self::Row; 8]) -> [[Self; 8]; 16];
    /// The same of lines of four.
    fn few_columns(rows: [[Self; 4]; 16]) -> [Self::Row; 4];
    fn few_rows(columns: [Self::Row; 4]) -> [[Self; 4]; 16];
    /// And lines of two, of their columns.
    fn pairs(one: Self::Row, other: Self::Row) -> [[Self; 2]; 16];
}
/// Sixteen of them, as they are reckoned with. What compares gives all ones or zeros.
pub(super) trait Row: Copy {
    fn none() -> Self;
    /// Each of four bytes four times, as numbers of samples of `depth` bits.
    fn fours(v: [u8; 4], depth: u32) -> Self;
    /// The same with all ones or zeros.
    fn marks(which: [bool; 4]) -> Self;
    /// How far they are from each other.
    fn apart(self, other: Self) -> Self;
    fn most(self, other: Self) -> Self;
    /// Twice this and half the other.
    fn step(self, other: Self) -> Self;
    /// Not above the other.
    fn up_to(self, other: Self) -> Self;
    fn both(self, other: Self) -> Self;
    /// This and not the other.
    fn but(self, other: Self) -> Self;
    fn any(self) -> bool;
    fn choose(self, one: Self, other: Self) -> Self;
    /// The narrow filter where `on` says so, for the four samples around the edge. `rough`: where only
    /// the two inner ones are to change.
    fn narrow(around: [Self; 4], on: Self, rough: Self, depth: u32) -> [Self; 4];
    /// The wide ones, over as many samples as their names say: of the samples before the edge and
    /// behind it, from the farthest that changes on.
    fn wide_6(p: &[Self; 3], q: &[Self; 3]) -> [Self; 4];
    fn wide_8(p: &[Self; 4], q: &[Self; 4]) -> [Self; 6];
    fn wide_14(p: &[Self; 7], q: &[Self; 7]) -> [Self; 12];
    fn wide_16(p: &[Self; 8], q: &[Self; 8]) -> [Self; 14];
}

impl Smoothed for u8 {
    type Row = U8x16;
    #[inline(always)]
    fn row(v: &[u8; 16]) -> U8x16 {
        U8x16::of(*v)
    }
    #[inline(always)]
    fn halves(v: [&[u8; 8]; 2]) -> U8x16 {
        U8x16::halves(v)
    }
    #[inline(always)]
    fn out(row: U8x16) -> [u8; 16] {
        row.get()
    }
    #[inline(always)]
    fn columns(rows: [[u8; 8]; 16]) -> [U8x16; 8] {
        columns_of(rows)
    }
    #[inline(always)]
    fn rows(columns: [U8x16; 8]) -> [[u8; 8]; 16] {
        rows_of(columns)
    }
    #[inline(always)]
    fn few_columns(rows: [[u8; 4]; 16]) -> [U8x16; 4] {
        few_columns_of(rows)
    }
    #[inline(always)]
    fn few_rows(columns: [U8x16; 4]) -> [[u8; 4]; 16] {
        few_rows_of(columns)
    }
    #[inline(always)]
    fn pairs(one: U8x16, other: U8x16) -> [[u8; 2]; 16] {
        pairs_of([one, other])
    }
}
impl Row for U8x16 {
    #[inline(always)]
    fn none() -> Self {
        Self::all(0)
    }
    #[inline(always)]
    fn fours(v: [u8; 4], _: u32) -> Self {
        let mut four = [0; 16];
        four[..4].copy_from_slice(&v);
        let four = Self::of(four);
        let twos = four.mix_low_8(four);
        twos.mix_low_8(twos)
    }
    #[inline(always)]
    fn marks(which: [bool; 4]) -> Self {
        Self::fours(which.map(|which| if which { 255 } else { 0 }), 8)
    }
    #[inline(always)]
    fn apart(self, other: Self) -> Self {
        self.apart(other)
    }
    #[inline(always)]
    fn most(self, other: Self) -> Self {
        self.max_8(other)
    }
    #[inline(always)]
    fn step(self, other: Self) -> Self {
        self.add_most_8(self).add_most_8(other.half())
    }
    #[inline(always)]
    fn up_to(self, other: Self) -> Self {
        self.up_to(other)
    }
    #[inline(always)]
    fn both(self, other: Self) -> Self {
        self.and_8(other)
    }
    #[inline(always)]
    fn but(self, other: Self) -> Self {
        self.and_not(other)
    }
    #[inline(always)]
    fn any(self) -> bool {
        self.any()
    }
    #[inline(always)]
    fn choose(self, one: Self, other: Self) -> Self {
        self.choose(one, other)
    }
    #[inline(always)]
    fn narrow(around: [Self; 4], on: Self, rough: Self, _: u32) -> [Self; 4] {
        let [p1, p0, q0, q1] = around.map(Self::around_half);
        let inner = q0.sub_signed(p0);
        let by = rough.and_8(p1.sub_signed(q1));
        let by = by.add_signed(inner).add_signed(inner).add_signed(inner);
        let by = by.and_8(on);
        let ahead = by.add_signed(Self::all(4)).down_signed::<3>();
        let back = by.add_signed(Self::all(3)).down_signed::<3>();
        let outer = ahead.add_signed(Self::all(1)).down_signed::<1>();
        let outer = outer.and_not(rough);
        let out = [
            p1.add_signed(outer),
            p0.add_signed(back),
            q0.sub_signed(ahead),
            q1.sub_signed(outer),
        ];
        out.map(Self::around_half)
    }
    // Where the wide filters work, the samples on either side differ by one at most from the one at the
    // edge, and these two by 77 (an edge with more than that is none of coding): so each result is that
    // sample and a small number, which 8 bits hold as it is halved step by step.
    #[inline(always)]
    fn wide_6(p: &[Self; 3], q: &[Self; 3]) -> [Self; 4] {
        // The two on one side, from the nearest on: eight times the first, and so much more.
        let side = |p: &[Self; 3], q: &[Self; 3]| {
            let (d1, d2) = (p[1].sub_8(p[0]), p[2].sub_8(p[0]));
            let (e1, across) = (q[1].sub_8(q[0]), q[0].sub_8(p[0]));
            let both = d1.add_8(d1).add_8(d2).add_8(Self::all(4));
            let first = both.add_8(e1).half_sum(across).add_8(across);
            let second = both.add_8(d2).add_8(d2).add_8(across);
            [
                first.down_signed::<2>().add_8(p[0]),
                second.down_signed::<3>().add_8(p[0]),
            ]
        };
        let ([a, b], [c, d]) = (side(p, q), side(q, p));
        [b, a, c, d]
    }
    #[inline(always)]
    fn wide_8(p: &[Self; 4], q: &[Self; 4]) -> [Self; 6] {
        // The three on one side, from the nearest on.
        let side = |p: &[Self; 4], q: &[Self; 4]| {
            let [d1, d2, d3] = [p[1].sub_8(p[0]), p[2].sub_8(p[0]), p[3].sub_8(p[0])];
            let [e1, e2] = [q[1].sub_8(q[0]), q[2].sub_8(q[0])];
            let across = q[0].sub_8(p[0]);
            let two = d1.add_8(d2).add_8(Self::all(4));
            let near = two.add_8(d3).add_8(e1);
            // Each is eight times the first, and so much more: once, twice or three times the way
            // across, and what the others differ.
            let third = two.add_8(d2).add_8(d3).add_8(d3).add_8(d3).add_8(across);
            let second = near.add_8(d1).add_8(d3).down_signed::<1>().add_8(across);
            let first = near.add_8(e2).half_sum(across).add_8(across);
            [
                first.down_signed::<2>().add_8(p[0]),
                second.down_signed::<2>().add_8(p[0]),
                third.down_signed::<3>().add_8(p[0]),
            ]
        };
        let ([a, b, c], [d, e, f]) = (side(p, q), side(q, p));
        [c, b, a, d, e, f]
    }
    #[inline(always)]
    fn wide_14(p: &[Self; 7], q: &[Self; 7]) -> [Self; 12] {
        // The six on one side, from the farthest on: sixteen times the first, and so much more.
        let side = |p: &[Self; 7], q: &[Self; 7]| {
            let d = for_each_of!(7, p[0], |i| p[i].sub_8(p[0]));
            let across = q[0].sub_8(p[0]);
            let two = |v: Self| v.add_8(v);
            let far = two(two(two(d[6]))).sub_8(d[6]);
            let mut more = far
                .add_8(two(d[5].add_8(d[4])))
                .add_8(d[3].add_8(d[2]))
                .add_8(d[1].add_8(Self::all(8)));
            let mut out = [p[0]; 6];
            for (i, out) in out.iter_mut().enumerate() {
                // The way across counts once, twice and so on, and seven times at last. (The bits of
                // that, from the lowest on.)
                let times = if i == 5 { 7 } else { i + 1 };
                let mut v = more;
                for bit in 0..3 {
                    v = match times >> bit & 1 {
                        1 => v.half_sum(across),
                        _ => v.down_signed::<1>(),
                    };
                }
                *out = v.down_signed::<1>().add_8(p[0]);
                if i < 5 {
                    let leaves = d[6].add_8(if i == 0 { d[6] } else { d[6 - i] });
                    let comes = if i < 3 { d[3 - i] } else { Self::all(0) };
                    let next = q[i + 1].sub_8(q[0]);
                    more = more.sub_8(leaves).add_8(comes).add_8(next);
                }
            }
            out
        };
        let (before, behind) = (side(p, q), side(q, p));
        std::array::from_fn(|i| if i < 6 { before[i] } else { behind[11 - i] })
    }
    #[inline(always)]
    fn wide_16(p: &[Self; 8], q: &[Self; 8]) -> [Self; 14] {
        // The seven on one side, from the farthest on.
        let side = |p: &[Self; 8], q: &[Self; 8]| {
            let d = for_each_of!(8, p[0], |i| p[i].sub_8(p[0]));
            let across = q[0].sub_8(p[0]);
            // Sixteen times the first, and so much more: the way across so many times, and this.
            let far = d[7].add_8(d[7]);
            let far = far
                .add_8(far)
                .add_8(far)
                .add_8(d[7])
                .add_8(d[6])
                .add_8(Self::all(8));
            let mut more = (1..7).fold(far, |sum, i| sum.add_8(d[i]));
            let mut out = [p[0]; 7];
            for (i, out) in out.iter_mut().enumerate() {
                // (The bits of how many times, from the lowest on.)
                let times = i + 1;
                let mut v = more;
                for bit in 0..3 {
                    v = match times >> bit & 1 {
                        1 => v.half_sum(across),
                        _ => v.down_signed::<1>(),
                    };
                }
                *out = v.down_signed::<1>().add_8(p[0]);
                if i < 6 {
                    let (leaves, comes) = (d[6 - i], d[5 - i]);
                    let next = q[i + 1].sub_8(q[0]);
                    more = more.sub_8(d[7]).sub_8(leaves).add_8(comes).add_8(next);
                }
            }
            out
        };
        let (before, behind) = (side(p, q), side(q, p));
        std::array::from_fn(|i| if i < 7 { before[i] } else { behind[13 - i] })
    }
}

/// The same for the first eight and for the other eight. (Written out for both: what `map` is given
/// stays a call where a processor's newer instructions are used.)
macro_rules! halves {
    (|$h:ident| $of:expr) => {
        [
            {
                let $h = 0;
                $of
            },
            {
                let $h = 1;
                $of
            },
        ]
    };
}

pub(super) use halves;

/// Numbers of 16 bits, of which 12 are used at most.
#[derive(Clone, Copy)]
pub(super) struct Deep(pub [I16x8; 2]);
impl Deep {
    #[inline(always)]
    fn each(self, of: impl Fn(I16x8) -> I16x8) -> Self {
        Self([of(self.0[0]), of(self.0[1])])
    }
    /// What was made of the first eight places, and of the others.
    #[inline(always)]
    pub fn of_halves<const N: usize>([one, other]: [[I16x8; N]; 2]) -> [Self; N] {
        for_each_of!(N, Self::none(), |i| Self([one[i], other[i]]))
    }
    #[inline(always)]
    fn with(self, other: Self, of: impl Fn(I16x8, I16x8) -> I16x8) -> Self {
        Self([of(self.0[0], other.0[0]), of(self.0[1], other.0[1])])
    }
}
impl Smoothed for u16 {
    type Row = Deep;
    #[inline(always)]
    fn row(v: &[u16; 16]) -> Deep {
        let (one, other) = v.split_at(8);
        let of = |v: &[u16]| Self::lanes(v.first_chunk().expect("eight"));
        Deep([of(one), of(other)])
    }
    #[inline(always)]
    fn halves([one, other]: [&[u16; 8]; 2]) -> Deep {
        Deep([Self::lanes(one), Self::lanes(other)])
    }
    #[inline(always)]
    fn out(row: Deep) -> [u16; 16] {
        let mut out = [0; 16];
        for (out, row) in out.as_chunks_mut().0.iter_mut().zip(row.0) {
            *out = Self::of_lanes(row);
        }
        out
    }
    #[inline(always)]
    fn columns(rows: [[u16; 8]; 16]) -> [Deep; 8] {
        Deep::of_halves(halves!(|h| {
            turned(for_each_of!(8, I16x8::all(0), |i| Self::lanes(
                &rows[8 * h + i]
            )))
        }))
    }
    #[inline(always)]
    fn rows(columns: [Deep; 8]) -> [[u16; 8]; 16] {
        let half = halves!(|h| turned(for_each_of!(8, I16x8::all(0), |i| columns[i].0[h])));
        for_each_of!(16, [0; 8], |i| Self::of_lanes(half[i / 8][i % 8]))
    }
    #[inline(always)]
    fn few_columns(rows: [[u16; 4]; 16]) -> [Deep; 4] {
        let [a, b, c, d, ..] = Self::columns(for_each_of!(16, [0; 8], |i| {
            let [a, b, c, d] = rows[i];
            [a, b, c, d, 0, 0, 0, 0]
        }));
        [a, b, c, d]
    }
    #[inline(always)]
    fn few_rows([a, b, c, d]: [Deep; 4]) -> [[u16; 4]; 16] {
        let two = halves!(|h| {
            let (one, other) = ([a.0[h], b.0[h]], [c.0[h], d.0[h]]);
            let two = [one[0].mix_low(other[0]), one[1].mix_low(other[1])];
            let high = [one[0].mix_high(other[0]), one[1].mix_high(other[1])];
            let four = [two[0].mix_low(two[1]), two[0].mix_high(two[1])];
            let more = [high[0].mix_low(high[1]), high[0].mix_high(high[1])];
            [
                Self::of_lanes(four[0]),
                Self::of_lanes(four[1]),
                Self::of_lanes(more[0]),
                Self::of_lanes(more[1]),
            ]
        });
        std::array::from_fn(|i| {
            let both = &two[i / 8][i % 8 / 2];
            std::array::from_fn(|k| both[i % 2 * 4 + k])
        })
    }
    #[inline(always)]
    fn pairs(one: Deep, other: Deep) -> [[u16; 2]; 16] {
        let half = halves!(|h| {
            let (one, other) = (one.0[h], other.0[h]);
            [
                Self::of_lanes(one.mix_low(other)),
                Self::of_lanes(one.mix_high(other)),
            ]
        });
        std::array::from_fn(|i| {
            let four = &half[i / 8][i % 8 / 4];
            [four[i % 4 * 2], four[i % 4 * 2 + 1]]
        })
    }
}
impl Row for Deep {
    #[inline(always)]
    fn none() -> Self {
        Self([I16x8::all(0); 2])
    }
    #[inline(always)]
    fn fours(v: [u8; 4], depth: u32) -> Self {
        let [a, b, c, d] = v.map(|v| i16::from(v) << (depth - 8));
        Self([
            I16x8::of([a, a, a, a, b, b, b, b]),
            I16x8::of([c, c, c, c, d, d, d, d]),
        ])
    }
    #[inline(always)]
    fn marks(which: [bool; 4]) -> Self {
        let [a, b, c, d] = which.map(|which| -i16::from(which));
        Self([
            I16x8::of([a, a, a, a, b, b, b, b]),
            I16x8::of([c, c, c, c, d, d, d, d]),
        ])
    }
    #[inline(always)]
    fn apart(self, other: Self) -> Self {
        self.with(other, I16x8::away)
    }
    #[inline(always)]
    fn most(self, other: Self) -> Self {
        self.with(other, I16x8::max)
    }
    #[inline(always)]
    fn step(self, other: Self) -> Self {
        self.with(other, |a, b| a.add(a).add(b.down::<1>()))
    }
    #[inline(always)]
    fn up_to(self, other: Self) -> Self {
        self.with(other, I16x8::not_above)
    }
    #[inline(always)]
    fn both(self, other: Self) -> Self {
        self.with(other, I16x8::and)
    }
    #[inline(always)]
    fn but(self, other: Self) -> Self {
        self.with(other, |a, b| b.choose(I16x8::all(0), a))
    }
    #[inline(always)]
    fn any(self) -> bool {
        self.0[0].min(self.0[1]).any()
    }
    #[inline(always)]
    fn choose(self, one: Self, other: Self) -> Self {
        Self(halves!(|h| self.0[h].choose(one.0[h], other.0[h])))
    }
    #[inline(always)]
    fn narrow(around: [Self; 4], on: Self, rough: Self, depth: u32) -> [Self; 4] {
        // (Less a half of the largest: so the ends are those of numbers with a sign.)
        let ends = 1i16 << (depth - 1);
        let (least, most) = (I16x8::all(-ends), I16x8::all(ends - 1));
        let within = |v: I16x8| v.within(least, most);
        let made = halves!(|h| {
            let of = |i: usize| around[i].0[h].add(least);
            let (p1, p0, q0, q1) = (of(0), of(1), of(2), of(3));
            let inner = q0.sub(p0);
            let by = rough.0[h].and(within(p1.sub(q1)));
            let by = within(by.add(inner).add(inner).add(inner)).and(on.0[h]);
            let ahead = within(by.add(I16x8::all(4))).down::<3>();
            let back = within(by.add(I16x8::all(3))).down::<3>();
            let outer = ahead.add(I16x8::all(1)).down::<1>();
            let outer = rough.0[h].choose(I16x8::all(0), outer);
            let out = |v: I16x8| within(v).sub(least);
            [
                out(p1.add(outer)),
                out(p0.add(back)),
                out(q0.sub(ahead)),
                out(q1.sub(outer)),
            ]
        });
        Self::of_halves(made)
    }
    #[inline(always)]
    fn wide_6(p: &[Self; 3], q: &[Self; 3]) -> [Self; 4] {
        let made = halves!(|h| {
            let of = |side: &[Self; 3]| [side[0].0[h], side[1].0[h], side[2].0[h]];
            let (p, q) = (of(p), of(q));
            let side = |p: [I16x8; 3], q: [I16x8; 3]| {
                let both = p[1].add(p[0]).add(I16x8::all(2));
                let first = both.add(q[0]);
                let first = first.add(first).add(p[2]).add(q[1]);
                let second = both.add(p[2]);
                let second = second.add(second).add(p[2]).add(q[0]);
                [first.down_unsigned::<3>(), second.down_unsigned::<3>()]
            };
            let ([a, b], [c, d]) = (side(p, q), side(q, p));
            [b, a, c, d]
        });
        Self::of_halves(made)
    }
    #[inline(always)]
    fn wide_8(p: &[Self; 4], q: &[Self; 4]) -> [Self; 6] {
        let made = wide_halves::<4, 3>(lanes_of(p), lanes_of(q));
        let sum = |i: usize| Self([made[0][i], made[1][i]]);
        for_each_of!(6, Self::none(), |i| sum(i)
            .each(|v| v.add(I16x8::all(4)).down_unsigned::<3>()))
    }
    #[inline(always)]
    fn wide_14(p: &[Self; 7], q: &[Self; 7]) -> [Self; 12] {
        // (Sixteen times 12 bits: 16 without a sign hold them.)
        let made = halves!(|h| {
            // Place `i` counts from the farthest one before the edge.
            let v = |i: usize| if i < 7 { p[6 - i].0[h] } else { q[i - 7].0[h] };
            // Around place 1: thirteen of them, of which the three in the middle count twice, and the
            // first one stands for all before it.
            let first = v(0).add(v(0));
            let first = first.add(first).add(first).add(v(0));
            let two = |v: I16x8| v.add(v);
            let mut sum = first
                .add(two(v(1).add(v(2))))
                .add(v(3).add(v(4)))
                .add(v(5).add(v(6)))
                .add(v(7).add(I16x8::all(8)));
            let mut out = [sum; 12];
            for (i, out) in (1..).zip(&mut out) {
                *out = sum.down_unsigned::<4>();
                // From around place `i` to around place `i + 1`.
                let ends = v((i + 7).min(13)).sub(v(i.saturating_sub(6)));
                sum = sum.add(ends).add(v((i + 2).min(13)).sub(v(i - 1)));
            }
            out
        });
        Self::of_halves(made)
    }
    #[inline(always)]
    fn wide_16(p: &[Self; 8], q: &[Self; 8]) -> [Self; 14] {
        // (Sixteen times 12 bits: 16 without a sign hold them.)
        let made = wide_halves::<8, 7>(lanes_of(p), lanes_of(q));
        let sum = |i: usize| Self([made[0][i], made[1][i]]);
        for_each_of!(14, Self::none(), |i| sum(i)
            .each(|v| v.add(I16x8::all(8)).down_unsigned::<4>()))
    }
}
#[inline(always)]
fn lanes_of<const N: usize>(v: &[Deep; N]) -> [[I16x8; 2]; N] {
    for_each_of!(N, v[0].0, |i| v[i].0)
}
/// The sums of a wide filter ([`wide`]) for two times eight samples.
#[inline(always)]
fn wide_halves<const H: usize, const N: usize>(
    p: [[I16x8; 2]; H],
    q: [[I16x8; 2]; H],
) -> [[I16x8; 14]; 2] {
    halves!(|h| wide::<H, N>(
        &for_each_of!(H, p[0][h], |i| p[i][h]),
        &for_each_of!(H, q[0][h], |i| q[i][h])
    ))
}
/// The sums of `2 * H` neighbours of each sample, itself twice and those beyond the last one `H - 1`
/// steps from the edge as that one; from the farthest changed before the edge to that behind it.
#[inline(always)]
fn wide<const H: usize, const N: usize>(p: &[I16x8; H], q: &[I16x8; H]) -> [I16x8; 14] {
    // Place `i` counts from the farthest one before the edge.
    let v = |i: usize| if i < H { p[H - 1 - i] } else { q[i - H] };
    let last = 2 * H - 1;
    // Around place 1: the first one counts `N` times, which is once less than a power of two.
    let mut first = v(0);
    for _ in 0..H.ilog2() {
        first = first.add(first);
    }
    let mut sum = first.sub(v(0)).add(v(1));
    for i in 1..=H {
        sum = sum.add(v(i));
    }
    let mut out = [sum; 14];
    for (i, out) in out[..2 * N].iter_mut().enumerate().skip(1) {
        // From around place `i` to around place `i + 1`.
        let more = v(i + 1).sub(v(i));
        let ends = v((i + 1 + N).min(last)).sub(v(i.saturating_sub(N)));
        sum = sum.add(more).add(ends);
        *out = sum;
    }
    out
}
