//! The samples across an edge, smoothed (8.7.2.3 and 8.7.2.4), sixteen places beside each other at once: in as
//! many bytes, or in twice eight numbers where samples have more bits.

use super::super::lanes::{I16x8, U8x16};
use super::super::smooth::{halves, Deep, Row, Smoothed};
use super::inter::Between;
use super::residual::Transformed;

/// What an edge of a plane is smoothed with. (With more than 8 bits to a sample all three numbers stand for as
/// many times more.)
#[derive(Clone, Copy)]
pub(super) struct Filter {
    /// As the edge of an intra macroblock.
    pub strong: bool,
    /// How far a sample may be moved, by the four parts of the edge; -1 for not at all.
    pub limits: [i8; 4],
    /// By how much the samples at the edge differ at least where it is one of the picture, and those beside them
    /// from these.
    pub alpha: u8,
    pub beta: u8,
    /// The bits of a sample.
    pub depth: u32,
}
impl Filter {
    #[inline(always)]
    fn deeper(&self, v: u8) -> i32 {
        i32::from(v) << (self.depth - 8)
    }
    /// The largest sample.
    #[inline(always)]
    fn top(&self) -> i32 {
        (1 << self.depth) - 1
    }
}

/// The same for each of sixteen places.
struct Limits<R> {
    /// The most by which the samples may differ.
    alpha: R,
    beta: R,
    /// How far a sample may be moved, and where at all.
    most: R,
    on: R,
}
impl<R: Places> Limits<R> {
    /// Along luma each part of the edge has four places.
    #[inline(always)]
    fn of_one(filter: &Filter) -> Self {
        let [most, on] = R::limits(filter.limits, filter.depth);
        Self {
            alpha: R::all(filter.deeper(filter.alpha) - 1),
            beta: R::all(filter.deeper(filter.beta) - 1),
            most,
            on,
        }
    }
    /// Along the two planes of chroma, eight places of each, it has two.
    #[inline(always)]
    fn of_two([one, two]: &[Filter; 2]) -> Self {
        let ([a, b, c, d], [e, f, g, h]) = (one.limits, two.limits);
        let [most, on] = R::two_limits([a, b, c, d, e, f, g, h], one.depth);
        Self {
            alpha: R::two(one.deeper(one.alpha) - 1, two.deeper(two.alpha) - 1),
            beta: R::two(one.deeper(one.beta) - 1, two.deeper(two.beta) - 1),
            most,
            on,
        }
    }
    /// Where the edge is one of coding and not of the picture.
    #[inline(always)]
    fn near(&self, [p1, p0, q0, q1]: [R; 4]) -> R {
        let across = p0.apart(q0).up_to(self.alpha);
        let before = p1.apart(p0).up_to(self.beta);
        let behind = q1.apart(q0).up_to(self.beta);
        across.both(before).both(behind).both(self.on)
    }
}

