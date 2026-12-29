//! The prediction of a transform from the samples above it and to its left (section 7.11.2), and of
//! chroma from luma (7.11.5).

use super::super::bands::Sample;
use super::super::kit::widest;
use super::super::lanes::I16x8;
use super::read::{DOWN, LAST_DIRECTION, MEAN, SMOOTH};

/// Where the first sample lies in the lines of [`Around`]: the corner is the one before it.
pub(super) const FIRST: usize = 16;
/// The samples around a transform of up to 64 x 64.
pub(super) struct Around<S> {
    /// As many as it is wide and high together, and room for as many as it is wide after them.
    pub above: [S; FIRST + 192],
    /// The same for its height. (Both have the corner.)
    pub left: [S; FIRST + 192],
}
impl<S: Sample> Default for Around<S> {
    fn default() -> Self {
        Self {
            above: [S::default(); FIRST + 192],
            left: [S::default(); FIRST + 192],
        }
    }
}

/// How one is made.
#[derive(Clone, Copy, Debug)]
pub(super) struct How {
    pub mode: u8,
    /// How far its direction is turned, in steps of three degrees.
    pub turned: i8,
    /// Which filter makes it, from 1 on; 0 for none.
    pub filter: u8,
    /// There are samples to the left, and above.
    pub there: [bool; 2],
    /// The samples around it are made more even before they are taken for a direction, and the more so
    /// where a block beside it is of a smooth mode.
    pub even: bool,
    pub smooth: bool,
    /// How many samples there are in the picture to the right, from its first one on, and down.
    pub inside: [usize; 2],
    pub depth: u32,
}
impl How {
    /// The direction in degrees: 90 is straight down, 180 straight across.
    pub fn angle(&self) -> i32 {
        const ANGLES: [i32; 9] = [0, 90, 180, 45, 135, 113, 157, 203, 67];
        ANGLES[usize::from(self.mode).min(8)] + 3 * i32::from(self.turned)
    }
    fn slanted(&self) -> bool {
        (DOWN..=LAST_DIRECTION).contains(&self.mode)
    }
    /// Whether it looks at samples above to the right of it, and at those below on its left.
    pub fn looks(&self) -> [bool; 2] {
        let angle = self.angle();
        let slanted = self.slanted();
        [slanted && angle < 90, slanted && angle > 180]
    }
}

/// Makes one of so many samples across and down at the beginning of `out`. (What is around it may be
/// changed.)
pub(super) fn predict<S: Sample>(
    out: &mut [S],
    stride: usize,
    [wide, high]: [usize; 2],
    how: &How,
    around: &mut Around<S>,
) {
    widest(
        #[inline(always)]
        || match wide {
            4 => predict_of::<S, 4>(out, stride, high, how, around),
            8 => predict_of::<S, 8>(out, stride, high, how, around),
            16 => predict_of::<S, 16>(out, stride, high, how, around),
            32 => predict_of::<S, 32>(out, stride, high, how, around),
            _ => predict_of::<S, 64>(out, stride, high, how, around),
        },
    );
}

