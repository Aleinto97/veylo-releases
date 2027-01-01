//! What a picture lost is brought back at the end (7.17), unit by unit: by a filter down and one across
//! that the stream tells, or by how even the samples around each are.

use super::super::bands::Sample;
use super::super::kit::widest;
use super::super::lanes::{for_each_of, I16x8, I32x4, Pair, U8x16};
use super::super::rows::{Rows, RowsMut};
use super::inter::in_turn;
use super::read::Restored;

/// How many samples around a stretch are looked at, and the most lines it has.
pub(super) const AROUND: usize = 3;
pub(super) const LINES: usize = 64;
/// It is worked out in strips of so many samples: what is needed of one stays in the processor's
/// nearest cache.
const STRIP: usize = 64;
/// Numbers for a strip, and one more on every side.
type Around = [[i32; STRIP + 2]; LINES + 2];

/// Room to work in, kept from one stretch to the next: what is in it is nobody's.
pub(super) struct Work<S> {
    /// Lines that went through the filter across.
    rows: Box<[[i16; STRIP]; LINES + 2 * AROUND]>,
    /// Of the filters by what is around: how much a sample itself counts, and what is added.
    own: Box<Around>,
    more: Box<Around>,
    /// What either of the two comes to.
    even: [Box<[[i32; STRIP]; LINES]>; 2],
    out: Box<[[S; STRIP]; LINES]>,
}
impl<S: Sample> Default for Work<S> {
    fn default() -> Self {
        let even = || Box::new([[0; STRIP]; LINES]);
        Self {
            rows: Box::new([[0; STRIP]; LINES + 2 * AROUND]),
            own: Box::new([[0; STRIP + 2]; LINES + 2]),
            more: Box::new([[0; STRIP + 2]; LINES + 2]),
            even: [even(), even()],
            out: Box::new([[S::default(); STRIP]; LINES]),
        }
    }
}

/// What samples of 8 bits and of more do each in their way.
pub(super) trait Restore: Sample {
    /// Each line through the filter across: three weights, the same from either side, and what is left
    /// of 128 for the middle one. `ALL`: the first is not nothing.
    fn weigh_across<const ALL: bool>(
        lines: Rows<Self, { STRIP + 8 }>,
        out: &mut [[i16; STRIP]],
        long: usize,
        by: [i16; 3],
        depth: u32,
    );
    /// Numbers that are less by half the largest sample and one: the nearest samples.
    fn above_middle(v: [I16x8; 2], top: I16x8) -> [[Self; 8]; 2];
}
impl Restore for u8 {
    #[inline(always)]
    fn weigh_across<const ALL: bool>(
        lines: Rows<u8, { STRIP + 8 }>,
        out: &mut [[i16; STRIP]],
        long: usize,
        by: [i16; 3],
        _: u32,
    ) {
        // The one in the middle counts 128, and less by twice what the others do: that is a number of
        // its own, and without it no sum is too large for 16 bits. What is on the way is cut off at
        // both ends, just where the sum of the two would be.
        let [a, b, c] = by.map(I16x8::all);
        let rest = I16x8::all(-2 * (by[0] + by[1] + by[2]));
        let (middle, half) = (I16x8::all(128), I16x8::all(4));
        for (line, out) in lines.zip(out) {
            let out = out.as_chunks_mut::<16>().0;
            for (i, out) in out.iter_mut().enumerate().take(long / 16) {
                let at = |k: usize| U8x16::of(*line[i * 16 + k..].first_chunk().expect("as many"));
                let two = |k: usize| at(k).wide_sums(at(6 - k));
                let (next, inner, own) = (two(1), two(2), at(3).wide());
                let outer = if ALL { two(0) } else { own };
                for (e, out) in out.as_chunks_mut::<8>().0.iter_mut().enumerate() {
                    let mut sum = half.add(next[e].mul(b)).add(inner[e].mul(c));
                    if ALL {
                        sum = sum.add(outer[e].mul(a));
                    }
                    let sum = sum.add(own[e].mul(rest));
                    let own = own[e].sub(middle).up::<7>();
                    *out = sum.add_most(own).down::<3>().get();
                }
            }
        }
    }
    #[inline(always)]
    fn above_middle(v: [I16x8; 2], _: I16x8) -> [[u8; 8]; 2] {
        let v = I16x8::moved_up(v);
        // (Not by `map`: what that is given stays a call where newer instructions are used.)
        let (halves, _) = v.as_chunks::<8>();
        [halves[0], halves[1]]
    }
}
impl Restore for u16 {
    #[inline(always)]
    fn weigh_across<const ALL: bool>(
        lines: Rows<u16, { STRIP + 8 }>,
        out: &mut [[i16; STRIP]],
        long: usize,
        by: [i16; 3],
        depth: u32,
    ) {
        let [a, b, c] = by;
        let by = [Pair::of([a, b]), Pair::of([c, 128 - 2 * (a + b + c)])];
        // (Cut off at both ends, and less by the middle, it is as far from nothing either way.)
        let (least, most, less) = (I16x8::all(-8192), I16x8::all(24575), I16x8::all(8192));
        for (line, out) in lines.zip(out) {
            for (i, out) in out
                .as_chunks_mut::<8>()
                .0
                .iter_mut()
                .enumerate()
                .take(long / 8)
            {
                let at = |k: usize| u16::lanes(line[i * 8 + k..].first_chunk().expect("eight"));
                let two = |k: usize| at(k).add(at(6 - k));
                let sums = two(0).weighed(two(1), by[0]);
                let sums = two(2).more_weighed(at(3), by[1], sums);
                let v = match depth {
                    12 => sums[0].narrow_rounded::<5>(sums[1]),
                    _ => sums[0].narrow_rounded::<3>(sums[1]),
                };
                *out = v.within(least, most).sub(less).get();
            }
        }
    }
    #[inline(always)]
    fn above_middle(v: [I16x8; 2], top: I16x8) -> [[u16; 8]; 2] {
        let middle = top.down::<1>().add(I16x8::all(1));
        let of = |v: I16x8| {
            let v = v.add_most(middle).within(I16x8::all(0), top).get();
            v.map(|v| v as u16)
        };
        [of(v[0]), of(v[1])]
    }
}

