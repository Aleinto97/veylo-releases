//! The last filter (8.7.3): each coding tree block may lift or press down the samples that lie lower
//! or higher than their neighbours, or those of some brightnesses.

use super::super::bands::Sample;
use super::picture::{Kind, Maker};

/// What is done to a plane of a coding tree block.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Offsets {
    /// 0: nothing; 1: by brightness; from 2 on: by neighbours, which lie beside each sample, above
    /// and below it, or on either diagonal.
    pub kind: u8,
    /// The first of the four bands of brightness, of 32.
    pub band: u8,
    /// Of the four bands; or of samples lower than both neighbours, lower than one, higher than one
    /// and higher than both.
    pub by: [i16; 4],
}

impl<K: Kind> Maker<'_, K> {
    /// Writes lines of plane `c` from line `from` of the picture on to `out`, through the filter.
    pub fn offset_lines(&self, c: usize, from: usize, out: &mut [K::S]) {
        let wide = self.frame.shape.wide(c);
        let halved = self.halved_of(c);
        let side = [0, 1].map(|i| (1usize << self.ctb) >> halved[i]);
        let last = self.frame.shape.high(c) - 1;
        // The lines from before this filter: of the row at hand, or of the one above it.
        let stride = self.stride[c];
        let first = (self.y0 >> halved[1]) as usize;
        let line_at = |y: usize| -> &[K::S] {
            let (rows, line) = match y.checked_sub(first) {
                Some(line) => (&self.own.now, line),
                None => (&self.own.before, y + side[1] - first),
            };
            &rows[c][(line + 1) * stride..][..wide]
        };
        for (y, out) in (from..).zip(out.chunks_exact_mut(wide)) {
            let line = line_at(y);
            out.copy_from_slice(line);
            if !self.plan.smooth || !self.sps.sample_adaptive_offset_enabled_flag {
                continue;
            }
            let row = y / side[1];
            let ctbs = &self.own.ctbs[row * self.columns..][..self.columns];
            for (x, ctb) in ctbs.iter().enumerate() {
                let offsets = &ctb.offsets[c];
                if offsets.kind == 0 {
                    continue;
                }
                let from = x * side[0];
                let to = (from + side[0]).min(wide);
                let top = self.top[usize::from(c > 0)];
                if offsets.kind == 1 {
                    let down = self.depth[usize::from(c > 0)] - 5;
                    bands(&mut out[from..to], offsets, down, top);
                } else {
                    let (dx, dy) = match offsets.kind {
                        2 => (1, 0),
                        3 => (0, 1),
                        4 => (1, 1),
                        _ => (-1, 1),
                    };
                    // Nothing is known of what lies beyond the picture.
                    if dy == 1 && (y == 0 || y == last) {
                        continue;
                    }
                    let (above, below) = match dy {
                        0 => (line, line),
                        _ => (line_at(y - 1), line_at(y + 1)),
                    };
                    let lines = Lines { above, line, below };
                    let inside = match dx {
                        0 => from..to,
                        _ => from.max(1)..to.min(wide - 1),
                    };
                    neighbours(out, &lines, inside, dx, offsets, top);
                    self.keep_apart(c, (x, y), (dx, dy), line, out);
                }
                if ctb.plain {
                    self.keep_plain(c, y, line, out, from..to);
                }
            }
        }
    }

    /// Samples whose neighbours are of another slice or tile, across whose edges no filter reaches,
    /// are as they were.
    fn keep_apart(
        &self,
        c: usize,
        (x, y): (usize, usize),
        (dx, dy): (isize, isize),
        line: &[K::S],
        out: &mut [K::S],
    ) {
        let halved = self.halved_of(c);
        let side = [0, 1].map(|i| (1usize << self.ctb) >> halved[i]);
        let row = y / side[1];
        let (first, last) = (y % side[1] == 0, y % side[1] == side[1] - 1);
        let own = row * self.columns + x;
        // (Mostly there is one slice, or its edges are smoothed as any other.)
        if !self.divided {
            return;
        }
        let from = x * side[0];
        let to = (from + side[0]).min(line.len());
        let columns = self.columns;
        // Whether the filter does not reach from this block to the one so many columns and rows on.
        let cut = |cx: isize, cy: isize| {
            let at = (x as isize + cx, row as isize + cy);
            let inside = at.0 >= 0 && at.1 >= 0 && (at.0 as usize) < columns;
            if !inside || at.1 as usize >= self.rows {
                return false;
            }
            !self.reaches(own, at.1 as usize * columns + at.0 as usize)
        };
        let mut keep = |range: std::ops::Range<usize>| {
            out[range.clone()].copy_from_slice(&line[range]);
        };
        for sign in [-1, 1] {
            let (nx, ny) = (dx * sign, dy * sign);
            let cy = match ny {
                -1 if first => -1,
                1 if last => 1,
                _ => 0,
            };
            // The samples whose neighbour lies in the block right above or below, or in this one.
            let (mut a, mut b) = (from, to);
            if nx == -1 {
                if cut(-1, cy) {
                    keep(from..from + 1);
                }
                a += 1;
            } else if nx == 1 {
                if cut(1, cy) {
                    keep(to - 1..to);
                }
                b -= 1;
            }
            if cy != 0 && a < b && cut(0, cy) {
                keep(a..b);
            }
        }
    }
    /// Whether this filter reaches from one coding tree block to another.
    fn reaches(&self, own: usize, other: usize) -> bool {
        let layout = self.layout;
        if layout.tile[own] != layout.tile[other]
            && !self.pps.loop_filter_across_tiles_enabled_flag
        {
            return false;
        }
        let ctbs = &self.own.ctbs;
        if ctbs[own].slice == ctbs[other].slice {
            return true;
        }
        // The later one of the two decides.
        let later = if layout.order[own] > layout.order[other] {
            own
        } else {
            other
        };
        self.slice_of(later)
            .is_none_or(|slice| slice.header.slice_loop_filter_across_slices_enabled_flag)
    }

    /// Blocks whose samples are to stay as they are.
    fn keep_plain(
        &self,
        c: usize,
        y: usize,
        line: &[K::S],
        out: &mut [K::S],
        range: std::ops::Range<usize>,
    ) {
        let halved = self.halved_of(c);
        let y = y << halved[1];
        let plain = &self.own.plain;
        let row = (y >> 3) * self.w8;
        let step = 8usize >> halved[0];
        for x in range.step_by(step) {
            if plain[row + x / step] {
                let to = (x + step).min(line.len());
                out[x..to].copy_from_slice(&line[x..to]);
            }
        }
    }
}

