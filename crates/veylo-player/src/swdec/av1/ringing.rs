//! The filter against ringing (7.15): of each 8 x 8 samples of luma it finds the direction they run
//! in, and evens them out along it, and a little beside it.

use super::super::bands::Sample;
use super::super::kit::widest;
use super::super::lanes::{turned, I16x8, I32x4, U8x16};
use super::super::rows::{Middle, Rows, Step};
use super::super::smooth::Smoothed;

/// The two steps along each direction, from the first to the last and on to the first two: what lies
/// beside a direction is two before it and two after it.
const STEPS: [[Step; 2]; 8] = [
    [Step::new(-1, 1), Step::new(-2, 2)],
    [Step::new(0, 1), Step::new(-1, 2)],
    [Step::new(0, 1), Step::new(0, 2)],
    [Step::new(0, 1), Step::new(1, 2)],
    [Step::new(1, 1), Step::new(2, 2)],
    [Step::new(1, 0), Step::new(2, 1)],
    [Step::new(1, 0), Step::new(2, 0)],
    [Step::new(1, 0), Step::new(2, -1)],
];

/// How strongly a block is filtered, along its direction and beside it, and how soon that ends.
#[derive(Clone, Copy, Debug)]
pub(super) struct Strength {
    pub along: i32,
    pub beside: i32,
    pub damping: u32,
}

/// The direction of 8 x 8 samples, and how clear it is (7.15.2).
#[inline(always)]
pub(super) fn direction<S: Sample>(from: &[S], stride: usize, depth: u32) -> (usize, i32) {
    let half = I16x8::all(128);
    let mut rows = [half; 8];
    for (row, line) in rows.iter_mut().zip(Rows::<S, 8>::new(from, stride, 8)) {
        let line = S::lanes(line);
        *row = match S::SMALL {
            true => line.sub(half),
            false => line.down_by(depth - 8).sub(half),
        };
    }
    let sides = turned(rows);
    let [a, b, c, d, e, f, g, h] = rows;
    // (Costs of 32 bits: no sum here is above 1024.)
    let (steep, flat) = (halves(rows), halves(sides));
    let one = I32x4::sums_of([diagonal(rows), flat[2], flat[1], flat[0]]);
    let back = diagonal([h, g, f, e, d, c, b, a]);
    let other = I32x4::sums_of([back, steep[0], steep[1], steep[2]]);
    let cost = |way: usize| if way < 4 { one[way] } else { other[way & 3] };
    let (mut best, mut most) = (0, cost(0));
    for way in 1..8 {
        // (The first of those that are alike.)
        (best, most) = if cost(way) > most {
            (way, cost(way))
        } else {
            (best, most)
        };
    }
    (best, (most - cost((best + 4) & 7)) >> 10)
}
/// The squares of sixteen sums, each times its weight. The weights of `high` are those of `low` the other way round
/// but for the last one, of which there is no sum: so those of one weight are added first. In four parts.
#[inline(always)]
fn weighed(low: I16x8, high: I16x8, by: [[i32; 4]; 2]) -> I32x4 {
    let [first, rest] = low.each_by(low, high, high);
    first.times(by[0]).add(rest.times(by[1]))
}
/// The other way round, from the one on that is `N` before the last.
#[inline(always)]
fn back<const N: i32>(v: I16x8) -> I16x8 {
    let four = v.turned_in_four();
    four.slide::<4>(four).slide::<N>(I16x8::all(0))
}
/// The sums along the diagonals.
#[inline(always)]
fn diagonal(rows: [I16x8; 8]) -> I32x4 {
    let [a, b, c, d, e, f, g, h] = rows;
    // Each row begins one place after the one before.
    let low = a
        .add(first::<1>(b))
        .add(first::<2>(c).add(first::<3>(d)))
        .add(first::<4>(e).add(first::<5>(f)))
        .add(first::<6>(g).add(first::<7>(h)));
    let high = last::<1>(b)
        .add(last::<2>(c))
        .add(last::<3>(d).add(last::<4>(e)))
        .add(last::<5>(f).add(last::<6>(g)))
        .add(last::<7>(h));
    // (There are seven: the last one of the eight is nothing.)
    weighed(
        low,
        back::<7>(high),
        [[840, 420, 280, 210], [168, 140, 120, 105]],
    )
}
/// The first of a row that begins `N` places later, and those that come after the eighth.
#[inline(always)]
fn first<const N: i32>(row: I16x8) -> I16x8 {
    I16x8::all(0).slide::<N>(row)
}
#[inline(always)]
fn last<const N: i32>(row: I16x8) -> I16x8 {
    row.slide::<N>(I16x8::all(0))
}
/// The sums of three directions that go down: one place back every two rows, straight, and one place
/// on.
#[inline(always)]
fn halves(rows: [I16x8; 8]) -> [I32x4; 3] {
    let [a, b, c, d, e, f, g, h] = rows;
    let [a, b, c, d] = [a.add(b), c.add(d), e.add(f), g.add(h)];
    let on = |a: I16x8, b: I16x8, c: I16x8, d: I16x8| {
        let low = a.add(first::<1>(b)).add(first::<2>(c).add(first::<3>(d)));
        let high = last::<1>(b).add(last::<2>(c)).add(last::<3>(d));
        weighed(low, back::<3>(high), [[420, 210, 140, 105], [105; 4]])
    };
    let straight = a.add(b).add(c.add(d));
    [
        on(d, c, b, a),
        weighed(straight, I16x8::all(0), [[105; 4]; 2]),
        on(a, b, c, d),
    ]
}
/// The direction of chroma, whose samples may lie farther apart one way than the other.
pub(super) fn of_chroma(way: usize, halved: [u32; 2]) -> usize {
    match halved {
        [0, 1] => [1, 2, 2, 2, 3, 4, 6, 0][way & 7],
        [1, 0] => [7, 0, 2, 4, 5, 6, 6, 6][way & 7],
        _ => way,
    }
}

