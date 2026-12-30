//! Blocks that need no other picture go over into each other (8.5 of SMPTE ST 421): two samples on either
//! side of an edge between two of them are mixed, before they are cut off to bytes.

use super::super::lanes::{turned, I16x8};
use super::edges::Lines;

/// A row of macroblocks of a plane on its way: numbers as the transform leaves them, and before them the last
/// two lines of the row above.
#[derive(Default)]
struct Row {
    lines: Vec<i16>,
    /// How far it is from one line to the next.
    stride: usize,
    /// Its lines.
    high: usize,
    /// Which blocks are mixed with others: of the last lines of the row above, and of this one, which has one
    /// or two of them one below the other.
    these: Vec<u8>,
}
/// (Of blocks: eight samples to either side.)
const LAST: u8 = 1;
const FIRST: u8 = 2;
impl Row {
    fn begin(&mut self, wide: usize, high: usize) {
        *self = Self {
            stride: wide,
            high,
            lines: std::mem::take(&mut self.lines),
            these: std::mem::take(&mut self.these),
        };
        self.lines.clear();
        self.lines.resize(wide * (high + 2), 0);
        self.these.clear();
        self.these.resize(wide / 8, 0);
    }
    /// The next row comes: what is there of the last one is above it.
    fn next(&mut self, cut: bool) {
        let from = self.stride * self.high;
        self.lines.copy_within(from.., 0);
        let below = FIRST << (self.high / 8 - 1);
        for these in &mut self.these {
            *these = u8::from(!cut && *these & below > 0) * LAST;
        }
    }
    fn eight(&self, line: usize, x: usize) -> I16x8 {
        let from = &self.lines[line * self.stride + x..];
        I16x8::of(*from.first_chunk().expect("eight at least"))
    }
    fn put(&mut self, line: usize, x: usize, v: I16x8) {
        let to = &mut self.lines[line * self.stride + x..];
        *to.first_chunk_mut().expect("eight at least") = v.get();
    }
    /// Mixes blocks with those beside them: the two before and the two behind each edge, eight lines at once.
    fn beside(&mut self) {
        for (y, bit) in [(2, FIRST), (10, FIRST << 1)] {
            if y > self.high {
                break;
            }
            for i in 1..self.these.len() {
                if self.these[i - 1] & self.these[i] & bit == 0 {
                    continue;
                }
                let x = i * 8 - 4;
                let mut v = turned(std::array::from_fn(|k| self.eight(y + k, x)));
                mixed(&mut v);
                for (k, v) in turned(v).into_iter().enumerate() {
                    self.put(y + k, x, v);
                }
            }
        }
    }
    /// And with those above and below. `above`: with those of the row above, too.
    fn below(&mut self) {
        for (y, bit) in [(0, LAST), (8, FIRST)] {
            if y + 2 >= self.high {
                break;
            }
            for i in 0..self.these.len() {
                if self.these[i] & (bit | bit << 1) != bit | bit << 1 {
                    continue;
                }
                let mut v = [I16x8::all(0); 8];
                for (k, v) in v[2..6].iter_mut().enumerate() {
                    *v = self.eight(y + k, i * 8);
                }
                mixed(&mut v);
                for (k, v) in v[2..6].iter().enumerate() {
                    self.put(y + k, i * 8, *v);
                }
            }
        }
    }
}
/// The four in the middle, eight times. (What is rounded up in one line, or column, is rounded down in the
/// next one.)
#[inline(always)]
fn mixed(v: &mut [I16x8; 8]) {
    let [a, b, c, d] = [v[2], v[3], v[4], v[5]];
    let one = I16x8::of([4, 3, 4, 3, 4, 3, 4, 3]);
    let other = I16x8::of([3, 4, 3, 4, 3, 4, 3, 4]);
    let (outer, inner) = (a.sub(d), a.add(b).sub(c).sub(d));
    let up = |v: I16x8| v.up::<3>();
    v[2] = up(a).sub(outer).add(one).down::<3>();
    v[3] = up(b).sub(inner).add(other).down::<3>();
    v[4] = up(c).add(inner).add(one).down::<3>();
    v[5] = up(d).add(outer).add(other).down::<3>();
}