struct Lines<'a, S> {
    above: &'a [S],
    line: &'a [S],
    below: &'a [S],
}

fn bands<S: Sample>(out: &mut [S], offsets: &Offsets, down: u32, top: i32) {
    let mut by = [0i32; 32];
    for (i, v) in offsets.by.iter().enumerate() {
        by[(usize::from(offsets.band) + i) & 31] = i32::from(*v);
    }
    for v in out {
        let old = v.get();
        *v = S::of((old + by[(old >> down) as usize & 31]).clamp(0, top));
    }
}

/// The samples `inside` a line, by how they lie to their two neighbours.
fn neighbours<S: Sample>(
    out: &mut [S],
    lines: &Lines<S>,
    inside: std::ops::Range<usize>,
    dx: isize,
    offsets: &Offsets,
    top: i32,
) {
    if inside.is_empty() {
        return;
    }
    let of = |by: isize| {
        let from = inside.start.wrapping_add_signed(by);
        from..from + inside.len()
    };
    let (a, b) = (&lines.above[of(-dx)], &lines.below[of(dx)]);
    let [low, lower, higher, high] = offsets.by;
    // By how many of the two it is higher than, less those it is lower than, from -2 on.
    let by = [low, lower, 0, higher, high];
    let (v, out) = (&lines.line[inside.clone()], &mut out[inside]);
    // (16 bits hold samples of up to 14.)
    if top < 1 << 14 {
        lift(out, v, a, b, by, top as i16);
    } else {
        lift(out, v, a, b, by.map(i32::from), top);
    }
}
#[inline(never)]
fn lift<S: Sample, V: Number>(out: &mut [S], v: &[S], a: &[S], b: &[S], by: [V; 5], top: V) {
    let n = out.len();
    let (v, a, b) = (&v[..n], &a[..n], &b[..n]);
    for i in 0..n {
        let [v, a, b] = [v[i], a[i], b[i]].map(V::from_sample);
        // (Without a table: so the processor takes many at a time.)
        let more = V::of_sign(v.against(a) + v.against(b), by);
        out[i] = v.lifted(more, top);
    }
}

/// A number samples are compared as.
pub(super) trait Number: Copy {
    fn from_sample<S: Sample>(v: S) -> Self;
    /// -1 where it is the lesser one, 1 where it is the greater.
    fn against(self, other: Self) -> i16;
    /// The one of the five that belongs to a number from -2 on.
    fn of_sign(sign: i16, by: [Self; 5]) -> Self;
    fn lifted<S: Sample>(self, more: Self, top: Self) -> S;
}
macro_rules! number {
    ($int:ty) => {
        impl Number for $int {
            #[inline(always)]
            fn from_sample<S: Sample>(v: S) -> Self {
                v.get() as Self
            }
            #[inline(always)]
            fn against(self, other: Self) -> i16 {
                i16::from(self > other) - i16::from(self < other)
            }
            #[inline(always)]
            fn of_sign(sign: i16, by: [Self; 5]) -> Self {
                let mut more = 0;
                for (k, by) in by.into_iter().enumerate() {
                    more |= if sign == k as i16 - 2 { by } else { 0 };
                }
                more
            }
            #[inline(always)]
            fn lifted<S: Sample>(self, more: Self, top: Self) -> S {
                S::of((self + more).max(0).min(top) as i32)
            }
        }
    };
}
number!(i16);
number!(i32);
