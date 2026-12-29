//! What is done to a row of superblocks once it is made and its edges are smoothed: it is filtered
//! against ringing (7.15), made as wide as it should be (7.16), restored (7.17), and handed over.
//!
//! All of it lags eight lines of luma behind: what lies lower changes with the next row. So it goes in
//! stripes of 64 lines that begin eight lines before a row of blocks of 64 x 64.

use super::super::bands::{Band, Frame, Sample, Shape, Shelf};
use super::picture::{Window, AFTER, BEFORE};
use super::read::{Column, Restored, Rules};
use super::restore::{self, Stretch, AROUND};
use super::ringing::{direction, of_chroma, Block, Rung, Strength};
use super::wider::Wider;

/// How many lines of luma it lags behind.
const LAG: usize = 8;

/// How strongly luma and chroma are filtered against ringing: along, and beside.
type Strengths = [[i32; 2]; 2];

pub(super) struct Finish<S: Sample> {
    /// How many blocks of 8 x 8 of luma there are in a line, and which have no coefficients.
    columns: usize,
    empty: Vec<bool>,
    /// The strength for each block of 64 x 64, less than 0 for none.
    ringing: Vec<i8>,
    strengths: [Strengths; 8],
    damping: u32,
    /// Something is filtered against ringing.
    rings: bool,
    /// The direction of each block of 8 x 8 of the stripe at hand, and how clear it is.
    ways: Vec<(u8, i32)>,
    /// How each unit of a plane is restored, how many there are in a line, and how long one is; and
    /// that there are any that are.
    units: [Vec<Restored>; 3],
    units_wide: [usize; 3],
    unit: [usize; 3],
    restored: [bool; 3],
    wider: Option<[Wider; 3]>,
    /// Up to the end of the last block, in samples of luma.
    whole: [usize; 2],
    /// Nothing at all is done but to hand it over: then at once.
    plain: bool,
    depth: u32,
    /// A stripe of a plane that is filtered, and that is as wide as it should be, with what is around.
    clean: Vec<S>,
    wide: Vec<S>,
    work: restore::Work,
    /// The bands that are not whole yet, and the number of the first.
    bands: Vec<Band<S>>,
    first: usize,
}
impl<S: Sample> Default for Finish<S> {
    fn default() -> Self {
        Self {
            columns: 0,
            empty: Vec::new(),
            ringing: Vec::new(),
            strengths: Default::default(),
            damping: 0,
            rings: false,
            ways: Vec::new(),
            units: Default::default(),
            units_wide: [0; 3],
            unit: [0; 3],
            restored: [false; 3],
            wider: None,
            whole: [0; 2],
            plain: true,
            depth: 8,
            clean: Vec::new(),
            wide: Vec::new(),
            work: restore::Work::default(),
            bands: Vec::new(),
            first: 0,
        }
    }
}
impl<S: Rung> Finish<S> {
    /// Makes ready for a picture. `side`: how many blocks of 4 x 4 a superblock has a side.
    pub fn begin(&mut self, rules: &Rules, shape: Shape, said: &[Column], side: usize) {
        let header = &rules.header;
        self.columns = rules.columns / 2;
        self.empty.clear();
        self.empty.resize(self.columns * (rules.rows / 2), true);
        let columns = rules.columns.div_ceil(16);
        self.ringing.clear();
        self.ringing.resize(columns * rules.rows.div_ceil(16), -1);
        for tile in said {
            let (row, column) = (tile.rows.start / 16, tile.columns.start / 16);
            let long = tile.columns.len().div_ceil(16);
            for (i, part) in tile.parts.iter().enumerate() {
                let first = row + i * (side / 16);
                for (y, line) in part.ringing.chunks_exact(long).enumerate() {
                    let at = (first + y) * columns + column;
                    if let Some(out) = self.ringing.get_mut(at..at + long) {
                        out.copy_from_slice(line);
                    }
                }
            }
        }
        let cdef = &header.cdef;
        self.rings = rules.sequence.enable_cdef && !header.coded_lossless && !header.allow_intrabc;
        self.damping = u32::from(cdef.damping_minus_3) + 3;
        self.strengths = std::array::from_fn(|i| {
            // (Three stands for four.)
            let beside = |v: u8| i32::from(v) + i32::from(v == 3);
            [
                [i32::from(cdef.y_pri_strength[i]), beside(cdef.y_sec_strength[i])],
                [i32::from(cdef.uv_pri_strength[i]), beside(cdef.uv_sec_strength[i])],
            ]
        });
        for c in 0..3 {
            let some = c < shape.planes && header.lr.frame_restoration_type[c] != 0;
            self.restored[c] = some && !header.allow_intrabc && !header.all_lossless;
            self.unit[c] = rules.unit(c);
            let [wide, high] = rules.units_of(c);
            self.units_wide[c] = wide;
            self.units[c].clear();
            self.units[c].resize(if some { wide * high } else { 0 }, Restored::Not);
        }
        for unit in said.iter().flat_map(|tile| &tile.parts).flat_map(|part| &part.units) {
            let c = usize::from(unit.plane);
            let at = usize::from(unit.row) * self.units_wide[c] + usize::from(unit.column);
            if let Some(place) = self.units[c].get_mut(at) {
                *place = unit.how;
            }
        }
        self.wider = header.use_superres.then(|| {
            [0, 1, 2].map(|c| {
                let across = shape.halved(c)[0];
                let from = (header.frame_width as usize + (1 << across >> 1)) >> across;
                Wider::new(from, shape.wide(c), (rules.columns * 4) >> across)
            })
        });
        self.whole = [rules.columns * 4, rules.rows * 4];
        let smoothed = header.loop_filter.level[0] > 0 || header.loop_filter.level[1] > 0;
        self.plain = !smoothed && !self.rings && !header.lr.uses_lr;
        self.depth = rules.depth;
        self.bands.clear();
        self.first = 0;
    }
    /// A block has coefficients.
    pub fn some(&mut self, row: usize, column: usize, [wide, high]: [usize; 2]) {
        let lines = self.empty.chunks_exact_mut(self.columns).skip(row / 2);
        for line in lines.take(high.div_ceil(2)) {
            let end = (column / 2 + wide.div_ceil(2)).min(line.len());
            line[column / 2..end].fill(false);
        }
    }
    /// Finishes what can be of a row that begins at line `top` of luma, or all that is `last`.
    pub fn row(
        &mut self,
        window: &Window<S>,
        frame: &Frame<S, ()>,
        shelf: &Shelf<S>,
        top: usize,
        last: bool,
    ) {
        let shape = frame.shape;
        let lag = if self.plain { 0 } else { LAG };
        let side = window.planes[0].len() / window.stride[0] - BEFORE - AFTER;
        let mut from = if top == 0 { 0 } else { top - lag };
        let end = if last { shape.high } else { top + side - lag };
        while from < end {
            // (Up to where the next stripe begins.)
            let to = ((from + lag) / 64 * 64 + 64 - lag).min(end);
            while (self.first + self.bands.len()) * 64 < to {
                self.bands.push(shelf.take(shape));
            }
            if self.rings {
                self.directions(window, [from, to], top);
            }
            for c in 0..shape.planes {
                self.stripe(window, shape, c, [from, to], top);
            }
            from = to;
            while self.first * 64 + 64 <= from && !self.bands.is_empty() {
                frame.give(self.first, self.bands.remove(0));
                self.first += 1;
            }
        }
        if last && !self.bands.is_empty() {
            frame.give(self.first, self.bands.remove(0));
        }
    }
    /// Lines `from` to `to` of luma, or what they are of plane `c`.
    fn stripe(
        &mut self,
        window: &Window<S>,
        shape: Shape,
        c: usize,
        [from, to]: [usize; 2],
        top: usize,
    ) {
        let [across, down] = shape.halved(c);
        let stride = window.stride[c];
        let plane = &window.planes[c];
        // Where a line of the picture lies among those at hand.
        let line = |y: usize| (y + (BEFORE >> down) - (top >> down)) * stride;
        let whole = [self.whole[0] >> across, self.whole[1] >> down];
        let (first, end) = (from >> down, (to + (1 << down) - 1) >> down);
        let end = end.min(shape.high(c));
        let (direct, wide) = (!self.restored[c] && self.wider.is_none(), shape.wide(c));
        // Filtered against ringing: to where it belongs, or where it is worked on.
        let room = whole[0] + 2 * AROUND + 8;
        let mut clean = std::mem::take(&mut self.clean);
        let mut bands = std::mem::take(&mut self.bands);
        if !direct {
            clean.clear();
            clean.resize(room * (restore::LINES + 2 * AROUND), S::default());
        }
        let high = 8 >> down;
        for y in (first..end).step_by(high) {
            let (out, out_stride) = if direct {
                let (stride, band) = (shape.stride(c), shape.band(c));
                let band_lines = &mut bands[(y >> band) - self.first][c];
                (&mut band_lines[(y & ((1 << band) - 1)) * stride..], stride)
            } else {
                (&mut clean[(y - first + AROUND) * room + AROUND..], room)
            };
            if !self.rings {
                let lines = plane[line(y)..].chunks(stride).take(high);
                let long = whole[0].min(out_stride);
                for (out, line) in out.chunks_mut(out_stride).zip(lines) {
                    out[..long].copy_from_slice(&line[..long]);
                }
                continue;
            }
            self.eights(window, shape, c, (y, y - first, top), out, out_stride);
        }
        if direct {
            (self.clean, self.bands) = (clean, bands);
            return;
        }
        // As wide as it should be.
        let top_sample = (1 << self.depth) - 1;
        let (mut own, mut own_room) = (&mut clean, room);
        let mut grown = std::mem::take(&mut self.wide);
        if let Some(wider) = &self.wider {
            own_room = wide + 2 * AROUND + 8;
            grown.clear();
            grown.resize(own_room * (restore::LINES + 2 * AROUND), S::default());
            for y in AROUND..AROUND + end - first {
                let line = &own[y * room + AROUND..][..whole[0]];
                let out = &mut grown[y * own_room + AROUND..];
                wider[c].line(line, out, top_sample);
            }
            own = &mut grown;
        }
        let first_band = self.first;
        let (out_stride, band) = (shape.stride(c), shape.band(c));
        let mut out = |y: usize, x: usize, line: &[S]| {
            let lines = &mut bands[(y >> band) - first_band][c];
            let at = (y & ((1 << band) - 1)) * out_stride + x;
            lines[at..at + line.len()].copy_from_slice(line);
        };
        if !self.restored[c] {
            for y in first..end {
                let line = &own[(y - first + AROUND) * own_room + AROUND..];
                out(y, 0, &line[..wide]);
            }
        } else {
            // What is around it: two lines from before anything was done against ringing, the farther
            // one twice; or, where the picture ends, its last line again and again.
            let last = shape.high(c) - 1;
            for i in 0..AROUND {
                let above = first.checked_sub((AROUND - i).min(2));
                let below = end + i.min(1);
                for (at, there) in [
                    (i, above),
                    (AROUND + end - first + i, (below <= last).then_some(below)),
                ] {
                    let at = at * own_room + AROUND;
                    match there {
                        Some(y) => {
                            let line = &plane[line(y)..];
                            match &self.wider {
                                Some(wider) => {
                                    let line = &line[..whole[0]];
                                    wider[c].line(line, &mut own[at..], top_sample);
                                }
                                None => own[at..at + wide].copy_from_slice(&line[..wide]),
                            }
                        }
                        None => {
                            let from = match at / own_room < AROUND {
                                true => AROUND,
                                false => AROUND + last - first,
                            };
                            let from = from * own_room + AROUND;
                            own.copy_within(from..from + wide, at);
                        }
                    }
                }
            }
            for line in own.chunks_exact_mut(own_room) {
                let (left, right) = (line[AROUND], line[AROUND + wide - 1]);
                line[..AROUND].fill(left);
                line[AROUND + wide..].fill(right);
            }
            let unit = self.unit[c];
            let units_high = self.units[c].len() / self.units_wide[c];
            let row = ((from + LAG) / 64 * 64 >> down) / unit;
            let units = &self.units[c][row.min(units_high - 1) * self.units_wide[c]..];
            let units = &units[..self.units_wide[c]];
            let mut made = vec![S::default(); (unit * 2).max(wide) * (end - first)];
            for (i, how) in units.iter().enumerate() {
                let x = i * unit;
                let long = if i + 1 == units.len() { wide - x } else { unit };
                let stretch = Stretch {
                    from: &own[x..],
                    stride: own_room,
                    size: [long, end - first],
                    depth: self.depth,
                };
                match how {
                    Restored::Not => stretch.copy(&mut made, long),
                    Restored::Wiener(by) => stretch.wiener(&mut self.work, *by, &mut made, long),
                    Restored::Guided(set, by) => {
                        stretch.guided(&mut self.work, *set, *by, &mut made, long);
                    }
                }
                for (y, line) in (first..end).zip(made.chunks_exact(long)) {
                    out(y, x, line);
                }
            }
        }
        (self.wide, self.clean, self.bands) = (grown, clean, bands);
    }
    /// Finds the directions of the blocks of a stripe that are filtered along them.
    fn directions(&mut self, window: &Window<S>, [from, to]: [usize; 2], top: usize) {
        let stride = window.stride[0];
        self.ways.clear();
        for y in (from..to).step_by(8) {
            let row = y / 8;
            let empty = &self.empty[row * self.columns..][..self.columns];
            let which = &self.ringing[row / 8 * self.columns.div_ceil(8)..];
            let lines = &window.planes[0][(y + BEFORE - top) * stride..];
            for (eights, which) in empty.chunks(8).enumerate().zip(which) {
                let (first, empty) = (eights.0 * 8, eights.1);
                let along = match which {
                    0.. => self.strengths[*which as usize & 7].map(|by| by[0]),
                    _ => [0; 2],
                };
                for (i, empty) in empty.iter().enumerate() {
                    self.ways.push(match along != [0; 2] && !empty {
                        true => {
                            let from = &lines[(first + i) * 8..];
                            let (way, clear) = direction(from, stride, self.depth);
                            (way as u8, clear)
                        }
                        false => (0, 0),
                    });
                }
            }
        }
    }
    /// A line of blocks of 8 x 8 of luma, filtered against ringing: from line `y` of plane `c` on, the
    /// `into`-th one of its stripe.
    fn eights(
        &self,
        window: &Window<S>,
        shape: Shape,
        c: usize,
        (y, into, top): (usize, usize, usize),
        out: &mut [S],
        out_stride: usize,
    ) {
        let halved = shape.halved(c);
        let [across, down] = halved;
        let row = (y << down) / 8;
        let whole = [self.whole[0] >> across, self.whole[1] >> down];
        let (wide, high) = (8 >> across, 8 >> down);
        let stride = window.stride[c];
        let from = (y + (BEFORE >> down) - (top >> down)) * stride;
        let ways = &self.ways[(into << down) / 8 * self.columns..][..self.columns];
        let empty = &self.empty[row * self.columns..][..self.columns];
        let which = &self.ringing[row / 8 * self.columns.div_ceil(8)..];
        let up = self.depth - 8;
        // (Blocks that are not filtered are copied together, as many as lie beside each other.)
        let copy = |out: &mut [S], these: std::ops::Range<usize>| {
            let (first, end) = (these.start * wide, these.end * wide);
            if first == end {
                return;
            }
            let lines = window.planes[c][from..].chunks(stride).take(high);
            for (out, line) in out.chunks_mut(out_stride).zip(lines) {
                out[first..end].copy_from_slice(&line[first..end]);
            }
        };
        let mut done = 0;
        for (column, (empty, (way, clear))) in empty.iter().zip(ways).enumerate() {
            let which = which[column / 8];
            if *empty || which < 0 {
                continue;
            }
            let [along, beside] = self.strengths[which as usize & 7][usize::from(c > 0)];
            let mut along = along << up;
            // Of luma the strength goes by how clear the direction is, too.
            if c == 0 && along > 0 {
                let clearer = clear >> 6;
                let more = if clearer > 0 { clearer.ilog2().min(12) as i32 } else { 0 };
                along = if *clear > 0 { (along * (4 + more) + 8) >> 4 } else { 0 };
            }
            if along == 0 && beside == 0 {
                continue;
            }
            copy(out, done..column);
            done = column + 1;
            let mut way = usize::from(*way);
            if self.strengths[which as usize & 7][usize::from(c > 0)][0] == 0 {
                way = 0;
            } else if c > 0 {
                way = of_chroma(way, halved);
            }
            let x = column * wide;
            let block = Block {
                all: &window.planes[c],
                at: from + x,
                stride,
                size: [wide, high],
                before: [x, y],
                after: [whole[0] - x, whole[1] - y],
            };
            let by = Strength {
                along,
                beside: beside << up,
                damping: self.damping + up - u32::from(c > 0),
            };
            block.filter(&mut out[x..], out_stride, way, by, self.depth);
        }
        copy(out, done..self.columns);
    }
}