/// Where a block lies: all samples there are, its first one, and how far it is from line to line; and
/// how many samples there are to its left and above it, and from its first one to the right and down.
pub(super) struct Block<'a, S> {
    pub all: &'a [S],
    pub at: usize,
    pub stride: usize,
    pub size: [usize; 2],
    pub before: [usize; 2],
    pub after: [usize; 2],
}
impl<S: Rung> Block<'_, S> {
    /// Writes it filtered to the beginning of `out` (7.15.3).
    pub fn filter(&self, out: &mut [S], stride: usize, way: usize, by: Strength, depth: u32) {
        match self.size {
            [8, 8] => self.lines::<8, 8>(out, stride, way, by, depth),
            [4, 4] => self.lines::<4, 4>(out, stride, way, by, depth),
            [4, 8] => self.lines::<4, 8>(out, stride, way, by, depth),
            _ => self.lines::<8, 4>(out, stride, way, by, depth),
        }
    }
    #[inline(always)]
    fn lines<const W: usize, const H: usize>(
        &self,
        out: &mut [S],
        stride: usize,
        way: usize,
        by: Strength,
        depth: u32,
    ) {
        let block = Middle::<S, W, H>::new(self.all, self.at, self.stride);
        let inner = self.before.iter().all(|before| *before >= 2)
            && (0..2).all(|i| self.after[i] >= self.size[i] + 2);
        // (Most films have only one of the two, which is a third of the work, or two.)
        macro_rules! filtered {
            ($edge:literal, $there:expr) => {{
                let to = (out, stride);
                match (by.along > 0, by.beside > 0) {
                    (true, false) => {
                        filtered::<S, W, H, $edge, true, false>(block, $there, to, way, by, depth);
                    }
                    (false, _) => {
                        filtered::<S, W, H, $edge, false, true>(block, $there, to, way, by, depth);
                    }
                    _ => filtered::<S, W, H, $edge, true, true>(block, $there, to, way, by, depth),
                }
            }};
        }
        if inner {
            return filtered!(false, &[S::default(); 144]);
        }
        // Which samples there are of those around it: what is not there does not count.
        let mut there = [S::default(); 144];
        for (y, line) in there.chunks_exact_mut(12).enumerate().take(H + 4) {
            let inside = |at: usize, i: usize| at + self.before[i] >= 2 && at < self.after[i] + 2;
            for (x, there) in line.iter_mut().enumerate().take(W + 4) {
                *there = S::of(if inside(x, 0) && inside(y, 1) { -1 } else { 0 });
            }
        }
        filtered!(true, &there);
    }
}
#[inline(never)]
fn filtered<
    S: Rung,
    const W: usize,
    const H: usize,
    const EDGE: bool,
    const ALONG: bool,
    const BESIDE: bool,
