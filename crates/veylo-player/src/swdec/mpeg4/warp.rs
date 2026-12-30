//! Macroblocks that are taken from another picture as that one moved as a whole, turned or grew (7.8 of
//! ISO/IEC 14496-2).

use super::super::bands::Frame;
use super::super::rows::{Rows, RowsMut};

/// From where the samples of a plane are taken: both numbers of such a place are sums of a first one and of
/// the numbers of its own place, each times what is here, divided by a power of two.
#[derive(Clone, Copy, Default)]
struct Plane {
    first: [i64; 2],
    /// By the sample, and by the line.
    by: [[i64; 2]; 2],
    down: u32,
}
impl Plane {
    /// Before it is divided.
    fn at(&self, x: i64, y: i64) -> [i64; 2] {
        let one = |axis: usize| self.first[axis] + self.by[axis][0] * x + self.by[axis][1] * y;
        [one(0), one(1)]
    }
}
/// How a picture moved. (Places come out in parts of a sample, `2^fine` of them.)
#[derive(Clone, Copy, Default)]
pub(super) struct Warp {
    fine: u32,
    /// All of it went the same way.
    even: bool,
    /// The very first way to tell of it.
    early: bool,
    /// Of luma, and of chroma.
    planes: [Plane; 2],
}
/// The number nearest to `a / b`, the one farther from zero where two are.
fn nearest(a: i64, b: i64) -> i64 {
    (a + b / 2 * a.signum()) / b
}
impl Warp {
    /// `told`: how far up to three corners of the picture went, in halves of a sample: the upper left one,
    /// and the upper right one and the lower left one beyond that. `accuracy`: how fine places are.
    /// `early`: all that is told in places as fine as that (the first DivX 5 did so).
    pub fn new(size: [usize; 2], told: &[[i32; 2]], accuracy: u32, early: bool) -> Self {
        let fine = accuracy + 1;
        // In sixteenths of a sample, of which a place has `1 << rest`.
        let rest = 4 - fine;
        let unit = if early { 1 << rest } else { 8 };
        let told_of = |i: usize| told.get(i).map_or([0; 2], |v| v.map(i64::from));
        let start = told_of(0).map(|v| v * unit);
        let first = start.map(|v| v >> rest);
        let mut planes = [Plane::default(); 2];
        if told.len() < 2 {
            let s = 1 << fine;
            let by = [[s, 0], [0, s]];
            planes =
                [first, first.map(|v| v >> 1 | v & 1)].map(|first| Plane { first, by, down: 0 });
        } else {
            // Where the corners of a picture would be whose sides are the next powers of two: so whoever
            // makes one need not divide.
            let next = |v: usize| (v.max(1) as u64).next_power_of_two().trailing_zeros();
            let sides = size.map(next);
            let corner = |i: usize, axis: usize| {
                let side = size[i].max(1) as i64;
                let far = side * told_of(0)[axis] + (told_of(i + 1)[axis] << sides[i]);
                let own = if i == axis { 16 << sides[i] } else { 0 };
                own + nearest(far * unit, side) - start[axis]
            };
            // By the sample, for all of the picture's width, and by the line for all of its height.
            let (right, mut lower) = ([corner(0, 0), corner(0, 1)], [corner(1, 0), corner(1, 1)]);
            let (mut by_sample, mut by_line, mut long) = (right, lower, sides[0]);
            if told.len() == 2 {
                // (It turned and grew, and nothing else.)
                lower = [-right[1], right[0]];
                by_line = lower;
            } else {
                by_sample = right.map(|v| v << sides[1]);
                by_line = by_line.map(|v| v << sides[0]);
                long += sides[1];
            }
            let whole = 1i64 << long;
            for (c, plane) in planes.iter_mut().enumerate() {
                *plane = Plane {
                    first: std::array::from_fn(|axis| {
                        let both = by_sample[axis] + by_line[axis];
                        match c {
                            0 => start[axis] * whole + (whole << rest >> 1),
                            _ => both + (2 * start[axis] - 16) * whole + (whole << rest << 1),
                        }
                    }),
                    by: std::array::from_fn(|axis| {
                        [by_sample[axis], by_line[axis]].map(|v| v << (2 * c))
                    }),
                    down: long + rest + 2 * c as u32,
                };
            }
        }
        let even = planes.iter().all(|plane| {
            let s = 1 << (fine + plane.down);
            plane.by == [[s, 0], [0, s]]
        });
        Self {
            fine,
            even,
            early,
            planes,
        }
    }
    /// How far a macroblock went, on the whole: in halves of a sample, or in quarters. `reach`: how far
    /// motions go.
    pub fn motion(&self, [column, row]: [usize; 2], quarters: bool, reach: u32) -> [i16; 2] {
        let plane = &self.planes[0];
        let most = 16i64 << reach;
        // (A half is so many parts, as a power of two.)
        let half = self.fine.saturating_sub(1);
        std::array::from_fn(|axis| {
            let v = if self.even {
                let twice = plane.first[axis] >> plane.down << u32::from(quarters);
                match self.early {
                    true => twice / (1 << half),
                    false => nearest(twice, 1 << half),
                }
            } else {
                let mut sum = 0;
                for y in 0..16 {
                    let y = (row * 16 + y) as i64;
                    let mut at = plane.at((column * 16) as i64, y)[axis];
                    for _ in 0..16 {
                        sum += at >> plane.down;
                        at += plane.by[axis][0];
                    }
                }
                // (Less where its samples are: 7.5 beyond the first one, on the whole.)
                let here = ([column, row][axis] * 32 + 15) << (self.fine + 7);
                nearest(sum - here as i64, 1 << (half + 8 - u32::from(quarters)))
            };
            v.clamp(-most, most - 1) as i16
        })
    }
    /// Writes the `N` lines of a macroblock's plane `c`, `N` samples to each, that begins at `(x, y)`.
    /// `down`: what lies in the middle is rounded down; `own`: for what lies beyond the edges.
    pub fn taken<const N: usize, T>(
        &self,
        (from, c): (&Frame<u8, T>, usize),
        [x, y]: [usize; 2],
        down: bool,
        own: &mut [u8],
        (out, stride): (&mut [u8], usize),
    ) {
        /// How large a piece of the other picture may be.
        const MOST: usize = 32;
        let plane = &self.planes[usize::from(c > 0)];
        let (x, y) = (x as i64, y as i64);
        let far = N as i64 - 1;
        let whole = |v: i64| v >> plane.down >> self.fine;
        let corners = [(0, 0), (far, 0), (0, far), (far, far)]
            .map(|(right, lower)| plane.at(x + right, y + lower).map(whole));
        // (The smallest and the largest are among them.)
        let [low, high] = [i64::min, i64::max].map(|of| {
            [0, 1].map(|axis| {
                let [a, b, c, d] = corners.map(|corner| corner[axis]);
                of(of(a, b), of(c, d))
            })
        });
        let fits = (0..2).all(|axis| high[axis] - low[axis] + 2 <= MOST as i64);
        let (parts, all) = ((1i64 << self.fine) - 1, 1u32 << self.fine);
        let more = (1 << (2 * self.fine - 1)) - u32::from(down);
        let mean = |[a, b, c, d]: [u8; 4], across: i64, down: i64| {
            let (across, down) = ((across & parts) as u32, (down & parts) as u32);
            let upper = u32::from(a) * (all - across) + u32::from(b) * across;
            let lower = u32::from(c) * (all - across) + u32::from(d) * across;
            ((upper * (all - down) + lower * down + more) >> (2 * self.fine)) as u8
        };
        let lines = RowsMut::<u8, N>::new(out, stride, N);
        if !fits {
            // (Whoever does that wants to break something.)
            let shape = from.shape;
            let inside = |v: i64, many: usize| v.clamp(0, many as i64 - 1) as usize;
            for (y, out) in (y..).zip(lines) {
                for (x, out) in (x..).zip(out) {
                    let [px, py] = plane.at(x, y).map(|v| v >> plane.down);
                    let (x, y) = (px >> self.fine, py >> self.fine);
                    let line = |y: i64| from.line(c, inside(y, shape.high(c)));
                    let of = |y: i64| [x, x + 1].map(|x| line(y)[inside(x, shape.wide(c))]);
                    let ([a, b], [c, d]) = (of(y), of(y + 1));
                    *out = mean([a, b, c, d], px, py);
                }
            }
            return;
        }
        let place = low.map(|v| v.clamp(-1 << 20, 1 << 20) as i32);
        let many = (high[1] - low[1] + 2) as usize;
        let (from, apart) = from.of_field::<MOST>(None, c, (place[0], place[1]), many, own);
        if self.even {
            // The same weights for all.
            let [px, py] = plane.at(x, y).map(|v| (v >> plane.down & parts) as u16);
            let all = 1u16 << self.fine;
            let by = [
                (all - px) * (all - py),
                px * (all - py),
                (all - px) * py,
                px * py,
            ];
            let (more, fine) = (more as u16, 2 * self.fine);
            let pairs = Rows::<u8, MOST>::new(from, apart, N + 1);
            let lower = Rows::<u8, MOST>::new(&from[apart..], apart, N);
            for ((upper, lower), out) in pairs.zip(lower).zip(lines) {
                for (i, out) in out.iter_mut().enumerate() {
                    let of = |line: &[u8; MOST], i: usize| u16::from(line[i % MOST]);
                    let sum = of(upper, i) * by[0]
                        + of(upper, i + 1) * by[1]
                        + of(lower, i) * by[2]
                        + of(lower, i + 1) * by[3];
                    *out = ((sum + more) >> fine) as u8;
                }
            }
            return;
        }
        for (y, out) in (y..).zip(lines) {
            let mut at = plane.at(x, y);
            for out in out {
                let [px, py] = at.map(|v| v >> plane.down);
                let line = ((py >> self.fine) - low[1]) as usize * apart;
                let first = line + ((px >> self.fine) - low[0]) as usize;
                let of = |at: usize| from.get(at).copied().unwrap_or(0);
                *out = mean(
                    [
                        of(first),
                        of(first + 1),
                        of(first + apart),
                        of(first + apart + 1),
                    ],
                    px,
                    py,
                );
                at = [at[0] + plane.by[0][0], at[1] + plane.by[1][0]];
            }
        }
    }
}