#[inline(always)]
fn predict_of<S: Sample, const W: usize>(
    out: &mut [S],
    stride: usize,
    high: usize,
    how: &How,
    around: &mut Around<S>,
) {
    if how.filter > 0 {
        return filtered::<S, W>(out, stride, high, how, around);
    }
    if how.slanted() {
        return slanted::<S, W>(out, stride, high, how, around);
    }
    let above: &[S; W] = around.above[FIRST..].first_chunk().expect("as many");
    let left = &around.left[FIRST..FIRST + high];
    let lines = (out.chunks_mut(stride)).filter_map(|line| line.first_chunk_mut::<W>());
    match how.mode {
        MEAN => {
            let sum = |line: &[S]| line.iter().map(|v| v.get()).sum::<i32>();
            let (wide, tall) = (W as i32, high as i32);
            let v = match how.there {
                [true, true] => (sum(left) + sum(above) + (wide + tall) / 2) / (wide + tall),
                [true, false] => (sum(left) + tall / 2) >> high.trailing_zeros(),
                [false, true] => (sum(above) + wide / 2) >> W.trailing_zeros(),
                _ => 1 << (how.depth - 1),
            };
            lines.take(high).for_each(|line| line.fill(S::of(v)));
        }
        SMOOTH => {
            // (Twice as fine as either way alone.)
            let (across, down) = (weights(W), weights(high));
            let (right, low) = (above[W - 1].get(), left[high - 1].get());
            for ((line, left), y) in lines.zip(left).zip(down) {
                let (y, left) = (i32::from(*y), left.get());
                let fixed = (256 - y) * low + 256;
                for ((out, above), x) in line.iter_mut().zip(above).zip(across) {
                    let x = i32::from(*x);
                    let v = y * above.get() + x * left + (256 - x) * right + fixed;
                    *out = S::of(v >> 9);
                }
            }
        }
        SMOOTH_DOWN => {
            let low = left[high - 1].get();
            for (line, y) in lines.zip(weights(high)) {
                let y = i32::from(*y);
                for (out, above) in line.iter_mut().zip(above) {
                    *out = S::of((y * above.get() + (256 - y) * low + 128) >> 8);
                }
            }
        }
        SMOOTH_ACROSS => {
            let right = above[W - 1].get();
            for (line, left) in lines.zip(left) {
                for (out, x) in line.iter_mut().zip(weights(W)) {
                    let x = i32::from(*x);
                    *out = S::of((x * left.get() + (256 - x) * right + 128) >> 8);
                }
            }
        }
        _ => {
            // The one of three neighbours that comes nearest to what goes on from them.
            let corner = around.above[FIRST - 1].get();
            for (line, one) in lines.zip(left) {
                let left = one.get();
                for (out, two) in line.iter_mut().zip(above) {
                    let above = two.get();
                    let (to_left, to_above) = ((above - corner).abs(), (left - corner).abs());
                    let to_corner = (above + left - 2 * corner).abs();
                    let v = if to_left <= to_above && to_left <= to_corner {
                        left
                    } else if to_above <= to_corner {
                        above
                    } else {
                        corner
                    };
                    *out = S::of(v);
                }
            }
        }
    }
}
const SMOOTH_DOWN: u8 = SMOOTH + 1;
const SMOOTH_ACROSS: u8 = SMOOTH + 2;

/// How much the near end counts in parts of 256, for each of so many samples.
fn weights(long: usize) -> &'static [u8] {
    const ALL: [u8; 124] = [
        255, 149, 85, 64, //
        255, 197, 146, 105, 73, 50, 37, 32, //
        255, 225, 196, 170, 145, 123, 102, 84, 68, 54, 43, 33, 26, 20, 17, 16, //
        255, 240, 225, 210, 196, 182, 169, 157, 145, 133, 122, 111, 101, 92, 83, 74, 66, 59, 52,
        45, 39, 34, 29, 25, 21, 17, 14, 12, 10, 9, 8, 8, //
        255, 248, 240, 233, 225, 218, 210, 203, 196, 189, 182, 176, 169, 163, 156, 150, 144, 138,
        133, 127, 121, 116, 111, 106, 101, 96, 91, 86, 82, 77, 73, 69, 65, 61, 57, 54, 50, 47, 44,
        41, 38, 35, 32, 29, 27, 25, 22, 20, 18, 16, 15, 13, 12, 10, 9, 8, 7, 6, 6, 5, 5, 4, 4, 4,
    ];
    // (Those of 4 come first, then those of 8, and so on.)
    &ALL[long - 4..2 * long - 4]
}

