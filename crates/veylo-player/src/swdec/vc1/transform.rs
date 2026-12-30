//! What the coefficients of a block come to (annex A of SMPTE ST 421): 8 x 8 numbers, made in one piece, in
//! halves, or in quarters, each of which has 4 or 8 to either side.

use super::super::lanes::{turned, I16x8};
use super::super::rows::RowsMut;
use super::header::Parts;

/// A block's coefficients, a column after the other. Those of its parts lie where the parts do.
pub(super) type Block = [i16; 64];

/// How far coefficients reach: all the bits that any of their places has.
pub(super) type Reach = u8;

/// The lines of a block; `reach`: if it is in one piece, how far its coefficients do. (The standard has numbers of 16 bits at every step, and so has this: what does not
/// fit is lost at the top, which no stream means.)
#[inline(always)]
pub(super) fn transformed(block: &Block, parts: Parts, reach: Reach) -> [I16x8; 8] {
    if parts == Parts::Whole && reach & 0b100_100 == 0 {
        return few(block, reach == 0);
    }
    let columns = block.as_chunks::<8>().0;
    let mut v: [I16x8; 8] = std::array::from_fn(|i| I16x8::of(columns[i]));
    let (four, four_down) = match parts {
        Parts::Whole => (false, false),
        Parts::Halves => (false, true),
        Parts::Beside => (true, false),
        Parts::Fours => (true, true),
    };
    let across = |v: I16x8| v.add(I16x8::all(4)).down::<3>();
    v = match four {
        false => eight(v).map(across),
        true => pair(v, |v| four_of(v).map(across)),
    };
    let v = turned(v);
    match four_down {
        false => eight_down(v),
        true => pair(v, four_down_of),
    }
}
/// The same of one that has coefficients only among the first four of its first four columns, or (`one`) none
/// but the first of all.
#[inline(always)]
fn few(block: &Block, one: bool) -> [I16x8; 8] {
    if one {
        let v = block[0].wrapping_mul(12).wrapping_add(4) >> 3;
        return [I16x8::all(v.wrapping_mul(6).wrapping_add(32) >> 6); 8];
    }
    let columns = block.as_chunks::<8>().0;
    let none = I16x8::all(0);
    let v = std::array::from_fn(|i| if i < 4 { I16x8::of(columns[i]) } else { none });
    let v = turned(eight(v).map(|v| v.add(I16x8::all(4)).down::<3>()));
    eight_down([v[0], v[1], v[2], v[3], none, none, none, none])
}
#[inline(always)]
fn times(v: I16x8, by: i16) -> I16x8 {
    v.mul(I16x8::all(by))
}
/// The first four by themselves, and the others.
#[inline(always)]
fn pair(v: [I16x8; 8], with: impl Fn([I16x8; 4]) -> [I16x8; 4]) -> [I16x8; 8] {
    let [a, b, c, d, e, f, g, h] = v;
    let ([a, b, c, d], [e, f, g, h]) = (with([a, b, c, d]), with([e, f, g, h]));
    [a, b, c, d, e, f, g, h]
}
/// Eight samples of eight coefficients, eight times.
#[inline(always)]
fn eight(v: [I16x8; 8]) -> [I16x8; 8] {
    let sum = times(v[0].add(v[4]), 12);
    let less = times(v[0].sub(v[4]), 12);
    let one = v[2].up::<4>().add(times(v[6], 6));
    let two = times(v[2], 6).sub(v[6].up::<4>());
    let even = [sum.add(one), less.add(two), less.sub(two), sum.sub(one)];
    let [a, b, c, d] = [v[1], v[3], v[5], v[7]];
    let odd = [
        a.up::<4>()
            .add(times(b, 15))
            .add(times(c, 9))
            .add(d.up::<2>()),
        times(a, 15)
            .sub(b.up::<2>())
            .sub(c.up::<4>())
            .sub(times(d, 9)),
        times(a, 9)
            .sub(b.up::<4>())
            .add(c.up::<2>())
            .add(times(d, 15)),
        a.up::<2>()
            .sub(times(b, 9))
            .add(times(c, 15))
            .sub(d.up::<4>()),
    ];
    both(even, odd)
}
#[inline(always)]
fn both(even: [I16x8; 4], odd: [I16x8; 4]) -> [I16x8; 8] {
    std::array::from_fn(|i| match i {
        0..4 => even[i].add(odd[i]),
        _ => even[7 - i].sub(odd[7 - i]),
    })
}
/// The second time over: the sum plus 64, and one more in the lower half, divided by 128. With half of each
/// product 16 bits are enough for it; where a half is lost it is put back by the sum of those that lack it.
#[inline(always)]
fn eight_down(v: [I16x8; 8]) -> [I16x8; 8] {
    let sum = times(v[0].add(v[4]), 6);
    let less = times(v[0].sub(v[4]), 6);
    let one = v[2].up::<3>().add(times(v[6], 3));
    let two = times(v[2], 3).sub(v[6].up::<3>());
    let even = [sum.add(one), less.add(two), less.sub(two), sum.sub(one)];
    let even = even.map(|v| v.add(I16x8::all(32)));
    let [a, b, c, d] = [v[1], v[3], v[5], v[7]];
    let odd = [
        a.up::<3>()
            .add(times(b, 7))
            .add(c.up::<2>())
            .add(d.up::<1>())
            .add(b.add(c).down::<1>()),
        times(a, 7)
            .sub(b.up::<1>())
            .sub(c.up::<3>())
            .sub(d.up::<2>())
            .add(a.sub(d).down::<1>()),
        a.up::<2>()
            .sub(b.up::<3>())
            .add(c.up::<1>())
            .add(times(d, 7))
            .add(a.add(d).down::<1>()),
        a.up::<1>()
            .sub(b.up::<2>())
            .add(times(c, 7))
            .sub(d.up::<3>())
            .add(c.sub(b).down::<1>()),
    ];
    both(even, odd).map(|v| v.down::<6>())
}
/// Four of four.
#[inline(always)]
fn four_of([a, b, c, d]: [I16x8; 4]) -> [I16x8; 4] {
    let (sum, less) = (times(a.add(c), 17), times(a.sub(c), 17));
    let one = times(b, 22).add(times(d, 10));
    let two = times(b, 10).sub(times(d, 22));
    [sum.add(one), less.add(two), less.sub(two), sum.sub(one)]
}
#[inline(always)]
fn four_down_of([a, b, c, d]: [I16x8; 4]) -> [I16x8; 4] {
    let half = |v: I16x8| v.up::<3>().add(v.down::<1>()).add(I16x8::all(32));
    let (sum, less) = (half(a.add(c)), half(a.sub(c)));
    let one = times(b, 11).add(times(d, 5));
    let two = times(b, 5).sub(times(d, 11));
    [sum.add(one), less.add(two), less.sub(two), sum.sub(one)].map(|v| v.down::<6>())
}