/// Sixteen places, and what else the filter reckons with.
pub(super) trait Places: Row {
    fn all(v: i32) -> Self;
    /// One number eight times, and then the other.
    fn two(one: i32, other: i32) -> Self;
    /// Each number four times, as one of samples of `depth` bits; and all ones where it is not below nothing.
    fn limits(v: [i8; 4], depth: u32) -> [Self; 2];
    /// The same with each twice.
    fn two_limits(v: [i8; 8], depth: u32) -> [Self; 2];
    /// The mean of two, rounded up, or down.
    fn mean(self, other: Self) -> Self;
    fn mean_down(self, other: Self) -> Self;
    /// One more where `which` is all ones.
    fn one_more(self, which: Self) -> Self;
    /// The two samples at the edge, moved towards each other by no more than `most`, where `on`.
    fn moved(around: [Self; 4], most: Self, on: Self, top: i32) -> [Self; 2];
    /// The mean of `far` and of the middle between two others, rounded up first and then down, but no farther
    /// than `most` from `own`.
    fn towards(own: Self, far: Self, between: [Self; 2], most: Self) -> Self;
    /// Of the side `p` of an edge that is smoothed the most, from the edge on (p0 to p3): what its first three
    /// samples become.
    fn deep(p: [Self; 4], q: [Self; 2]) -> [Self; 3];
    /// And only the first one, where less is enough.
    fn shallow(p: [Self; 2], q1: Self) -> Self;
}
impl Places for U8x16 {
    #[inline(always)]
    fn all(v: i32) -> Self {
        Self::all(v as u8)
    }
    #[inline(always)]
    fn two(one: i32, other: i32) -> Self {
        Self::halves([&[one as u8; 8], &[other as u8; 8]])
    }
    #[inline(always)]
    fn limits(v: [i8; 4], _: u32) -> [Self; 2] {
        let v = Self::fours(v.map(|v| v as u8), 8);
        [v, v.up_to(Self::all(127))]
    }
    #[inline(always)]
    fn two_limits(v: [i8; 8], _: u32) -> [Self; 2] {
        let v = v.map(|v| v as u8);
        let v = Self::halves([&v, &v]);
        let v = v.mix_low_8(v);
        [v, v.up_to(Self::all(127))]
    }
    #[inline(always)]
    fn mean(self, other: Self) -> Self {
        self.mean_8(other)
    }
    #[inline(always)]
    fn mean_down(self, other: Self) -> Self {
        self.mean_down_8(other)
    }
    #[inline(always)]
    fn one_more(self, which: Self) -> Self {
        self.sub_8(which)
    }
    #[inline(always)]
    fn moved([p1, p0, q0, q1]: [Self; 4], most: Self, on: Self, _: i32) -> [Self; 2] {
        // Of `(4 a + b + 4) / 8` a half of `a + (b + 4) / 4` is left, all rounded down. (Where 8 bits do not hold
        // what the samples differ by, it is more than `most` either way.)
        let [p1, p0, q0, q1] = [p1, p0, q0, q1].map(Self::around_half);
        let beside = p1
            .sub_signed(q1)
            .add_signed(Self::all(4))
            .down_signed::<2>();
        let by = q0.sub_signed(p0).half_sum(beside).around_half();
        let half = Self::all(128);
        let by = by.max_8(half.sub_8(most)).min_8(half.add_8(most));
        let by = by.around_half().and_8(on);
        [p0.add_signed(by), q0.sub_signed(by)].map(Self::around_half)
    }
    #[inline(always)]
    fn towards(own: Self, far: Self, [a, b]: [Self; 2], most: Self) -> Self {
        let new = far.mean_down_8(a.mean_8(b));
        new.max_8(own.above_8(most)).min_8(own.add_most_8(most))
    }
    #[inline(always)]
    fn deep([p0, p1, p2, p3]: [Self; 4], [q0, q1]: [Self; 2]) -> [Self; 3] {
        let (edge, far) = (p0.wide_sums(q0), p2.wide_sums(p1));
        let (beside, last) = (p1.wide_sums(q1), p3.wide_sums(p2));
        let made = [0, 1].map(|h| deep_sums(edge[h], far[h], beside[h], last[h]));
        [
            Self::halves([
                &made[0][0].rounded_bytes::<3>(),
                &made[1][0].rounded_bytes::<3>(),
            ]),
            Self::halves([
                &made[0][1].rounded_bytes::<2>(),
                &made[1][1].rounded_bytes::<2>(),
            ]),
            Self::halves([
                &made[0][2].rounded_bytes::<3>(),
                &made[1][2].rounded_bytes::<3>(),
            ]),
        ]
    }
    #[inline(always)]
    fn shallow([p0, p1]: [Self; 2], q1: Self) -> Self {
        let (one, other) = (p1.wide_sums(q1), p1.wide_sums(p0));
        let made = [0, 1].map(|h| one[h].add(other[h]).rounded_bytes::<2>());
        Self::halves([&made[0], &made[1]])
    }
}
/// Eight times the sample at the edge, four times the one before it, and eight times the one before that; from
/// the sums of the two at the edge, of the two before them, of the two beside them, and of the last two.
#[inline(always)]
fn deep_sums(edge: I16x8, far: I16x8, beside: I16x8, last: I16x8) -> [I16x8; 3] {
    let both = edge.add(far);
    [both.add(edge).add(beside), both, both.add(last.add(last))]
}