>(
    block: Middle<S, W, H>,
    there: &[S; 144],
    to: (&mut [S], usize),
    way: usize,
    by: Strength,
    depth: u32,
) {
    widest(
        #[inline(always)]
        || evened_out::<S, W, H, EDGE, ALONG, BESIDE>(block, there, to, way, by, depth),
    );
}
#[inline(always)]
fn evened_out<
    S: Rung,
    const W: usize,
    const H: usize,
    const EDGE: bool,
    const ALONG: bool,
    const BESIDE: bool,
>(
    block: Middle<S, W, H>,
    there: &[S; 144],
    (out, stride): (&mut [S], usize),
    way: usize,
    by: Strength,
    depth: u32,
) {
    let there = Middle::<S, W, H>::new(there, 2 * 12 + 2, 12);
    let along = STEPS[way & 7];
    let beside = [STEPS[(way + 2) & 7], STEPS[(way + 6) & 7]];
    let still = Step::new(0, 0);
    let of = S::Strength::of(by, depth);
    let lines = S::MANY / W;
    for y in (0..H).step_by(lines) {
        let own = S::gather(|i| block.line(y + i, still));
        let take = |step: Step| {
            let v = S::gather(|i| block.line(y + i, step));
            match EDGE {
                true => S::or(S::gather(|i| there.line(y + i, step)), v, own),
                false => v,
            }
        };
        // Four that lie as far as each other: along it, or beside it.
        let (mut near, mut far) = ([[own; 2]; 2], [[own; 4]; 2]);
        if ALONG {
            let [one, two] = along;
            near = [[take(one), take(one.back())], [take(two), take(two.back())]];
        }
        if BESIDE {
            // (Written out: what `map` is given stays a call where newer instructions are used.)
            let [[a, b], [c, d]] = beside;
            far = [
                [take(a), take(a.back()), take(c), take(c.back())],
                [take(b), take(b.back()), take(d), take(d.back())],
            ];
        }
        let made = S::evened::<ALONG, BESIDE>(own, near, far, &of);
        S::spread::<W>(made, |i, line| {
            out[(y + i) * stride..][..W].copy_from_slice(line)
        });
    }
}

