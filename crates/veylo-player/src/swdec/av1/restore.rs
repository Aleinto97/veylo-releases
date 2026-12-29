//! What a picture lost is brought back at the end (7.17), unit by unit: by a filter down and one across
//! that the stream tells, or by how even the samples around each are.

use super::super::bands::Sample;
use super::super::lanes::{I16x8, I32x4, Pair};
use super::super::rows::Rows;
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

/// A stretch of a plane: `from` has it with [`AROUND`] samples and lines on every side, whose lines lie
/// `stride` apart. (Up to the next eighth sample there is something, whatever it is.)
pub(super) struct Stretch<'a, S> {
    pub from: &'a [S],
    pub stride: usize,
    pub size: [usize; 2],
    pub depth: u32,
}
impl<S: Sample> Stretch<'_, S> {
    /// Hands over what it comes to: some samples of a line from one place on, across and down.
    pub fn restore(
        &self,
        work: &mut Work<S>,
        how: Restored,
        mut with: impl FnMut([usize; 2], &[S]),
    ) {
        let [wide, high] = self.size;
        for x in (0..wide).step_by(STRIP) {
            let long = STRIP.min(wide - x);
            match how {
                Restored::Not => {
                    let lines = self.from[AROUND * self.stride + AROUND + x..].chunks(self.stride);
                    for (y, line) in lines.take(high).enumerate() {
                        with([x, y], &line[..long]);
                    }
                    continue;
                }
                Restored::Wiener(by) => self.weigh(work, x, long, by),
                Restored::Guided(set, by) => self.guided(work, x, set, by),
            }
            for (y, line) in work.out[..high].iter().enumerate() {
                with([x, y], &line[..long]);
            }
        }
    }

    /// By a filter down and one across, three numbers of each (7.17.4).
    #[inline(never)]
    fn weigh(&self, work: &mut Work<S>, x: usize, long: usize, by: [[i8; 3]; 2]) {
        // Either is the same from both ends: the outer three, and the one in the middle, two by two.
        let [down, across] = by.map(|by| {
            let [a, b, c] = by.map(i16::from);
            [Pair::of([a, b]), Pair::of([c, 128 - 2 * (a + b + c)])]
        });
        let eights = long.div_ceil(8);
        let high = self.size[1];
        let deepest = self.depth == 12;
        // What is on the way is cut off at both ends; and for deeper samples it is less by as much as
        // it may be below nothing, and so 16 bits hold any two of them.
        let (least, most, less) = match S::SMALL {
            true => (-2048, 6143, 0),
            false => (-8192, 24575, 8192),
        };
        let (least, most, less) = (I16x8::all(least), I16x8::all(most), I16x8::all(less));
        let lines = Rows::<S, { STRIP + 8 }>::new(&self.from[x..], self.stride, high + 2 * AROUND);
        for (line, out) in lines.zip(work.rows.iter_mut()) {
            for (i, out) in out.as_chunks_mut::<8>().0[..eights].iter_mut().enumerate() {
                let at = |k: usize| S::lanes(line[i * 8 + k..].first_chunk().expect("eight"));
                let two = |k: usize| at(k).add(at(6 - k));
                let sums = two(0).weighed(two(1), across[0]);
                let sums = two(2).more_weighed(at(3), across[1], sums);
                let v = match deepest {
                    true => sums[0].narrow_rounded::<5>(sums[1]),
                    false => sums[0].narrow_rounded::<3>(sums[1]),
                };
                *out = v.within(least, most).sub(less).get();
            }
        }
        let top = I16x8::all(((1 << self.depth) - 1) as i16);
        let more = I32x4::all(if S::SMALL { 0 } else { 128 * 8192 });
        for (y, out) in work.out[..high].iter_mut().enumerate() {
            let rows: &[_; 7] = work.rows[y..].first_chunk().expect("as many");
            for (i, out) in out.as_chunks_mut::<8>().0[..eights].iter_mut().enumerate() {
                let at = |k: usize| I16x8::of(rows[k].as_chunks::<8>().0[i]);
                let two = |k: usize| at(k).add(at(6 - k));
                let sums = two(0).weighed(two(1), down[0]);
                let sums = two(2).more_weighed(at(3), down[1], sums);
                let sums = sums.map(|sum| sum.add(more));
                *out = S::of_lanes(match deepest {
                    true => sums[0].narrow_within::<9>(sums[1], top),
                    false => sums[0].narrow_within::<11>(sums[1], top),
                });
            }
        }
    }

    /// By what is around each sample: one of sixteen sets, and how much either filter counts (7.17.2).
    #[inline(never)]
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
        let (one, rest) = (if far > 0 { one } else { 0 }, if near > 0 { rest } else { 0 });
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
                    (2, 0) => {
                        6 * (a[i + 1] + c[i + 1]) + 5 * (a[i] + a[i + 2] + c[i] + c[i + 2])
                    }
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
    fn check<S: Sample>(depth: u32) {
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