impl Places for Deep {
    #[inline(always)]
    fn all(v: i32) -> Self {
        Self([I16x8::all(v as i16); 2])
    }
    #[inline(always)]
    fn two(one: i32, other: i32) -> Self {
        Self([I16x8::all(one as i16), I16x8::all(other as i16)])
    }
    #[inline(always)]
    fn limits([a, b, c, d]: [i8; 4], depth: u32) -> [Self; 2] {
        Self::two_limits([a, a, b, b, c, c, d, d], depth)
    }
    #[inline(always)]
    fn two_limits(v: [i8; 8], depth: u32) -> [Self; 2] {
        let v = I16x8::of(v.map(|v| i16::from(v) << (depth - 8)));
        let on = I16x8::all(0).not_above(v);
        let spread = |v: I16x8| Self([v.mix_low(v), v.mix_high(v)]);
        [spread(v), spread(on)]
    }
    #[inline(always)]
    fn mean(self, other: Self) -> Self {
        Self(halves!(|h| self.0[h].mean(other.0[h])))
    }
    #[inline(always)]
    fn mean_down(self, other: Self) -> Self {
        Self(halves!(|h| self.0[h].add(other.0[h]).down_unsigned::<1>()))
    }
    #[inline(always)]
    fn one_more(self, which: Self) -> Self {
        Self(halves!(|h| self.0[h].sub(which.0[h])))
    }
    #[inline(always)]
    fn moved([p1, p0, q0, q1]: [Self; 4], most: Self, on: Self, top: i32) -> [Self; 2] {
        let made = halves!(|h| {
            let [p1, p0, q0, q1, most] = [p1.0[h], p0.0[h], q0.0[h], q1.0[h], most.0[h]];
            let by = q0.sub(p0).up::<2>().add(p1.sub(q1)).add(I16x8::all(4));
            let by = by.down::<3>().within(most.neg(), most).and(on.0[h]);
            let (least, most) = (I16x8::all(0), I16x8::all(top as i16));
            [
                p0.add(by).within(least, most),
                q0.sub(by).within(least, most),
            ]
        });
        Self::of_halves(made)
    }
    #[inline(always)]
    fn towards(own: Self, far: Self, [a, b]: [Self; 2], most: Self) -> Self {
        Self(halves!(|h| {
            let new = far.0[h].add(a.0[h].mean(b.0[h])).down_unsigned::<1>();
            new.within(own.0[h].sub(most.0[h]), own.0[h].add(most.0[h]))
        }))
    }
    #[inline(always)]
    fn deep([p0, p1, p2, p3]: [Self; 4], [q0, q1]: [Self; 2]) -> [Self; 3] {
        let made = halves!(|h| {
            let ([p0, p1, p2], [p3, q0, q1]) =
                ([p0.0[h], p1.0[h], p2.0[h]], [p3.0[h], q0.0[h], q1.0[h]]);
            let sums = deep_sums(p0.add(q0), p2.add(p1), p1.add(q1), p3.add(p2));
            [
                sums[0].add(I16x8::all(4)).down_unsigned::<3>(),
                sums[1].add(I16x8::all(2)).down_unsigned::<2>(),
                sums[2].add(I16x8::all(4)).down_unsigned::<3>(),
            ]
        });
        Self::of_halves(made)
    }
    #[inline(always)]
    fn shallow([p0, p1]: [Self; 2], q1: Self) -> Self {
        Self(halves!(|h| {
            let sum = p1.0[h].add(q1.0[h]).add(p1.0[h]).add(p0.0[h]);
            sum.add(I16x8::all(2)).down_unsigned::<2>()
        }))
    }
}

/// The samples of a picture, of 8 bits or more: whose edges are smoothed, and between which others lie.
pub(super) trait Samples: Smoothed<Row: Places> + Between + Transformed {}
impl<S: Smoothed<Row: Places> + Between + Transformed> Samples for S {}

