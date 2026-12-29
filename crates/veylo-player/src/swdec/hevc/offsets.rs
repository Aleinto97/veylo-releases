//! The last filter (8.7.3): each coding tree block may lift or press down the samples that lie lower
//! or higher than their neighbours, or those of some brightnesses.

use super::super::bands::Sample;
#[cfg(target_arch = "x86_64")]
use super::super::kit::Avx2;
use super::super::kit::Usual;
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
        for (y, out) in (from..).zip(out.chunks_exact_mut(wide)) {
            out.copy_from_slice(self.line_before(c, y));
        }
        if !self.plan.smooth || !self.sps.sample_adaptive_offset_enabled_flag {
            return;
        }
        // They may be of two rows of coding tree blocks.
        let high = (1usize << self.ctb) >> self.halved_of(c)[1];
        let to = from + out.len() / wide;
        let mut y = from;
        while y < to {
            let row = y / high;
            let end = to.min((row + 1) * high);
            let out = &mut out[(y - from) * wide..(end - from) * wide];
            for x in 0..self.columns {
                if self.own.ctbs[row * self.columns + x].offsets[c].kind != 0 {
                    self.offset_block(c, (x, row), y, out);
                }
            }
            y = end;
        }
    }
    /// A line of the picture from before this filter: of the row at hand, or of the one above it.
    #[inline(always)]
    fn line_before(&self, c: usize, y: usize) -> &[K::S] {
        let halved = self.halved_of(c)[1];
        let (first, high) = ((self.y0 >> halved) as usize, (1usize << self.ctb) >> halved);
        let (rows, line) = match y.checked_sub(first) {
            Some(line) => (&self.own.now, line),
            None => (&self.own.before, y + high - first),
        };
        &rows[c][(line + 1) * self.stride[c]..][..self.frame.shape.wide(c)]
    }
    /// The lines of a coding tree block from line `from` of the picture on, as many as `out` has.
    fn offset_block(&self, c: usize, (x, row): (usize, usize), from: usize, out: &mut [K::S]) {
        let shape = self.frame.shape;
        let (wide, last) = (shape.wide(c), shape.high(c) - 1);
        let ctb = &self.own.ctbs[row * self.columns + x];
        let offsets = &ctb.offsets[c];
        let side = (1usize << self.ctb) >> self.halved_of(c)[0];
        let own = x * side..((x + 1) * side).min(wide);
        let chroma = usize::from(c > 0);
        let (top, depth) = (self.top[chroma], self.depth[chroma]);
        let (dx, dy) = match offsets.kind {
            2 => (1, 0),
            3 => (0, 1),
            4 => (1, 1),
            _ => (-1, 1),
        };
        // Nothing is known of what lies beyond the picture.
        let inside = match dx {
            0 => own.clone(),
            _ => own.start.max(1)..own.end.min(wide - 1),
        };
        for (y, out) in (from..).zip(out.chunks_exact_mut(wide)) {
            let line = self.line_before(c, y);
            if offsets.kind == 1 {
                bands(&mut out[own.clone()], offsets, depth - 5, top);
            } else if dy == 0 || (y > 0 && y < last) {
                let (above, below) = match dy {
                    0 => (line, line),
                    _ => (self.line_before(c, y - 1), self.line_before(c, y + 1)),
                };
                let lines = Lines { above, line, below };
                neighbours(out, &lines, inside.clone(), dx, offsets, top);
                if self.divided {
                    self.keep_apart(c, (x, y), (dx, dy), line, out);
                }
            }
            if ctb.plain {
                self.keep_plain(c, y, line, out, own.clone());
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
        if layout.tile[own] != layout.tile[other] && !self.pps.loop_filter_across_tiles_enabled_flag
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
    let others = [&lines.above[of(-dx)], &lines.below[of(dx)]];
    let line = &lines.line[inside.clone()];
    lift(&mut out[inside], line, others, offsets.by, top);
}
/// [`Sample::lift`] as this processor does it best.
fn lift<S: Sample>(out: &mut [S], v: &[S], others: [&[S]; 2], by: [i16; 4], top: i32) {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2")]
        fn wide<S: Sample>(
            kit: Avx2,
            out: &mut [S],
            v: &[S],
            others: [&[S]; 2],
            by: [i16; 4],
            top: i32,
        ) {
            S::lift(kit, out, v, others, by, top);
        }
        if let Some(kit) = Avx2::there() {
            // SAFETY: the processor has what the function is made for.
            return unsafe { wide(kit, out, v, others, by, top) };
        }
    }
    S::lift(Usual, out, v, others, by, top);
}
