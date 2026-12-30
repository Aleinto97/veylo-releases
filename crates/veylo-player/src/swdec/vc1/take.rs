//! Pieces of other pictures, taken from between their samples (8.3.6.5 of SMPTE ST 421).

use super::super::lanes::{I16x8, Times, U8x16};
use super::super::rows::{Rows, RowsMut};

/// Where a piece goes: the lines of what is made, from its first sample on; how far it is from one to the
/// next; how many lines it has; and whether it is the second one: then what is left is the mean of both.
pub(super) struct To<'a> {
    pub out: &'a mut [u8],
    pub stride: usize,
    pub high: usize,
    pub second: bool,
}
/// `W` samples of a line, 8 or 16 (or 4 of 8): what is written, and what was there.
#[inline(always)]
fn put<const W: usize, const SECOND: bool>(out: &mut [u8; W], v: [I16x8; 2]) {
    let mut line = [0; 16];
    let (first, second) = line.split_at_mut(8);
    first.copy_from_slice(&v[0].bytes());
    if W == 16 {
        second.copy_from_slice(&v[1].bytes());
    }
    if SECOND {
        let mut was = [0; 16];
        was[..W].copy_from_slice(out);
        line = U8x16::of(line).mean_8(U8x16::of(was)).get();
    }
    out.copy_from_slice(&line[..W]);
}
/// Adds eight samples from place `at` on, times `by`, or takes them away (`less`); and the eight after them, if
/// the piece has as many.
#[inline(always)]
fn more<const W: usize, const LESS: bool>(
    [one, other]: [I16x8; 2],
    line: &[u8],
    at: usize,
    by: Times,
) -> [I16x8; 2] {
    if W == 16 {
        let v = *line[at..].first_chunk().expect("sixteen");
        return match LESS {
            false => I16x8::add_bytes_twice([one, other], v, by),
            true => I16x8::sub_bytes_twice([one, other], v, by),
        };
    }
    let v = *line[at..].first_chunk().expect("eight at least");
    let one = match LESS {
        false => one.add_bytes(v, by),
        true => one.sub_bytes(v, by),
    };
    [one, one]
}

/// Samples as they are. `from`: `W` to a line.
pub(super) fn whole<const W: usize>((from, apart): (&[u8], usize), to: To) {
    let out = RowsMut::<u8, W>::new(to.out, to.stride, to.high);
    let lines = Rows::<u8, W>::new(from, apart, to.high).onto(out);
    match to.second {
        false => lines.for_each(|(line, out)| *out = *line),
        true => lines.for_each(|(line, out)| {
            let (mut one, mut other) = ([0; 16], [0; 16]);
            one[..W].copy_from_slice(line);
            other[..W].copy_from_slice(out);
            let mean = U8x16::of(one).mean_8(U8x16::of(other)).get();
            out.copy_from_slice(&mean[..W]);
        }),
    }
}

/// From between four samples, in quarters: of chroma, and of luma in some pictures. `from`: `L` samples to a
/// line, one more than the piece has, and one line more. `less`: what is in the middle is rounded down.
pub(super) fn linear<const W: usize, const L: usize>(
    from: (&[u8], usize),
    part: [usize; 2],
    less: bool,
    to: To,
) {
    match to.second {
        false => linear_way::<W, L, false>(from, part, less, to),
        true => linear_way::<W, L, true>(from, part, less, to),
    }
}
#[inline(never)]
fn linear_way<const W: usize, const L: usize, const SECOND: bool>(
    (from, apart): (&[u8], usize),
    [across, down]: [usize; 2],
    less: bool,
    to: To,
) {
    let by = |v: usize| I16x8::all(v as i16);
    let (right, left) = (Times::of(across as u8), Times::of(4 - across as u8));
    let (below, above) = (by(down), by(4 - down));
    let round = I16x8::all(8 - i16::from(less));
    let none = [I16x8::all(0); 2];
    let line = |line: &[u8; L]| {
        let sum = more::<W, false>(none, line, 0, left);
        more::<W, false>(sum, line, 1, right)
    };
    let mut lines = Rows::<u8, L>::new(from, apart, to.high + 1);
    let Some(mut over) = lines.next().map(line) else {
        return;
    };
    for (next, out) in lines.onto(RowsMut::<u8, W>::new(to.out, to.stride, to.high)) {
        let next = line(next);
        let v = [0, 1].map(|i| {
            let sum = over[i].mul(above).add(next[i].mul(below));
            sum.add(round).down::<4>()
        });
        over = next;
        put::<W, SECOND>(out, v);
    }
}