/// Along a direction (7.11.2.4).
#[inline(always)]
fn slanted<S: Sample, const W: usize>(
    out: &mut [S],
    stride: usize,
    high: usize,
    how: &How,
    around: &mut Around<S>,
) {
    let angle = how.angle();
    let lines = |out| -> _ {
        let lines = <[S]>::chunks_mut(out, stride).take(high);
        lines.filter_map(|line| line.first_chunk_mut::<W>())
    };
    match angle {
        90 => {
            let above: &[S; W] = around.above[FIRST..].first_chunk().expect("as many");
            return lines(out).for_each(|line| *line = *above);
        }
        180 => {
            for (line, left) in lines(out).zip(&around.left[FIRST..]) {
                line.fill(*left);
            }
            return;
        }
        _ => {}
    }
    let [fine_above, fine_left] = match how.even {
        true => prepare(around, [W, high], how, angle),
        false => [false; 2],
    };
    let step = |angle: i32| i32::from(STEPS[(angle / 3) as usize & 31]);
    // Between two samples, the second of which counts `part` 32nds.
    let mix = |a: S, b: S, part: i32| {
        let (a, b) = (a.get(), b.get());
        S::of((a * (32 - part) + b * part + 16) >> 5)
    };
    // Where a line begins that is so many 64ths of a sample away, and the part of the second one.
    let place = |far: i32, fine: bool| {
        let fine = i32::from(fine);
        (far >> (6 - fine), ((far << fine) >> 1) & 31)
    };
    let end = W + high - 1;
    if angle < 90 {
        // All of it from above. (Beyond the last sample there is nothing but this one again.)
        let end = FIRST + (end << u32::from(fine_above));
        let last = around.above[end];
        around.above[end..].fill(last);
        let dx = step(angle);
        for (line, i) in lines(out).zip(1..) {
            let (at, part) = place(i * dx, fine_above);
            let at = (FIRST + at as usize).min(end);
            if fine_above {
                let pairs = around.above[at..].as_chunks::<2>().0;
                for (out, [a, b]) in line.iter_mut().zip(pairs) {
                    *out = mix(*a, *b, part);
                }
            } else {
                let two = around.above[at..].array_windows();
                for (out, [a, b]) in line.iter_mut().zip(two) {
                    *out = mix(*a, *b, part);
                }
            }
        }
    } else if angle > 180 {
        // And all of it from the left: each column is a line of the same.
        let end = FIRST + (end << u32::from(fine_left));
        let last = around.left[end];
        around.left[end..].fill(last);
        let dy = step(270 - angle);
        let columns: [_; W] = std::array::from_fn(|j| {
            let (at, part) = place((j as i32 + 1) * dy, fine_left);
            ((FIRST + at as usize).min(end), part)
        });
        for (i, line) in lines(out).enumerate() {
            let i = i << u32::from(fine_left);
            for (out, (at, part)) in line.iter_mut().zip(columns) {
                let at = (at + i).min(end);
                *out = mix(around.left[at], around.left[at + 1], part);
            }
        }
    } else {
        // From above as far as that goes, and the rest from the left.
        let (dx, dy) = (step(180 - angle), step(angle - 90));
        let columns: [_; W] = std::array::from_fn(|j| place(-(j as i32 + 1) * dy, fine_left));
        let up = u32::from(fine_above);
        for (line, i) in lines(out).zip(0i32..) {
            let (at, part) = place(-(i + 1) * dx, fine_above);
            for (j, out) in line.iter_mut().enumerate() {
                let at = at + ((j as i32) << up);
                *out = if at >= -(1 << up) {
                    let at = (FIRST as i32 + at) as usize;
                    mix(around.above[at], around.above[at + 1], part)
                } else {
                    let (at, part) = columns[j];
                    let at = at + (i << u32::from(fine_left));
                    let at = (FIRST as i32 + at).max(0) as usize;
                    mix(around.left[at], around.left[at + 1], part)
                };
            }
        }
    }
}
/// How far a direction is from one line to the next, in 64ths of a sample. (There is one at most to
/// every three degrees.)
const STEPS: [u16; 32] = [
    0, 1023, 547, 372, 273, 215, 178, 151, 132, 116, 102, 0, 90, 80, 71, 64, 57, 51, 45, 40, 35,
    31, 27, 23, 19, 15, 0, 11, 7, 3, 0, 0,
];