/// The same for all three planes.
#[derive(Default)]
pub(super) struct Lap {
    planes: [Row; 3],
    /// Blocks of this row wait here.
    some: bool,
    /// And the last lines of the row above did.
    above: bool,
}
impl Lap {
    /// A picture begins, so many macroblocks wide.
    pub fn begin(&mut self, columns: usize) {
        for (c, plane) in self.planes.iter_mut().enumerate() {
            let size = if c == 0 { 16 } else { 8 };
            plane.begin(columns * size, size);
        }
        (self.some, self.above) = (false, false);
    }
    /// The next row of macroblocks comes. `cut`: nothing above it belongs to it.
    pub fn next(&mut self, cut: bool) {
        if self.some || self.above {
            for plane in &mut self.planes {
                plane.next(cut);
            }
        }
        (self.above, self.some) = (self.some && !cut, false);
    }
    /// A block whose lines lie `step` apart, from line `y` of its plane on.
    #[inline(always)]
    pub fn put(&mut self, c: usize, [x, y]: [usize; 2], step: usize, lines: [I16x8; 8]) {
        let plane = &mut self.planes[c];
        for (i, line) in lines.into_iter().enumerate() {
            plane.put(2 + y + i * step, x, line);
        }
        // (Of those with their lines apart both of a macroblock come, one from the second line on.)
        let bit = match step {
            1 => FIRST << (y / 8),
            _ => FIRST << y,
        };
        plane.these[x / 8] |= bit;
        self.some = true;
    }
    /// Mixes what waits, and writes it. `down`: also with what is above and below. `lines`: where each
    /// plane's row of macroblocks begins.
    pub fn over(&mut self, planes: &mut [Lines; 3], y: isize, down: bool) {
        if !self.some {
            return;
        }
        for (c, (row, out)) in self.planes.iter_mut().zip(planes).enumerate() {
            let y = if c == 0 { y * 16 } else { y * 8 };
            row.beside();
            if down {
                row.below();
            }
            for i in 0..row.these.len() {
                let these = row.these[i];
                let mut write = |from: usize, many: usize| {
                    for k in from..from + many {
                        let line = row.eight(k, i * 8).add_most(I16x8::all(128)).bytes();
                        out.put(i * 8, y + k as isize - 2, line);
                    }
                };
                if down && these & 3 == 3 {
                    write(0, 2);
                }
                for (block, bit) in [FIRST, FIRST << 1].into_iter().enumerate() {
                    if these & bit > 0 {
                        write(2 + block * 8, 8);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As the standard has it: a matrix for each four samples, and what is added to round them.
    #[test]
    fn four_samples_are_mixed() {
        let v: [[i16; 8]; 4] = [
            [500, -20, 3, 7, 0, -512, 511, 1],
            [40, -21, 90, -7, 1, 511, 300, 2],
            [-60, -300, 2, 8, 1, -100, -511, 3],
            [-500, 77, 5, 90, 0, 45, 5, 4],
        ];
        let mut lanes = [I16x8::all(0); 8];
        for (lane, v) in lanes[2..6].iter_mut().zip(v) {
            *lane = I16x8::of(v);
        }
        mixed(&mut lanes);
        for k in 0..8 {
            let [a, b, c, d] = v.map(|v| i32::from(v[k]));
            let (one, other) = if k % 2 == 0 { (4, 3) } else { (3, 4) };
            let right = [
                (7 * a + d + one) >> 3,
                (-a + 7 * b + c + d + other) >> 3,
                (a + b + 7 * c - d + one) >> 3,
                (a + 7 * d + other) >> 3,
            ];
            assert_eq!([2, 3, 4, 5].map(|i| i32::from(lanes[i].get()[k])), right);
        }
    }
}