/// Adds the lines of a block to what is there.
#[inline(always)]
pub(super) fn add(lines: [I16x8; 8], out: &mut [u8], stride: usize) {
    for (line, out) in lines.into_iter().zip(RowsMut::<u8, 8>::new(out, stride, 8)) {
        *out = I16x8::of_bytes(*out).add_most(line).bytes();
    }
}
/// Writes them there, with so much added to each number.
#[inline(always)]
pub(super) fn put(lines: [I16x8; 8], more: i16, out: &mut [u8], stride: usize) {
    for (line, out) in lines.into_iter().zip(RowsMut::<u8, 8>::new(out, stride, 8)) {
        *out = line.add_most(I16x8::all(more)).bytes();
    }
}

#[cfg(test)]
const EIGHT: [[i32; 8]; 8] = [
    [12, 12, 12, 12, 12, 12, 12, 12],
    [16, 15, 9, 4, -4, -9, -15, -16],
    [16, 6, -6, -16, -16, -6, 6, 16],
    [15, -4, -16, -9, 9, 16, 4, -15],
    [12, -12, -12, 12, 12, -12, -12, 12],
    [9, -16, 4, 15, -15, -4, 16, -9],
    [6, -16, 16, -6, -6, 16, -16, 6],
    [4, -9, 15, -16, 16, -15, 9, -4],
];
#[cfg(test)]
const FOUR: [[i32; 4]; 4] = [
    [17, 17, 17, 17],
    [22, 10, -10, -22],
    [17, -17, -17, 17],
    [10, -22, 22, -10],
];
#[cfg(test)]
/// Figure 159, one number after the other.
fn right(
    block: &Block,
    x: usize,
    y: usize,
    wide: usize,
    high: usize,
) -> (Vec<Vec<i32>>, Vec<Vec<i32>>) {
    let by = |size: usize, i: usize, j: usize| match size {
        8 => EIGHT[i][j],
        _ => FOUR[i][j],
    };
    let lines: Vec<Vec<i32>> = (0..high)
        .map(|line| {
            let sum = |j: usize| -> i32 {
                let of = |i: usize| i32::from(block[(x + i) * 8 + y + line]) * by(wide, i, j);
                (0..wide).map(of).sum()
            };
            (0..wide).map(|j| (sum(j) + 4) >> 3).collect()
        })
        .collect();
    let made = (0..high)
        .map(|j| {
            let more = i32::from(high == 8 && j > 3);
            let sum = |k: usize| (0..high).map(|i| lines[i][k] * by(high, i, j)).sum::<i32>();
            (0..wide).map(|k| (sum(k) + more + 64) >> 7).collect()
        })
        .collect();
    (lines, made)
}
/// Whether a block has no numbers but those that the standard says there are: no stream means others, and
/// what becomes of them is nobody's business.
#[cfg(test)]
pub(super) fn fits(block: &Block, parts: Parts) -> bool {
    let wide = if matches!(parts, Parts::Whole | Parts::Halves) {
        8
    } else {
        4
    };
    let high = if matches!(parts, Parts::Whole | Parts::Beside) {
        8
    } else {
        4
    };
    let within = |lines: &[Vec<i32>], most: i32| {
        let mut all = lines.iter().flatten();
        all.all(|v| (-most..most).contains(v))
    };
    block.iter().all(|v| (-2048..2048).contains(v))
        && (0..64 / (wide * high)).all(|i| {
            let (x, y) = (i % (8 / wide) * wide, i / (8 / wide) * high);
            let (between, made) = right(block, x, y, wide, high);
            within(&between, 4096) && within(&made, 512)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// Blocks are what the standard says, in whatever parts they come.
    #[test]
    fn blocks_are_those_of_the_standard() {
        let mut rng = Rng(5);
        for round in 0..4000 {
            let mut block = [0; 64];
            for _ in 0..1 + rng.next() % 12 {
                let large = [2000, 300, 40][round % 3];
                let v = (rng.next() % (2 * large + 1)) as i32 - large as i32;
                // (No more than what the standard has its numbers fit into.)
                let within = [63, 0b011_011, 0][round / 3 % 3];
                block[rng.next() as usize & within] = (v / 4) as i16;
            }
            let places = (0u8..64).filter(|i| block[usize::from(*i)] != 0);
            let reach = places.fold(0, |all, place| all | place);
            for parts in [Parts::Whole, Parts::Halves, Parts::Beside, Parts::Fours] {
                let made = transformed(&block, parts, reach).map(|line| line.get());
                let wide = if matches!(parts, Parts::Whole | Parts::Halves) {
                    8
                } else {
                    4
                };
                let high = if matches!(parts, Parts::Whole | Parts::Beside) {
                    8
                } else {
                    4
                };
                for (x, y) in (0..8 / wide).flat_map(|x| (0..8 / high).map(move |y| (x, y))) {
                    let (x, y) = (x * wide, y * high);
                    let (_, right) = right(&block, x, y, wide, high);
                    if right.iter().flatten().any(|v| v.abs() > 511) {
                        continue;
                    }
                    for (i, line) in right.iter().enumerate() {
                        let made: Vec<_> = made[y + i][x..x + wide]
                            .iter()
                            .map(|v| i32::from(*v))
                            .collect();
                        assert_eq!(&made, line, "{parts:?} {x} {y} {i}");
                    }
                }
            }
        }
    }
}