/// Luma, or chroma that is made like it: the samples from three before the edge to three behind it become what is
/// given back; those outside them count, but stay. `None`: all stay as they are.
#[inline(always)]
pub(super) fn luma<S: Samples>(v: &[S::Row; 8], filter: &Filter) -> Option<[S::Row; 6]> {
    if !S::SMALL && filter.depth > 12 {
        return slowly::<S, 8, 6>(v, |v| one_by_one(v, filter));
    }
    let [p3, p2, p1, p0, q0, q1, q2, q3] = *v;
    let limits = Limits::<S::Row>::of_one(filter);
    let near = limits.near([p1, p0, q0, q1]);
    if !near.any() {
        return None;
    }
    let flat = [(p2, p0), (q2, q0)].map(|(a, b)| a.apart(b).up_to(limits.beta).both(near));
    if filter.strong {
        let small = p0
            .apart(q0)
            .up_to(S::Row::all((filter.deeper(filter.alpha) >> 2) + 1));
        let side = |p: [S::Row; 4], q: [S::Row; 2], flat: S::Row| {
            let little = near.choose(S::Row::shallow([p[0], p[1]], q[1]), p[0]);
            let deep = flat.both(small);
            if !deep.any() {
                return [little, p[1], p[2]];
            }
            let [a, b, c] = S::Row::deep(p, q);
            [
                deep.choose(a, little),
                deep.choose(b, p[1]),
                deep.choose(c, p[2]),
            ]
        };
        let [c, b, a] = side([p0, p1, p2, p3], [q0, q1], flat[0]);
        let [d, e, f] = side([q0, q1, q2, q3], [p0, p1], flat[1]);
        return Some([a, b, c, d, e, f]);
    }
    let most = limits.most.one_more(flat[0]).one_more(flat[1]);
    let [new_p0, new_q0] = S::Row::moved([p1, p0, q0, q1], most, near, filter.top());
    let outer = |own: S::Row, far: S::Row, flat: S::Row| {
        flat.choose(S::Row::towards(own, far, [p0, q0], limits.most), own)
    };
    Some([
        p2,
        outer(p1, p2, flat[0]),
        new_p0,
        new_q0,
        outer(q1, q2, flat[1]),
        q2,
    ])
}

/// Chroma: two samples before the edge and two behind it, eight places of either plane; the two at the edge
/// become what is given back.
#[inline(always)]
pub(super) fn chroma<S: Samples>(v: &[S::Row; 4], filters: &[Filter; 2]) -> Option<[S::Row; 2]> {
    if !S::SMALL && filters[0].depth > 12 {
        let both = |v: &mut [[i32; 16]; 8]| {
            for (i, filter) in filters.iter().enumerate() {
                two_by_two(v, i, filter);
            }
        };
        let v = [v[0], v[0], v[0], v[1], v[2], v[3], v[3], v[3]];
        return slowly::<S, 8, 6>(&v, both).map(|v| [v[2], v[3]]);
    }
    let [p1, p0, q0, q1] = *v;
    let limits = Limits::<S::Row>::of_two(filters);
    let near = limits.near([p1, p0, q0, q1]);
    if !near.any() {
        return None;
    }
    if filters[0].strong {
        return Some([
            near.choose(S::Row::shallow([p0, p1], q1), p0),
            near.choose(S::Row::shallow([q0, q1], p1), q0),
        ]);
    }
    let most = limits.most.one_more(limits.on);
    Some(S::Row::moved(*v, most, near, filters[0].top()))
}