/// Makes the samples around it more even, or twice as fine: then the first of either line lie two by
/// two. Says which of them are (7.11.2.7 to 7.11.2.12).
fn prepare<S: Sample>(
    around: &mut Around<S>,
    [wide, high]: [usize; 2],
    how: &How,
    angle: i32,
) -> [bool; 2] {
    let both = wide + high;
    if (91..180).contains(&angle) && both >= 24 {
        let [a, b, c] = [
            around.left[FIRST],
            around.above[FIRST - 1],
            around.above[FIRST],
        ];
        let corner = S::of((5 * a.get() + 6 * b.get() + 5 * c.get() + 8) >> 4);
        around.above[FIRST - 1] = corner;
        around.left[FIRST - 1] = corner;
    }
    let [left_there, above_there] = how.there;
    let edges = [
        (&mut around.above, above_there, angle < 90, 90, [wide, high]),
        (&mut around.left, left_there, angle > 180, 180, [high, wide]),
    ];
    let mut fine = [false; 2];
    for (i, (line, there, further, from, [long, other])) in edges.into_iter().enumerate() {
        let off = (angle - from).abs();
        let other = if further { other } else { 0 };
        if there {
            let many = long.min(how.inside[i]) + other + 1;
            smoothen(
                &mut line[FIRST - 1..],
                many,
                strength(both, how.smooth, off),
            );
        }
        fine[i] = off < 40 && both <= if how.smooth { 8 } else { 16 };
        if fine[i] {
            refine(line, long + other, how.depth);
        }
    }
    fine
}
/// How much that is (7.11.2.9).
fn strength(both: usize, smooth: bool, off: i32) -> usize {
    match (smooth, both) {
        (false, ..=8) => usize::from(off >= 56),
        (false, ..=16) => usize::from(off >= 40),
        (false, ..=24) => match off {
            32.. => 3,
            16.. => 2,
            8.. => 1,
            _ => 0,
        },
        (false, ..=32) => match off {
            32.. => 3,
            4.. => 2,
            _ => 1,
        },
        (true, ..=8) => match off {
            64.. => 2,
            40.. => 1,
            _ => 0,
        },
        (true, ..=16) => match off {
            48.. => 2,
            20.. => 1,
            _ => 0,
        },
        (true, ..=24) => 3 * usize::from(off >= 4),
        _ => 3,
    }
}
/// The first `many` samples, but for the very first one, each by those around it.
fn smoothen<S: Sample>(line: &mut [S], many: usize, strength: usize) {
    let [far, near, own] = match strength {
        0 => return,
        1 => [0, 4, 8],
        2 => [0, 5, 6],
        _ => [2, 4, 4],
    };
    let mut from = [S::default(); 129 + 4];
    from[2..many + 2].copy_from_slice(&line[..many]);
    from[..2].fill(line[0]);
    from[many + 2..many + 4].fill(line[many - 1]);
    let five = from[1..].array_windows::<5>();
    for (out, [a, b, c, d, e]) in line[1..many].iter_mut().zip(five) {
        let sum = far * (a.get() + e.get()) + near * (b.get() + d.get()) + own * c.get();
        *out = S::of((sum + 8) >> 4);
    }
}
/// Puts one between every two of the first `many` samples.
fn refine<S: Sample>(line: &mut [S; FIRST + 192], many: usize, depth: u32) {
    let mut from = [S::default(); 16 + 3];
    from[1..many + 2].copy_from_slice(&line[FIRST - 1..FIRST + many]);
    from[0] = from[1];
    from[many + 2] = from[many + 1];
    line[FIRST - 2] = from[0];
    let top = (1 << depth) - 1;
    let pairs = line[FIRST - 1..].as_chunks_mut::<2>().0;
    for (out, [a, b, c, d]) in pairs.iter_mut().zip(from[..many + 3].array_windows()) {
        let sum = 9 * (b.get() + c.get()) - a.get() - d.get();
        *out = [S::of(((sum + 8) >> 4).clamp(0, top)), *c];
    }
}

