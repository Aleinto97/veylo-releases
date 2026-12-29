//! What a picture lost is brought back at the end (7.17), unit by unit: by a filter down and one across
//! that the stream tells, or by how even the samples around each are.

use super::super::bands::Sample;

/// How many samples around a stretch are looked at, and the longest stretch there is.
pub(super) const AROUND: usize = 3;
pub(super) const LINES: usize = 64;
/// Room to work in, kept from one stretch to the next: what is in it is nobody's.
pub(super) struct Work {
    rows: Vec<i32>,
    /// Of the filters by what is around: how much a sample itself counts, and what is added, and what
    /// comes out.
    own: Vec<i32>,
    more: Vec<i32>,
    flat: [Vec<i32>; 2],
}
impl Default for Work {
    fn default() -> Self {
        Self {
            rows: Vec::new(),
            own: Vec::new(),
            more: Vec::new(),
            flat: [Vec::new(), Vec::new()],
        }
    }
}

/// A stretch of a plane: `from` has it with [`AROUND`] samples and lines on every side, whose lines lie
/// `stride` apart.
pub(super) struct Stretch<'a, S> {
    pub from: &'a [S],
    pub stride: usize,
    pub size: [usize; 2],
    pub depth: u32,
}
impl<S: Sample> Stretch<'_, S> {
    fn at(&self, x: usize, y: usize) -> i32 {
        self.from[y * self.stride + x].get()
    }
    /// As it is.
    pub fn copy(&self, out: &mut [S], stride: usize) {
        for (y, out) in out.chunks_mut(stride).take(self.size[1]).enumerate() {
            let line = &self.from[(y + AROUND) * self.stride + AROUND..];
            out[..self.size[0]].copy_from_slice(&line[..self.size[0]]);
        }
    }
    /// By a filter down and one across, three numbers of each (7.17.4).
    pub fn wiener(&self, work: &mut Work, by: [[i8; 3]; 2], out: &mut [S], stride: usize) {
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
    pub fn guided(&self, work: &mut Work, set: u8, by: [i8; 2], out: &mut [S], stride: usize) {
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
    fn even(&self, work: &mut Work, reach: usize, strength: i32, which: usize) {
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
        let Work { own, more, flat, .. } = work;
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