/// A stretch of a plane: `from` has it with [`AROUND`] samples and lines on every side, whose lines lie
/// `stride` apart. (Up to the next eighth sample there is something, whatever it is.)
pub(super) struct Stretch<'a, S> {
    pub from: &'a [S],
    pub stride: usize,
    pub size: [usize; 2],
    pub depth: u32,
}
impl<S: Restore> Stretch<'_, S> {
    /// Hands over what it comes to: some samples of a line from one place on, across and down.
    pub fn restore(
        &self,
        work: &mut Work<S>,
        how: Restored,
        mut with: impl FnMut([usize; 2], &[S]),
    ) {
        let [wide, high] = self.size;
        if matches!(how, Restored::Not) {
            let lines = self.from[AROUND * self.stride + AROUND..].chunks(self.stride);
            for (y, line) in lines.take(high).enumerate() {
                with([0, y], &line[..wide]);
            }
            return;
        }
        for x in (0..wide).step_by(STRIP) {
            let long = STRIP.min(wide - x);
            match how {
                Restored::Not => {}
                Restored::Wiener(by) => widest(
                    #[inline(always)]
                    || self.weigh(work, x, long, by),
                ),
                Restored::Guided(set, by) => widest(
                    #[inline(always)]
                    || self.guided(work, x, set, by),
                ),
            }
            for (y, line) in work.out[..high].iter().enumerate() {
                with([x, y], &line[..long]);
            }
        }
    }

    /// By a filter down and one across, three numbers of each (7.17.4). What is on the way is less by as
    /// much as the middle between black and white is there.
    #[inline(always)]
    fn weigh(&self, work: &mut Work<S>, x: usize, long: usize, by: [[i8; 3]; 2]) {
        let [down, across] = by.map(|by| by.map(i16::from));
        let long = long.next_multiple_of(16);
        let high = self.size[1];
        let lines = Rows::<S, { STRIP + 8 }>::new(&self.from[x..], self.stride, high + 2 * AROUND);
        // (In chroma the outermost never count.)
        match across[0] {
            0 => S::weigh_across::<false>(lines, &mut work.rows[..], long, across, self.depth),
            _ => S::weigh_across::<true>(lines, &mut work.rows[..], long, across, self.depth),
        }
        // It is the same from both ends: the outer three, and the one in the middle, two by two.
        let [a, b, c] = down;
        let by = [Pair::of([a, b]), Pair::of([c, 128 - 2 * (a + b + c)])];
        let top = I16x8::all(((1 << self.depth) - 1) as i16);
        let rows = work.rows.as_flattened();
        let out = work.out.as_flattened_mut();
        let settled = |sums: [I32x4; 2]| match self.depth {
            12 => sums[0].narrow_rounded::<9>(sums[1]),
            _ => sums[0].narrow_rounded::<11>(sums[1]),
        };
        for x in (0..long).step_by(16) {
            let out = RowsMut::<S, 16>::new(&mut out[x..], STRIP, high);
            if a == 0 {
                // (Of five lines: but for the first and the last.)
                in_turn(
                    Rows::<i16, 16>::new(&rows[STRIP + x..], STRIP, high + 4),
                    out,
                    #[inline(always)]
                    |_, row: &[[i16; 8]; 2]| row.map(I16x8::of),
                    #[inline(always)]
                    |rows: [[I16x8; 2]; 5]| {
                        let v = for_each_of!(2, I16x8::all(0), |e| {
                            let two = |k: usize| rows[k][e].add(rows[4 - k][e]);
                            let sums = two(0).weighed(two(1), Pair::of([b, c]));
                            let own = Pair::of([128 - 2 * (b + c), 0]);
                            settled(rows[2][e].more_weighed(rows[2][e], own, sums))
                        });
                        S::above_middle(v, top)
                    },
                );
                continue;
            }
            in_turn(
                Rows::<i16, 16>::new(&rows[x..], STRIP, high + 2 * AROUND),
                out,
                #[inline(always)]
                |_, row: &[[i16; 8]; 2]| row.map(I16x8::of),
                #[inline(always)]
                |rows: [[I16x8; 2]; 7]| {
                    let v = for_each_of!(2, I16x8::all(0), |e| {
                        let two = |k: usize| rows[k][e].add(rows[6 - k][e]);
                        let sums = two(0).weighed(two(1), by[0]);
                        settled(two(2).more_weighed(rows[3][e], by[1], sums))
                    });
                    S::above_middle(v, top)
                },
            );
        }
    }

    /// By what is around each sample: one of sixteen sets, and how much either filter counts (7.17.2).
    #[inline(always)]
    fn guided(&self, work: &mut Work<S>, x: usize, set: u8, by: [i8; 2]) {
        let [far, near] = SETS[usize::from(set & 15)];
        if far > 0 {
            self.even::<2>(work, x, far);
        }
        if near > 0 {
            self.even::<1>(work, x, near);
        }
        let [one, two] = by.map(i32::from);
        let rest = 128 - one - two;
        let top = (1 << self.depth) - 1;
        let lines = Rows::<S, STRIP>::new(
            &self.from[AROUND * self.stride + AROUND + x..],
            self.stride,
            self.size[1],
        );
        // (Of one that is not there the sample itself stands in its place.)
        let own_share = two + if far > 0 { 0 } else { one } + if near > 0 { 0 } else { rest };
        let (one, rest) = (
            if far > 0 { one } else { 0 },
            if near > 0 { rest } else { 0 },
        );
        let Work { even, out, .. } = work;
        let [far, near] = even;
        for (((out, line), far), near) in out.iter_mut().zip(lines).zip(&**far).zip(&**near) {
            for i in 0..STRIP {
                let sum = own_share * (line[i].get() << 4) + one * far[i] + rest * near[i];
                out[i] = S::of(((sum + (1 << 10)) >> 11).max(0).min(top));
            }
        }
    }
    /// One of the two filters (7.17.3): over squares of `REACH` samples to either side.
    #[inline(always)]
    fn even<const REACH: usize>(&self, work: &mut Work<S>, x: usize, strength: i32) {
        const LONG: usize = STRIP + 2;
        let high = self.size[1];
        let up = self.depth - 8;
        let n = ((2 * REACH + 1) * (2 * REACH + 1)) as u32;
        let scale = {
            let all = n * n * strength as u32;
            ((1 << 20) + all / 2) / all
        };
        let part = ((1 << 12) + n / 2) / n;
        let lines = |y: usize| -> &[S; STRIP + 2 * AROUND] {
            let line = &self.from[y * self.stride + x..];
            line.first_chunk().expect("as many")
        };
        let Work {
            own, more, even, ..
        } = work;
        // Sums and squares over a few samples of a line, and over as many lines. (Of the larger ones
        // every other line is asked for.)
        let step = REACH;
        let mut y = 0;
        while y < high + 2 {
            let (mut sums, mut squares) = ([0u32; LONG], [0u32; LONG]);
            let mut columns = [[0u32; STRIP + 2 * AROUND]; 2];
            for line in (y + 2 - REACH..=y + 2 + REACH).map(lines) {
                let [sums, squares] = &mut columns;
                for i in 0..STRIP + 2 * AROUND {
                    let v = line[i].get() as u32;
                    sums[i] += v;
                    squares[i] += v * v;
                }
            }
            for k in 0..=2 * REACH {
                let from: [&[u32; LONG]; 2] = columns.each_ref().map(|line| {
                    let line = &line[2 - REACH + k..];
                    line.first_chunk().expect("as many")
                });
                for i in 0..LONG {
                    sums[i] += from[0][i];
                    squares[i] += from[1][i];
                }
            }
            let (own, more) = (&mut own[y], &mut more[y]);
            let mut places = [0u8; LONG];
            for i in 0..LONG {
                let round = |v: u32, by: u32| (v + (1 << by >> 1)) >> by;
                let (a, b) = (round(squares[i], 2 * up), round(sums[i], up));
                let uneven = (a * n).saturating_sub(b * b);
                // (Above so much it is all the same, and 32 bits hold the product.)
                let uneven = uneven.min(MOST / scale);
                places[i] = ((uneven * scale + (1 << 19)) >> 20).min(255) as u8;
            }
            for i in 0..LONG {
                let share = SHARES[usize::from(places[i])];
                own[i] = i32::from(share);
                more[i] = (((256 - u32::from(share)) * sums[i] * part + (1 << 11)) >> 12) as i32;
            }
            y += step;
        }
        let even = &mut even[2 - REACH];
        for (y, out) in even[..high].iter_mut().enumerate() {
            let line: &[S; STRIP] = lines(y + AROUND)[AROUND..].first_chunk().expect("as many");
            let of = |all: &Around| -> [i32; STRIP] {
                let [a, b, c] = [&all[y], &all[y + 1], &all[y + 2]];
                std::array::from_fn(|i| match (REACH, y % 2) {
                    (2, 0) => 6 * (a[i + 1] + c[i + 1]) + 5 * (a[i] + a[i + 2] + c[i] + c[i + 2]),
                    (2, _) => 6 * b[i + 1] + 5 * (b[i] + b[i + 2]),
                    _ => {
                        let near = a[i + 1] + b[i] + b[i + 1] + b[i + 2] + c[i + 1];
                        4 * near + 3 * (a[i] + a[i + 2] + c[i] + c[i + 2])
                    }
                })
            };
            let (own, more) = (of(own), of(more));
            let down = if REACH == 2 && y % 2 == 1 { 8 } else { 9 };
            for i in 0..STRIP {
                out[i] = (own[i] * line[i].get() + more[i] + (1 << down >> 1)) >> down;
            }
        }
    }
}
/// What 32 bits hold with half of `2^20` more.
const MOST: u32 = u32::MAX - (1 << 19);
/// How much a sample itself counts, by how uneven its surroundings are.
const SHARES: [u16; 256] = {
    let mut all = [0; 256];
    let mut z = 1;
    all[0] = 1;
    while z < 255 {
        all[z] = (((z << 8) + z / 2) / (z + 1)) as u16;
        z += 1;
    }
    all[255] = 256;
    all
};
/// How strong the two filters by what is around are, over 5 x 5 and over 3 x 3 samples.
const SETS: [[i32; 2]; 16] = [
    [12, 4],
    [15, 6],
    [18, 8],
    [21, 9],
    [24, 10],
    [29, 11],
    [36, 12],
    [45, 13],
    [56, 14],
    [68, 15],
    [0, 5],
    [0, 8],
    [0, 11],
    [0, 14],
    [30, 0],
    [75, 0],
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The same as the standard tells it, sample by sample.
    struct Book<'a, S> {
        from: &'a [S],
        stride: usize,
        size: [usize; 2],
        depth: u32,
    }
    #[derive(Default)]
    struct Plain {
        rows: Vec<i32>,
        own: Vec<i32>,
        more: Vec<i32>,
        flat: [Vec<i32>; 2],
    }
    impl<S: Sample> Book<'_, S> {
        fn at(&self, x: usize, y: usize) -> i32 {
            self.from[y * self.stride + x].get()
        }
        /// By a filter down and one across, three numbers of each (7.17.4).
        fn wiener(&self, work: &mut Plain, by: [[i8; 3]; 2], out: &mut [S], stride: usize) {
            let [down, across] = by.map(|by| {
                let [a, b, c] = by.map(i32::from);
                [a, b, c, 128 - 2 * (a + b + c), c, b, a]
            });
            let [wide, high] = self.size;
            let depth = self.depth;
            let first = if depth == 12 { 5 } else { 3 };
            let second = 14 - first;
            let offset = 1 << (depth + 6 - first);
            let most = (1 << (depth + 8 - first)) - 1 - offset;
            let rows = &mut work.rows;
            rows.clear();
            for y in 0..high + 6 {
                for x in 0..wide {
                    let sum: i32 = (0..7).map(|t| across[t] * self.at(x + t, y)).sum();
                    rows.push(((sum + (1 << first >> 1)) >> first).clamp(-offset, most));
                }
            }
            let top = (1 << depth) - 1;
            for y in 0..high {
                for x in 0..wide {
                    let sum: i32 = (0..7).map(|t| down[t] * rows[(y + t) * wide + x]).sum();
                    let v = (sum + (1 << second >> 1)) >> second;
                    out[y * stride + x] = S::of(v.clamp(0, top));
                }
            }
        }
        /// By what is around each sample: one of sixteen sets, and how much either filter counts (7.17.2).
        fn guided(&self, work: &mut Plain, set: u8, by: [i8; 2], out: &mut [S], stride: usize) {
            let [wide, high] = self.size;
            let [far, near] = SETS[usize::from(set & 15)];
            self.even(work, 2, far, 0);
            self.even(work, 1, near, 1);
            let [one, two] = by.map(i32::from);
            let rest = 128 - one - two;
            let top = (1 << self.depth) - 1;
            for y in 0..high {
                for x in 0..wide {
                    let own = self.at(x + AROUND, y + AROUND) << 4;
                    let of = |i: usize, there: i32| match there {
                        0 => own,
                        _ => work.flat[i][y * wide + x],
                    };
                    let sum = two * own + one * of(0, far) + rest * of(1, near);
                    out[y * stride + x] = S::of(((sum + (1 << 10)) >> 11).clamp(0, top));
                }
            }
        }
        /// One of the two filters (7.17.3): squares of so many samples to either side, `strength` 0 for
        /// none.
        fn even(&self, work: &mut Plain, reach: usize, strength: i32, which: usize) {
            if strength == 0 {
                return;
            }
            let [wide, high] = self.size;
            let up = self.depth - 8;
            let n = ((2 * reach + 1) * (2 * reach + 1)) as i32;
            let scale = {
                let all = n * n * strength;
                ((1 << 20) + all / 2) / all
            };
            let part = ((1 << 12) + n / 2) / n;
            let round = |v: u32, by: u32| (v + (1 << by >> 1)) >> by;
            // (Each with one more on every side.)
            let long = wide + 2;
            let Plain {
                own, more, flat, ..
            } = work;
            own.clear();
            more.clear();
            for y in 0..high + 2 {
                for x in 0..long {
                    let (mut squares, mut sum) = (0u32, 0u32);
                    for dy in 0..=2 * reach {
                        for dx in 0..=2 * reach {
                            let v = self.at(x + 2 - reach + dx, y + 2 - reach + dy) as u32;
                            squares += v * v;
                            sum += v;
                        }
                    }
                    let (a, b) = (round(squares, 2 * up), round(sum, up));
                    let uneven = (a * n as u32).saturating_sub(b * b);
                    let z = ((u64::from(uneven) * scale as u64 + (1 << 19)) >> 20) as i32;
                    let v = match z {
                        255.. => 256,
                        0 => 1,
                        _ => ((z << 8) + z / 2) / (z + 1),
                    };
                    own.push(v);
                    more.push(round((256 - v) as u32 * sum * part as u32, 12) as i32);
                }
            }
            let flat = &mut flat[which];
            flat.clear();
            for y in 0..high {
                for x in 0..wide {
                    let (mut a, mut b) = (0, 0);
                    for (dy, line) in (y..y + 3).enumerate() {
                        for dx in 0..3 {
                            let weight = match reach {
                                // (Every other line counts, the one above the first being one of them.)
                                2 if line % 2 == 1 => 0,
                                2 if dx == 1 => 6,
                                2 => 5,
                                _ if dx == 1 || dy == 1 => 4,
                                _ => 3,
                            };
                            let at = line * long + x + dx;
                            a += weight * own[at];
                            b += weight * more[at];
                        }
                    }
                    let down = if reach == 2 && y % 2 == 1 { 8 } else { 9 };
                    let v = a * self.at(x + AROUND, y + AROUND) + b;
                    flat.push((v + (1 << down >> 1)) >> down);
                }
            }
        }
    }
    fn check<S: Restore>(depth: u32) {
        let mut rng = Rng(51);
        let mut work = Work::default();
        for round in 0..90 {
            let size = [1 + rng.below(150), 1 + rng.below(LINES)];
            let stride = size[0] + 2 * AROUND + 72;
            let rough = [3, 40, 256][rng.below(3)] << (depth - 8);
            let all: Vec<S> = (0..stride * (size[1] + 2 * AROUND))
                .map(|i| {
                    let base = (i % stride * 2) << (depth - 8);
                    S::of(((base + rng.below(rough)) as i32).min((1 << depth) - 1))
                })
                .collect();
            let how = match round % 3 {
                0 => {
                    let taps = |rng: &mut Rng| {
                        let [a, b, c] = [(-5, 16), (-23, 32), (-17, 64)]
                            .map(|(least, many)| (least + rng.below(many) as i32) as i8);
                        [a, b, c]
                    };
                    Restored::Wiener([taps(&mut rng), taps(&mut rng)])
                }
                _ => {
                    let by = [rng.below(128) as i32 - 96, rng.below(128) as i32 - 32];
                    Restored::Guided(rng.below(16) as u8, by.map(|v| v as i8))
                }
            };
            let mut right = vec![S::default(); size[0] * size[1]];
            let book = Book {
                from: &all,
                stride,
                size,
                depth,
            };
            match how {
                Restored::Wiener(by) => {
                    book.wiener(&mut Plain::default(), by, &mut right, size[0]);
                }
                Restored::Guided(set, by) => {
                    book.guided(&mut Plain::default(), set, by, &mut right, size[0]);
                }
                Restored::Not => {}
            }
            let mut own = vec![S::default(); size[0] * size[1]];
            let stretch = Stretch {
                from: &all,
                stride,
                size,
                depth,
            };
            stretch.restore(&mut work, how, |[x, y], line| {
                own[y * size[0] + x..][..line.len()].copy_from_slice(line);
            });
            let off = own.iter().zip(&right).position(|(a, b)| a != b);
            assert_eq!(off, None, "{size:?} {how:?} of {depth}");
        }
    }
    #[test]
    fn stretches_are_restored_as_the_book_says() {
        check::<u8>(8);
        check::<u16>(10);
        check::<u16>(12);
    }
}