/// Four samples of two lines at a time, each out of the seven above them and to their left
/// (7.11.2.3).
#[inline(always)]
fn filtered<S: Sample, const W: usize>(
    out: &mut [S],
    stride: usize,
    high: usize,
    how: &How,
    around: &Around<S>,
) {
    let taps = &FILTERS[usize::from(how.filter - 1).min(4)];
    let top = (1 << how.depth) - 1;
    // (The line above with its corner.)
    let mut above = [S::default(); 65];
    above[..=W].copy_from_slice(&around.above[FIRST - 1..FIRST + W]);
    let left = &around.left[FIRST - 1..=FIRST + high];
    for (y, two) in out.chunks_mut(2 * stride).take(high / 2).enumerate() {
        let (one, two) = two.split_at_mut(stride);
        above[0] = left[2 * y];
        let mut beside = [left[2 * y + 1], left[2 * y + 2]];
        for x in (0..W).step_by(4) {
            let near: [S; 5] = *above[x..].first_chunk().expect("five above");
            let near = near.map(S::get);
            let near = [
                near[0],
                near[1],
                near[2],
                near[3],
                near[4],
                beside[0].get(),
                beside[1].get(),
            ];
            // (To the nearest, halves away from zero; what is below zero is nothing anyway.)
            let new = if how.depth <= 10 {
                // (No weights that are above zero come to more than 28 together: 16 bits hold it.)
                let mut sum = I16x8::all(8);
                for (near, by) in near.into_iter().zip(taps) {
                    sum = sum.add(I16x8::of(*by).mul(I16x8::all(near as i16)));
                }
                S::of_lanes(
                    sum.down::<4>()
                        .within(I16x8::all(0), I16x8::all(top as i16)),
                )
            } else {
                let mut sums = [8; 8];
                for (near, by) in near.iter().zip(taps) {
                    for (sum, by) in sums.iter_mut().zip(by) {
                        *sum += near * i32::from(*by);
                    }
                }
                sums.map(|v| S::of((v >> 4).clamp(0, top)))
            };
            one[x..x + 4].copy_from_slice(&new[..4]);
            two[x..x + 4].copy_from_slice(&new[4..]);
            beside = [new[3], new[7]];
        }
        above[1..=W].copy_from_slice(&two[..W]);
    }
}
/// For each filter and each of the seven samples, how much it counts for the eight that are made.
#[rustfmt::skip]
const FILTERS: [[[i16; 8]; 7]; 5] =
    [[[-6, -5, -3, -3, -4, -3, -3, -3], [10, 2, 1, 1, 6, 2, 2, 1], [0, 10, 1, 1, 0, 6, 2, 2], [0,
    0, 10, 2, 0, 0, 6, 2], [0, 0, 0, 10, 0, 0, 0, 6], [12, 9, 7, 5, 2, 2, 2, 3], [0, 0, 0, 0, 12,
    9, 7, 5]], [[-10, -6, -4, -2, -10, -6, -4, -2], [16, 0, 0, 0, 16, 0, 0, 0], [0, 16, 0, 0, 0,
    16, 0, 0], [0, 0, 16, 0, 0, 0, 16, 0], [0, 0, 0, 16, 0, 0, 0, 16], [10, 6, 4, 2, 0, 0, 0, 0],
    [0, 0, 0, 0, 10, 6, 4, 2]], [[-8, -8, -8, -8, -4, -4, -4, -4], [8, 0, 0, 0, 4, 0, 0, 0], [0, 8,
    0, 0, 0, 4, 0, 0], [0, 0, 8, 0, 0, 0, 4, 0], [0, 0, 0, 8, 0, 0, 0, 4], [16, 16, 16, 16, 0, 0,
    0, 0], [0, 0, 0, 0, 16, 16, 16, 16]], [[-2, -1, -1, 0, -1, -1, -1, -1], [8, 3, 2, 1, 4, 3, 2,
    2], [0, 8, 3, 2, 0, 4, 3, 2], [0, 0, 8, 3, 0, 0, 4, 3], [0, 0, 0, 8, 0, 0, 0, 4], [10, 6, 4, 2,
    3, 4, 4, 3], [0, 0, 0, 0, 10, 6, 4, 3]], [[-12, -10, -9, -8, -10, -9, -8, -7], [14, 0, 0, 0,
    12, 1, 0, 0], [0, 14, 0, 0, 0, 12, 0, 0], [0, 0, 14, 0, 0, 0, 12, 1], [0, 0, 0, 14, 0, 0, 0,
    12], [14, 12, 11, 10, 0, 0, 1, 1], [0, 0, 0, 0, 14, 12, 11, 9]]];