/// Samples that are filtered many at once.
pub(super) trait Rung: Smoothed + super::restore::Restore {
    type Many: Copy;
    type Strength: Strengths;
    /// How many that is.
    const MANY: usize;
    /// Those of some lines.
    fn gather<'a, const W: usize>(line: impl Fn(usize) -> &'a [Self; W]) -> Self::Many
    where
        Self: 'a;
    fn spread<const W: usize>(v: Self::Many, line: impl FnMut(usize, &[Self]));
    /// The first where all bits of `which` are set, elsewhere the other.
    fn or(which: Self::Many, one: Self::Many, other: Self::Many) -> Self::Many;
    /// By two on either side along the direction, and four on either side beside it, where there are
    /// these.
    fn evened<const ALONG: bool, const BESIDE: bool>(
        own: Self::Many,
        near: [[Self::Many; 2]; 2],
        far: [[Self::Many; 4]; 2],
        by: &Self::Strength,
    ) -> Self::Many;
}
pub(super) trait Strengths {
    fn of(by: Strength, depth: u32) -> Self;
}
/// A strength as many times as it is needed, and by how much a difference is divided that lessens it.
#[derive(Clone, Copy)]
pub(super) struct Both<V> {
    along: (V, u32),
    beside: (V, u32),
    /// The strength along the direction is an odd one: then both steps count alike.
    odd: bool,
}
impl<V> Both<V> {
    #[inline(always)]
    fn of(by: Strength, depth: u32, all: impl Fn(i32) -> V) -> Self {
        let one = |most: i32| {
            let down = by.damping.saturating_sub(most.max(1).ilog2());
            (all(most), down)
        };
        Self {
            along: one(by.along),
            beside: one(by.beside),
            odd: by.along >> (depth - 8) & 1 == 1,
        }
    }
}
impl Strengths for Both<U8x16> {
    #[inline(always)]
    fn of(by: Strength, depth: u32) -> Self {
        Self::of(by, depth, |v| U8x16::all(v as u8))
    }
}
impl Strengths for Both<I16x8> {
    #[inline(always)]
    fn of(by: Strength, depth: u32) -> Self {
        Self::of(by, depth, |v| I16x8::all(v as i16))
    }
}
impl Rung for u8 {
    type Many = U8x16;
    type Strength = Both<U8x16>;
    const MANY: usize = 16;
    #[inline(always)]
    fn gather<'a, const W: usize>(line: impl Fn(usize) -> &'a [u8; W]) -> U8x16 {
        let mut all = [0; 16];
        for (i, out) in all.chunks_exact_mut(W).enumerate() {
            out.copy_from_slice(line(i));
        }
        U8x16::of(all)
    }
    #[inline(always)]
    fn spread<const W: usize>(v: U8x16, mut line: impl FnMut(usize, &[u8])) {
        for (i, part) in v.get().chunks_exact(W).enumerate() {
            line(i, part);
        }
    }
    #[inline(always)]
    fn or(which: U8x16, one: U8x16, other: U8x16) -> U8x16 {
        which.choose(one, other)
    }
    // (No strength is above 15, and beside the direction none above 4: so 8 bits hold all of it.)
    #[inline(always)]
    fn evened<const ALONG: bool, const BESIDE: bool>(
        own: U8x16,
        near: [[U8x16; 2]; 2],
        far: [[U8x16; 4]; 2],
        by: &Both<U8x16>,
    ) -> U8x16 {
        let less = |v: U8x16, (most, down): (U8x16, u32)| {
            let far = v.apart(own);
            let far = far.min_8(most.above_8(far.down_by(down)));
            // (Less than nothing where it is not above the sample itself.)
            let sign = v.up_to(own);
            far.unlike_8(sign).sub_8(sign)
        };
        let two = |v: [U8x16; 2]| less(v[0], by.along).add_8(less(v[1], by.along));
        let four = |v: [U8x16; 4]| {
            let [a, b, c, d] = v.map(|v| less(v, by.beside));
            a.add_8(b).add_8(c.add_8(d))
        };
        let none = U8x16::all(0);
        let (mut one, mut other, mut step, mut further) = (none, none, none, none);
        if ALONG {
            (one, other) = (two(near[0]), two(near[1]));
        }
        if BESIDE {
            (step, further) = (four(far[0]), four(far[1]));
        }
        // Four times the first and twice the second, or three times both; and twice and once what is
        // beside it: half of all that, and what is left over.
        let beside = step.add_8(step).add_8(further);
        let both = one.add_8(other);
        let (twice, once) = match by.odd {
            true => (both, both.add_8(beside)),
            false => (both.add_8(one), beside),
        };
        let half = twice.add_8(once.down_signed::<1>());
        let left = once.and_8(U8x16::all(1));
        // The sum and eight, one less where it is below nothing, divided by sixteen.
        let below = half.down_signed::<7>().and_8(left.sub_8(U8x16::all(1)));
        let more = half.add_8(U8x16::all(4)).add_8(below).down_signed::<3>();
        let v = own.around_half().add_signed(more).around_half();
        if !(ALONG && BESIDE) {
            // (By one of them alone none leaves what those around it span.)
            return v;
        }
        let all = [near[0], near[1]].into_iter().flatten();
        let all = all.chain(far[0]).chain(far[1]);
        let (least, most) = all.fold((own, own), |(least, most), v| {
            (least.min_8(v), most.max_8(v))
        });
        v.max_8(least).min_8(most)
    }
}
impl Rung for u16 {
    type Many = I16x8;
    type Strength = Both<I16x8>;
    const MANY: usize = 8;
    #[inline(always)]
    fn gather<'a, const W: usize>(line: impl Fn(usize) -> &'a [u16; W]) -> I16x8 {
        let mut all = [0; 8];
        for (i, out) in all.chunks_exact_mut(W).enumerate() {
            out.copy_from_slice(line(i));
        }
        I16x8::of(all.map(|v: u16| v as i16))
    }
    #[inline(always)]
    fn spread<const W: usize>(v: I16x8, mut line: impl FnMut(usize, &[u16])) {
        let all = v.get().map(|v| v as u16);
        for (i, part) in all.chunks_exact(W).enumerate() {
            line(i, part);
        }
    }
    #[inline(always)]
    fn or(which: I16x8, one: I16x8, other: I16x8) -> I16x8 {
        which.choose(one, other)
    }
    #[inline(always)]
    fn evened<const ALONG: bool, const BESIDE: bool>(
        own: I16x8,
        near: [[I16x8; 2]; 2],
        far: [[I16x8; 4]; 2],
        by: &Both<I16x8>,
    ) -> I16x8 {
        let none = I16x8::all(0);
        let less = |v: I16x8, (most, down): (I16x8, u32)| {
            let far = v.away(own);
            let far = far.min(most.above(far.down_by(down)));
            v.less(own).choose(far.neg(), far)
        };
        let two = |v: [I16x8; 2]| less(v[0], by.along).add(less(v[1], by.along));
        let four = |v: [I16x8; 4]| {
            let [a, b, c, d] = v.map(|v| less(v, by.beside));
            a.add(b).add(c.add(d))
        };
        let (mut one, mut other, mut step, mut further) = (none, none, none, none);
        if ALONG {
            (one, other) = (two(near[0]), two(near[1]));
        }
        if BESIDE {
            (step, further) = (four(far[0]), four(far[1]));
        }
        let both = one.add(other);
        let along = match by.odd {
            true => both.add(both).add(both),
            false => both.add(one).add(both.add(one)),
        };
        let sum = along.add(step.add(step)).add(further);
        let below = sum.down::<15>();
        let v = own.add(sum.add(I16x8::all(8)).add(below).down::<4>());
        if !(ALONG && BESIDE) {
            return v;
        }
        let all = [near[0], near[1]].into_iter().flatten();
        let all = all.chain(far[0]).chain(far[1]);
        let (least, most) = all.fold((own, own), |(least, most), v| (least.min(v), most.max(v)));
        v.max(least).min(most)
    }
}