/// Samples of more than 12 bits, which 16 do not hold the sums of. (No film has them.)
#[cold]
fn slowly<S: Samples, const L: usize, const OUT: usize>(
    v: &[S::Row; L],
    with: impl Fn(&mut [[i32; 16]; L]),
) -> Option<[S::Row; OUT]> {
    let mut all = v.map(|row| S::out(row).map(S::get));
    with(&mut all);
    Some(std::array::from_fn(|i| S::row(&all[i + 1].map(S::of))))
}
/// The same as the standard writes it.
fn one_by_one(v: &mut [[i32; 16]; 8], filter: &Filter) {
    for x in 0..16 {
        let old = v.map(|line| line[x]);
        let new = place(old, filter, filter.limits[x / 4], true);
        for (line, new) in v.iter_mut().zip(new) {
            line[x] = new;
        }
    }
}
fn two_by_two(v: &mut [[i32; 16]; 8], plane: usize, filter: &Filter) {
    for x in 0..8 {
        let old = v.map(|line| line[plane * 8 + x]);
        let new = place(old, filter, filter.limits[x / 2], false);
        for (line, new) in v.iter_mut().zip(new) {
            line[plane * 8 + x] = new;
        }
    }
}
/// One place, from p3 to q3.
fn place(v: [i32; 8], filter: &Filter, limit: i8, luma: bool) -> [i32; 8] {
    let [p3, p2, p1, p0, q0, q1, q2, q3] = v;
    let (alpha, beta) = (filter.deeper(filter.alpha), filter.deeper(filter.beta));
    let (top, limit) = (filter.top(), i32::from(limit) << (filter.depth - 8));
    let near = (p0 - q0).abs() < alpha && (p1 - p0).abs() < beta && (q1 - q0).abs() < beta;
    if !near || limit < 0 {
        return v;
    }
    let flat = [(p2 - p0).abs() < beta, (q2 - q0).abs() < beta];
    if filter.strong {
        let small = (p0 - q0).abs() < (alpha >> 2) + 2;
        let side = |[p0, p1, p2, p3]: [i32; 4], [q0, q1]: [i32; 2], flat: bool| {
            if luma && small && flat {
                [
                    (p2 + 2 * p1 + 2 * p0 + 2 * q0 + q1 + 4) >> 3,
                    (p2 + p1 + p0 + q0 + 2) >> 2,
                    (2 * p3 + 3 * p2 + p1 + p0 + q0 + 4) >> 3,
                ]
            } else {
                [(2 * p1 + p0 + q1 + 2) >> 2, p1, p2]
            }
        };
        let [c, b, a] = side([p0, p1, p2, p3], [q0, q1], flat[0]);
        let [d, e, f] = side([q0, q1, q2, q3], [p0, p1], flat[1]);
        return [p3, a, b, c, d, e, f, q3];
    }
    let most = match luma {
        true => limit + i32::from(flat[0]) + i32::from(flat[1]),
        false => limit + 1,
    };
    let by = (((q0 - p0) * 4 + p1 - q1 + 4) >> 3).clamp(-most, most);
    let outer = |own: i32, far: i32, flat: bool| {
        let by = (far + ((p0 + q0 + 1) >> 1) - 2 * own) >> 1;
        own + if luma && flat {
            by.clamp(-limit, limit)
        } else {
            0
        }
    };
    [
        p3,
        p2,
        outer(p1, p2, flat[0]),
        (p0 + by).clamp(0, top),
        (q0 - by).clamp(0, top),
        outer(q1, q2, flat[1]),
        q2,
        q3,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Sixteen at once are as one after the other, whatever the samples and the strength.
    #[test]
    fn many_places_are_as_each_by_itself() {
        fn check<S: Samples>(rng: &mut Rng, depth: u32) {
            let up = depth - 8;
            let top = (1 << depth) - 1;
            for turn in 0..6000 {
                // Mostly samples near each other, as they are around an edge; and some that are anything.
                let wide = [6, 40, 300][turn % 3] << up;
                let base = rng.below(1 << depth) as i32;
                let v: [[i32; 16]; 8] = std::array::from_fn(|_| {
                    std::array::from_fn(|_| {
                        let v = base + rng.below(2 * wide) as i32 - wide as i32;
                        v.clamp(0, top)
                    })
                });
                let mut one = || Filter {
                    strong: turn % 5 == 0,
                    limits: std::array::from_fn(|_| rng.below(27) as i8 - 1),
                    alpha: 1 + rng.below(255) as u8,
                    beta: 1 + rng.below(18) as u8,
                    depth,
                };
                let filters = [one(), one()];
                let rows = v.map(|line| S::row(&line.map(S::of)));
                let out = |row: S::Row| S::out(row).map(S::get);
                let mut want = v;
                one_by_one(&mut want, &filters[0]);
                let got = match luma::<S>(&rows, &filters[0]) {
                    Some(new) => new.map(out),
                    None => std::array::from_fn(|i| v[i + 1]),
                };
                assert_eq!(got[..], want[1..7], "{depth} bits, {turn}");
                let mut want = v;
                for (i, filter) in filters.iter().enumerate() {
                    two_by_two(&mut want, i, filter);
                }
                let four = [rows[2], rows[3], rows[4], rows[5]];
                let got = match chroma::<S>(&four, &filters) {
                    Some(new) => new.map(out),
                    None => [v[3], v[4]],
                };
                assert_eq!(got[..], want[3..5], "chroma, {depth} bits, {turn}");
            }
        }
        let mut rng = Rng(7);
        check::<u8>(&mut rng, 8);
        for depth in [9, 10, 12, 14] {
            check::<u16>(&mut rng, depth);
        }
    }
}