/// What the luma of a block has beside its mean, in eighths of a sample, for chroma of up to 32 x 32.
pub(super) struct Luma {
    v: [i16; 1024],
    wide: usize,
}
impl Default for Luma {
    fn default() -> Self {
        Self {
            v: [0; 1024],
            wide: 4,
        }
    }
}
impl Luma {
    /// `luma`: from the first sample on that belongs to this chroma. `there`: how many samples of luma
    /// there are across and down; beyond them, the last one goes on.
    pub fn gather<S: Sample>(
        &mut self,
        luma: &[S],
        stride: usize,
        [wide, high]: [usize; 2],
        [across, down]: [u32; 2],
        there: [usize; 2],
    ) {
        self.wide = wide;
        let inside = [(there[0] >> across).min(wide), (there[1] >> down).min(high)];
        for y in 0..high {
            let line = (y + 1) * wide;
            if y >= inside[1] {
                self.v
                    .copy_within(line - 2 * wide..line - wide, line - wide);
                continue;
            }
            let (own, more) = self.v[line - wide..line].split_at_mut(inside[0]);
            let lines = &luma[(y << down) * stride..];
            let one = &lines[..inside[0] << across];
            let of = |v: &[S; 2]| (v[0].get() + v[1].get()) as i16;
            if across == 0 {
                for (out, v) in own.iter_mut().zip(one) {
                    *out = (v.get() << 3) as i16;
                }
            } else if down == 0 {
                for (out, v) in own.iter_mut().zip(one.as_chunks::<2>().0) {
                    *out = of(v) << 2;
                }
            } else {
                let other = &lines[stride..][..inside[0] << across];
                let both = one.as_chunks::<2>().0.iter().zip(other.as_chunks::<2>().0);
                for (out, (a, b)) in own.iter_mut().zip(both) {
                    *out = (of(a) + of(b)) << 1;
                }
            }
            more.fill(own.last().copied().unwrap_or(0));
        }
        let own = &mut self.v[..wide * high];
        let sum: i32 = own.iter().map(|v| i32::from(*v)).sum();
        let many = (wide * high) as i32;
        let mean = ((sum + many / 2) >> many.trailing_zeros()) as i16;
        own.iter_mut().for_each(|v| *v -= mean);
    }
    /// Adds so many eighths of it to a prediction.
    pub fn add<S: Sample>(&self, out: &mut [S], stride: usize, high: usize, by: i8, depth: u32) {
        let top = (1 << depth) - 1;
        let from = self.v.chunks_exact(self.wide).take(high);
        for (line, from) in out.chunks_mut(stride).zip(from) {
            for (out, v) in line.iter_mut().zip(from) {
                let v = i32::from(by) * i32::from(*v);
                // (To the nearest, halves away from zero.)
                let more = (v.abs() + 32) >> 6;
                let more = if v < 0 { -more } else { more };
                *out = S::of((out.get() + more).clamp(0, top));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::robust::Rng;

    /// The lines of a block's surroundings as the standard numbers them, from less than nothing on.
    #[derive(Clone)]
    struct Line(Vec<i32>);
    impl Line {
        fn at(&self, i: i32) -> i32 {
            self.0[(i + 16) as usize]
        }
        fn set(&mut self, i: i32, v: i32) {
            self.0[(i + 16) as usize] = v;
        }
    }
    fn round2(v: i32, n: u32) -> i32 {
        (v + (1 << n >> 1)) >> n
    }
    fn derivative(angle: i32) -> i32 {
        const ALL: [i32; 90] = [
            0, 0, 0, 1023, 0, 0, 547, 0, 0, 372, 0, 0, 0, 0, 273, 0, 0, 215, 0, 0, 178, 0, 0, 151,
            0, 0, 132, 0, 0, 116, 0, 0, 102, 0, 0, 0, 90, 0, 0, 80, 0, 0, 71, 0, 0, 64, 0, 0, 57,
            0, 0, 51, 0, 0, 45, 0, 0, 0, 40, 0, 0, 35, 0, 0, 31, 0, 0, 27, 0, 0, 23, 0, 0, 19, 0,
            0, 15, 0, 0, 0, 0, 11, 0, 0, 7, 0, 0, 3, 0, 0,
        ];
        ALL[angle as usize]
    }
    /// A direction as the standard tells it, sample by sample.
    fn book(size: [i32; 2], how: &How, mut above: Line, mut left: Line) -> Vec<i32> {
        let [w, h] = size;
        let angle = how.angle();
        let top = (1 << how.depth) - 1;
        let (mut up_above, mut up_left) = (0, 0);
        let filter = |line: &mut Line, size: i32, strength: usize| {
            const KERNEL: [[i32; 5]; 3] = [[0, 4, 8, 4, 0], [0, 5, 6, 5, 0], [2, 4, 4, 4, 2]];
            if strength == 0 {
                return;
            }
            let edge: Vec<i32> = (0..size).map(|i| line.at(i - 1)).collect();
            for i in 1..size {
                let sum = |j: i32| edge[(i - 2 + j).clamp(0, size - 1) as usize];
                let s: i32 = (0..5)
                    .map(|j| KERNEL[strength - 1][j as usize] * sum(j))
                    .sum();
                line.set(i - 1, (s + 8) >> 4);
            }
        };
        let finer = |line: &mut Line, many: i32| {
            let mut dup = vec![line.at(-1)];
            dup.extend((-1..many).map(|i| line.at(i)));
            dup.push(line.at(many - 1));
            line.set(-2, dup[0]);
            for i in 0..many as usize {
                let s = -dup[i] + 9 * dup[i + 1] + 9 * dup[i + 2] - dup[i + 3];
                line.set(2 * i as i32 - 1, round2(s, 4).clamp(0, top));
                line.set(2 * i as i32, dup[i + 2]);
            }
        };
        if how.even {
            let used = |delta: i32| {
                let d = delta.abs();
                d > 0 && d < 40 && w + h <= if how.smooth { 8 } else { 16 }
            };
            if angle != 90 && angle != 180 {
                if angle > 90 && angle < 180 && w + h >= 24 {
                    let s = left.at(0) * 5 + above.at(-1) * 6 + above.at(0) * 5;
                    above.set(-1, round2(s, 4));
                    left.set(-1, round2(s, 4));
                }
                let strength =
                    |delta: i32| super::strength((w + h) as usize, how.smooth, delta.abs());
                if how.there[1] {
                    let many = w.min(how.inside[0] as i32) + if angle < 90 { h } else { 0 } + 1;
                    filter(&mut above, many, strength(angle - 90));
                }
                if how.there[0] {
                    let many = h.min(how.inside[1] as i32) + if angle > 180 { w } else { 0 } + 1;
                    filter(&mut left, many, strength(angle - 180));
                }
            }
            if used(angle - 90) {
                up_above = 1;
                finer(&mut above, w + if angle < 90 { h } else { 0 });
            }
            if used(angle - 180) {
                up_left = 1;
                finer(&mut left, h + if angle > 180 { w } else { 0 });
            }
        }
        let mut out = Vec::new();
        for i in 0..h {
            for j in 0..w {
                let mix = |line: &Line, base: i32, shift: i32| {
                    round2(line.at(base) * (32 - shift) + line.at(base + 1) * shift, 5)
                };
                out.push(if angle < 90 {
                    let idx = (i + 1) * derivative(angle);
                    let base = (idx >> (6 - up_above)) + (j << up_above);
                    let shift = ((idx << up_above) >> 1) & 0x1f;
                    let most = (w + h - 1) << up_above;
                    if base < most {
                        mix(&above, base, shift)
                    } else {
                        above.at(most)
                    }
                } else if angle == 90 {
                    above.at(j)
                } else if angle < 180 {
                    let idx = (j << 6) - (i + 1) * derivative(180 - angle);
                    let base = idx >> (6 - up_above);
                    if base >= -(1 << up_above) {
                        mix(&above, base, ((idx << up_above) >> 1) & 0x1f)
                    } else {
                        let idx = (i << 6) - (j + 1) * derivative(angle - 90);
                        let base = idx >> (6 - up_left);
                        mix(&left, base, ((idx << up_left) >> 1) & 0x1f)
                    }
                } else if angle == 180 {
                    left.at(i)
                } else {
                    let idx = (j + 1) * derivative(270 - angle);
                    let base = (idx >> (6 - up_left)) + (i << up_left);
                    mix(&left, base, ((idx << up_left) >> 1) & 0x1f)
                });
            }
        }
        out
    }
    fn directions<S: Sample>(depth: u32) {
        let mut rng = Rng(5);
        for round in 0..6000 {
            let (wide, high) = (4 << rng.below(5), 4usize << rng.below(5));
            if wide > 4 * high || high > 4 * wide {
                continue;
            }
            let how = How {
                mode: 1 + rng.below(8) as u8,
                turned: rng.below(7) as i8 - 3,
                filter: 0,
                there: [round % 11 != 0, round % 7 != 0],
                even: round % 5 != 0,
                smooth: rng.below(2) == 0,
                inside: [0; 2].map(|_| 4 << rng.below(6)),
                depth,
            };
            let mut around = Around::<S>::default();
            for v in around.above.iter_mut().chain(&mut around.left) {
                *v = S::of(rng.below(1 << depth) as i32);
            }
            around.left[FIRST - 1] = around.above[FIRST - 1];
            let line = |of: &[S]| Line(of.iter().map(|v| v.get()).collect());
            let (above, left) = (line(&around.above), line(&around.left));
            let right = book([wide as i32, high as i32], &how, above, left);
            let stride = wide + 3;
            let mut out = vec![S::default(); stride * high];
            predict(&mut out, stride, [wide, high], &how, &mut around);
            let own = out.chunks(stride).flat_map(|line| &line[..wide]);
            assert!(own.map(|v| v.get()).eq(right), "{wide} x {high}: {how:?}");
        }
    }
    #[test]
    fn directions_are_those_of_the_book() {
        directions::<u8>(8);
        directions::<u16>(10);
        directions::<u16>(12);
    }
    /// What the others come to where that is easily said.
    #[test]
    fn even_surroundings_make_even_blocks() {
        for mode in 0..13 {
            for filter in 0..6 {
                let mut around = Around::<u16>::default();
                around.above.fill(700);
                around.left.fill(700);
                let how = How {
                    mode,
                    turned: 0,
                    filter,
                    there: [true; 2],
                    even: true,
                    smooth: false,
                    inside: [64; 2],
                    depth: 10,
                };
                let mut out = vec![0; 32 * 16];
                predict(&mut out, 32, [32, 16], &how, &mut around);
                assert!(
                    out.iter().all(|v| *v == 700),
                    "mode {mode}, filter {filter}"
                );
            }
        }
    }
    #[test]
    fn chroma_follows_luma() {
        // Luma that rises to the right: chroma rises by its share.
        let luma: Vec<u8> = (0..16 * 16).map(|i| 100 + (i % 16) as u8).collect();
        let mut of = Luma::default();
        of.gather(&luma, 16, [8, 8], [1, 1], [16, 16]);
        let mut out = [50u8; 64];
        of.add(&mut out, 8, 8, 8, 8);
        // (An eighth of eight times what luma has beside its mean: 107.5 there.)
        assert_eq!(out[..8], [43, 45, 47, 49, 51, 53, 55, 57]);
        // Where there is no more luma, the last goes on.
        of.gather(&luma, 16, [8, 8], [1, 1], [8, 8]);
        let mut out = [50u8; 64];
        of.add(&mut out, 8, 8, -8, 8);
        assert_eq!(out[4..8], [out[3]; 4]);
        assert!(out[0] > out[3]);
    }
}