/// What samples between two are made of: of two before them and two after them, for each quarter.
const CUBIC: [[i16; 4]; 4] = [
    [0, 64, 0, 0],
    [-4, 53, 18, -3],
    [-1, 9, 9, -1],
    [-3, 18, 53, -4],
];
/// By how many bits the weights are more than one together.
const BITS: [u32; 4] = [6, 6, 4, 6];
/// From between sixteen samples, in quarters. `from`: `L` samples to a line, three more than the piece has:
/// one before it and two after it; and if it lies between lines, one line before it and two after it.
pub(super) fn cubic<const W: usize, const L: usize>(
    from: (&[u8], usize),
    part: [usize; 2],
    less: bool,
    to: To,
) {
    let way = match (part, to.second) {
        ([_, 0], false) => across::<W, L, false>,
        ([_, 0], true) => across::<W, L, true>,
        ([0, _], false) => down::<W, L, false>,
        ([0, _], true) => down::<W, L, true>,
        (_, false) => both::<W, L, false>,
        (_, true) => both::<W, L, true>,
    };
    way(from, part, less, to);
}
#[derive(Clone, Copy)]
struct Weights([I16x8; 4]);
/// How often each of four samples counts: the inner two are added, the outer two taken away.
#[derive(Clone, Copy)]
struct Often([Times; 4]);
impl Often {
    #[inline(always)]
    fn of(part: usize) -> Self {
        Self(CUBIC[part & 3].map(|v| Times::of(v.unsigned_abs() as u8)))
    }
    /// The sum of the four and of what is added to round it, of samples from place `at` of each line on.
    #[inline(always)]
    fn sum<const W: usize>(&self, lines: [(&[u8], usize); 4], round: I16x8) -> [I16x8; 2] {
        let ([a, b, c, d], by) = (lines, self.0);
        let sum = more::<W, false>([round; 2], b.0, b.1, by[1]);
        let sum = more::<W, false>(sum, c.0, c.1, by[2]);
        let sum = more::<W, true>(sum, a.0, a.1, by[0]);
        more::<W, true>(sum, d.0, d.1, by[3])
    }
}
impl Weights {
    #[inline(always)]
    fn of(part: usize) -> Self {
        Self(CUBIC[part & 3].map(|v: i16| I16x8::all(v)))
    }
    /// The sum of four, and what is added to round it.
    #[inline(always)]
    fn sum(&self, [a, b, c, d]: [I16x8; 4], round: I16x8) -> I16x8 {
        let by = &self.0;
        let one = round.add(b.mul(by[1])).add(c.mul(by[2]));
        one.add(a.mul(by[0])).add(d.mul(by[3]))
    }
}
#[inline(never)]
fn across<const W: usize, const L: usize, const SECOND: bool>(
    (from, apart): (&[u8], usize),
    [part, _]: [usize; 2],
    less: bool,
    to: To,
) {
    let (by, bits) = (Often::of(part), BITS[part & 3]);
    let round = I16x8::all((1 << (bits - 1)) - i16::from(less));
    let out = RowsMut::<u8, W>::new(to.out, to.stride, to.high);
    for (line, out) in Rows::<u8, L>::new(from, apart, to.high).onto(out) {
        let sums = by.sum::<W>([0, 1, 2, 3].map(|at| (&line[..], at)), round);
        put::<W, SECOND>(out, sums.map(|sum| sum.down_by(bits)));
    }
}
#[inline(never)]
fn down<const W: usize, const L: usize, const SECOND: bool>(
    (from, apart): (&[u8], usize),
    [_, part]: [usize; 2],
    less: bool,
    to: To,
) {
    let (by, bits) = (Often::of(part), BITS[part & 3]);
    // (Here it is rounded the other way.)
    let round = I16x8::all((1 << (bits - 1)) - 1 + i16::from(less));
    let mut lines = Rows::<u8, L>::new(from, apart, to.high + 3);
    let Some(mut near) = first_three(&mut lines) else {
        return;
    };
    for (next, out) in lines.onto(RowsMut::<u8, W>::new(to.out, to.stride, to.high)) {
        let [a, b, c] = near;
        let sums = by.sum::<W>([a, b, c, next].map(|line| (&line[..], 1)), round);
        near = [b, c, next];
        put::<W, SECOND>(out, sums.map(|sum| sum.down_by(bits)));
    }
}
fn first_three<T>(lines: &mut impl Iterator<Item = T>) -> Option<[T; 3]> {
    Some([lines.next()?, lines.next()?, lines.next()?])
}
#[inline(never)]
fn both<const W: usize, const L: usize, const SECOND: bool>(
    (from, apart): (&[u8], usize),
    [part, part_down]: [usize; 2],
    less: bool,
    to: To,
) {
    let (by, by_down) = (Weights::of(part), Often::of(part_down));
    // Down first, and only as far that seven bits are left for the other way. The numbers in between are
    // moved to lie around nothing: so 16 bits hold the sums of them, of which these 128 are missing then.
    let bits = BITS[part & 3] + BITS[part_down & 3] - 7;
    let round = I16x8::all((1 << (bits - 1)) - 1 + i16::from(less));
    let middle = I16x8::all(16_384 >> BITS[part & 3]);
    let last = I16x8::all(64 - i16::from(less));
    let mut lines = Rows::<u8, L>::new(from, apart, to.high + 3);
    let Some(mut near) = first_three(&mut lines) else {
        return;
    };
    for (next, out) in lines.onto(RowsMut::<u8, W>::new(to.out, to.stride, to.high)) {
        let [a, b, c] = near;
        let four = |at: usize| [a, b, c, next].map(|line| (&line[..], at));
        let settled = |sum: I16x8| sum.down_by(bits).sub(middle);
        let [first, second] = by_down.sum::<W>(four(0), round).map(settled);
        // (The last eight there are, of which the three behind the last whole eight count.)
        let [end, _] = by_down.sum::<8>(four(L - 8), round).map(settled);
        let end = end.slide::<3>(end);
        let of = |one: I16x8, other: I16x8| {
            let near = [
                one,
                one.slide::<7>(other),
                one.slide::<6>(other),
                one.slide::<5>(other),
            ];
            by.sum(near, last).down::<7>().add(I16x8::all(128))
        };
        let v = match W {
            16 => [of(first, second), of(second, end)],
            _ => {
                let v = of(first, end);
                [v, v]
            }
        };
        near = [b, c, next];
        put::<W, SECOND>(out, v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// 8.3.6.5.1 and 8.3.6.5.2, one sample after the other.
    fn right(at: impl Fn(i32, i32) -> i32, part: [usize; 2], less: i32, linear: bool) -> i32 {
        let [x, y] = part;
        if linear {
            let (x, y) = (x as i32, y as i32);
            let sum = (4 - x) * (4 - y) * at(0, 0)
                + x * (4 - y) * at(1, 0)
                + (4 - x) * y * at(0, 1)
                + x * y * at(1, 1);
            return (sum + 8 - less) >> 4;
        }
        const BY: [[i32; 4]; 4] = [
            [0, 1, 0, 0],
            [-4, 53, 18, -3],
            [-1, 9, 9, -1],
            [-3, 18, 53, -4],
        ];
        let sum = |by: usize, of: &dyn Fn(i32) -> i32| -> i32 {
            (0..4).map(|i| BY[by][i] * of(i as i32 - 1)).sum()
        };
        let shift = [0, 6, 4, 6];
        let v = match (x, y) {
            (0, 0) => at(0, 0),
            (x, 0) => (sum(x, &|i| at(i, 0)) + (1 << (shift[x] - 1)) - less) >> shift[x],
            (0, y) => (sum(y, &|i| at(0, i)) + (1 << (shift[y] - 1)) - 1 + less) >> shift[y],
            (x, y) => {
                let bits = [[0, 0, 0, 0], [0, 5, 3, 5], [0, 3, 1, 3], [0, 5, 3, 5]][x][y];
                let down = |i: i32| (sum(y, &|k| at(i, k)) + (1 << (bits - 1)) - 1 + less) >> bits;
                (sum(x, &down) + 64 - less) >> 7
            }
        };
        v.clamp(0, 255)
    }
    fn check<const W: usize, const L: usize, const M: usize>(rng: &mut Rng) {
        for round in 0..600 {
            // (Now and then nothing but the darkest and the brightest.)
            let sharp = round % 3 == 0;
            let of = |v: u64| {
                if sharp {
                    (v >> 9 & 1) as u8 * 255
                } else {
                    v as u8
                }
            };
            let from: Vec<u8> = (0..24 * 20).map(|_| of(rng.next())).collect();
            let was: Vec<u8> = (0..20 * 16).map(|_| rng.next() as u8).collect();
            let part = [rng.below(4), rng.below(4)];
            let high = [4, 8, 16][rng.below(3)];
            let (less, second) = (rng.next() & 1 > 0, rng.next() & 1 > 0);
            for straight in [false, true] {
                let mut out = was.clone();
                let to = To {
                    out: &mut out,
                    stride: 20,
                    high,
                    second,
                };
                let first = 24 + 1;
                match (straight, part) {
                    (true, _) => linear::<W, M>((&from[first..], 24), part, less, to),
                    (_, [0, 0]) => whole::<W>((&from[first..], 24), to),
                    (_, [_, 0]) => cubic::<W, L>((&from[first - 1..], 24), part, less, to),
                    _ => cubic::<W, L>((&from[first - 25..], 24), part, less, to),
                }
                for (i, out) in out.iter().enumerate() {
                    let (x, y) = (i % 20, i / 20);
                    let mut v = i32::from(was[i]);
                    if x < W && y < high {
                        let at = |k: i32, l: i32| {
                            let at = (first + y * 24 + x) as i32 + l * 24 + k;
                            i32::from(from[at as usize])
                        };
                        let made = right(at, part, i32::from(less), straight);
                        v = if second { (v + made + 1) >> 1 } else { made };
                    }
                    assert_eq!(
                        i32::from(*out),
                        v,
                        "{W}: {part:?} {less} {second} {straight}: {x} {y}"
                    );
                }
            }
        }
    }
    #[test]
    fn pieces_are_those_of_the_standard() {
        let mut rng = Rng(9);
        check::<16, 19, 17>(&mut rng);
        check::<8, 11, 9>(&mut rng);
    }
}