#[cfg(test)]
// (As the standard writes its loops.)
#[allow(clippy::needless_range_loop)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The direction as the standard finds it.
    fn found(from: &[u16], stride: usize, depth: u32) -> (usize, i32) {
        const PARTS: [i32; 9] = [0, 840, 420, 280, 210, 168, 140, 120, 105];
        let mut sums = [[0i32; 15]; 8];
        for i in 0..8 {
            for j in 0..8 {
                let v = (i32::from(from[i * stride + j]) >> (depth - 8)) - 128;
                sums[0][i + j] += v;
                sums[1][i + j / 2] += v;
                sums[2][i] += v;
                sums[3][3 + i - j / 2] += v;
                sums[4][7 + i - j] += v;
                sums[5][3 - i / 2 + j] += v;
                sums[6][j] += v;
                sums[7][i / 2 + j] += v;
            }
        }
        let mut cost = [0; 8];
        for i in 0..8 {
            cost[2] += sums[2][i] * sums[2][i];
            cost[6] += sums[6][i] * sums[6][i];
        }
        cost[2] *= PARTS[8];
        cost[6] *= PARTS[8];
        for way in [0, 4] {
            let of = &sums[way];
            for i in 0..7 {
                cost[way] += (of[i] * of[i] + of[14 - i] * of[14 - i]) * PARTS[i + 1];
            }
            cost[way] += of[7] * of[7] * PARTS[8];
        }
        for way in [1, 3, 5, 7] {
            let of = &sums[way];
            for j in 0..5 {
                cost[way] += of[3 + j] * of[3 + j];
            }
            cost[way] *= PARTS[8];
            for j in 0..3 {
                cost[way] += (of[j] * of[j] + of[10 - j] * of[10 - j]) * PARTS[2 * j + 2];
            }
        }
        let (mut best, mut way) = (0, 0);
        for i in 0..8 {
            if cost[i] > best {
                (best, way) = (cost[i], i);
            }
        }
        (way, (best - cost[(way + 4) & 7]) >> 10)
    }
    #[test]
    fn directions_are_those_of_the_book() {
        let mut rng = Rng(77);
        for round in 0..3000 {
            let depth = [8, 10, 12][round % 3];
            let (slope, off) = (rng.below(9) as i32 - 4, rng.below(200) as i32);
            let from: Vec<u16> = (0..8 * 11)
                .map(|i| {
                    let (x, y) = (i % 11, i / 11);
                    let v = match round % 4 {
                        0 => rng.below(256) as i32,
                        1 => [0, 255][rng.below(2)],
                        _ => off + (x * slope + y * (4 - slope.abs())) * 6 + rng.below(20) as i32,
                    };
                    (v.clamp(0, 255) << (depth - 8)) as u16
                })
                .collect();
            assert_eq!(direction(&from, 11, depth), found(&from, 11, depth));
            if depth == 8 {
                let small: Vec<u8> = from.iter().map(|v| *v as u8).collect();
                assert_eq!(direction(&small, 11, 8), found(&from, 11, 8));
            }
        }
    }
    /// Blocks as the standard filters them (7.15.3), sample by sample, wherever they lie.
    fn check<S: Rung>(depth: u32) {
        let mut rng = Rng(23);
        let up = depth - 8;
        const DIRECTIONS: [[[i32; 2]; 2]; 8] = [
            [[-1, 1], [-2, 2]],
            [[0, 1], [-1, 2]],
            [[0, 1], [0, 2]],
            [[0, 1], [1, 2]],
            [[1, 1], [2, 2]],
            [[1, 0], [2, 1]],
            [[1, 0], [2, 0]],
            [[1, 0], [2, -1]],
        ];
        for round in 0..4000 {
            let size = [[8, 8], [4, 4], [4, 8], [8, 4]][rng.below(4)];
            let spread = [4, 30, 255][rng.below(3)] << up;
            let stride = 17;
            let all: Vec<S> = (0..stride * 13)
                .map(|_| S::of(((100 << up) + rng.below(spread) as i32).min((1 << depth) - 1)))
                .collect();
            let at = 2 * stride + 3;
            let edge = |all: usize| if rng_edge(round, all) { 0 } else { 2 };
            let block = Block {
                all: &all,
                at,
                stride,
                size,
                before: [edge(1), edge(2)],
                after: [size[0] + edge(4), size[1] + edge(8)],
            };
            let by = Strength {
                along: (rng.below(16) as i32 * i32::from(rng.below(4) > 0)) << up,
                beside: [0, 1, 2, 4][rng.below(4)] << up,
                damping: 2 + rng.below(5) as u32 + up,
            };
            let way = rng.below(8);
            let mut out = vec![S::default(); 8 * 10];
            block.filter(&mut out, 10, way, by, depth);
            let constrain = |diff: i32, threshold: i32| {
                if threshold == 0 {
                    return 0;
                }
                let adjusted = by.damping.saturating_sub(threshold.ilog2());
                let v = (threshold - (diff.abs() >> adjusted)).clamp(0, diff.abs());
                if diff < 0 {
                    -v
                } else {
                    v
                }
            };
            for i in 0..size[1] as i32 {
                for j in 0..size[0] as i32 {
                    let get = |way: usize, k: usize, sign: i32| {
                        let [dy, dx] = DIRECTIONS[way & 7][k];
                        let (y, x) = (i + sign * dy, j + sign * dx);
                        let there = y >= -(block.before[1] as i32)
                            && x >= -(block.before[0] as i32)
                            && y < block.after[1] as i32
                            && x < block.after[0] as i32;
                        let at = at as i32 + y * stride as i32 + x;
                        there.then(|| all[at as usize].get())
                    };
                    let x = all[at + i as usize * stride + j as usize].get();
                    let (mut sum, mut least, mut most) = (0, x, x);
                    let taps = [[4, 2], [3, 3]][(by.along >> up & 1) as usize];
                    for k in 0..2 {
                        for sign in [-1, 1] {
                            if let Some(p) = get(way, k, sign) {
                                sum += taps[k] * constrain(p - x, by.along);
                                (least, most) = (least.min(p), most.max(p));
                            }
                            for off in [2, 6] {
                                if let Some(s) = get(way + off, k, sign) {
                                    sum += [2, 1][k] * constrain(s - x, by.beside);
                                    (least, most) = (least.min(s), most.max(s));
                                }
                            }
                        }
                    }
                    let right = (x + ((8 + sum - i32::from(sum < 0)) >> 4)).clamp(least, most);
                    let own = out[i as usize * 10 + j as usize].get();
                    assert_eq!(
                        own, right,
                        "{size:?} way {way} {by:?} at {j}, {i} of {depth}"
                    );
                }
            }
        }
    }
    fn rng_edge(round: usize, which: usize) -> bool {
        round % 3 == 0 && (round / 3) & which != 0
    }
    #[test]
    fn blocks_are_filtered_as_the_book_says() {
        check::<u8>(8);
        check::<u16>(10);
        check::<u16>(12);
    }
}
