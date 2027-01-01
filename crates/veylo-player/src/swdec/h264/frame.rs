//! A picture that some threads read while another one still makes it: its rows come from the top
//! down, each once and for good, and whoever needs one that is not there waits for it.

use std::ops::Range;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use crate::bitstream::h264::Sps;
use crate::bitstream::h264_dpb::Part;

use super::super::bands::Sample;
use super::super::lanes::fetch;
use super::super::rows;

/// In macroblocks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Size {
    pub columns: usize,
    pub rows: usize,
    /// Three, or one where there is no colour.
    pub planes: usize,
    /// How often the two of chroma have half as many samples to a line, and half as many lines.
    pub halved: [u32; 2],
}
impl Size {
    /// Lines of plane `c`.
    pub fn lines(self, c: usize) -> usize {
        self.rows * self.side(c)[1]
    }
    /// Samples to a line of plane `c`: luma, then the two of chroma.
    #[inline(always)]
    pub fn stride(self, c: usize) -> usize {
        self.columns * self.side(c)[0]
    }
    /// Samples to a line of a macroblock in plane `c`, and its lines.
    #[inline(always)]
    pub fn side(self, c: usize) -> [usize; 2] {
        match c {
            0 => [16; 2],
            _ => self.halved.map(|halved| 16 >> halved),
        }
    }
    /// Chroma is made like luma: it has as many samples.
    #[inline(always)]
    pub fn full(self) -> bool {
        self.planes > 1 && self.halved == [0; 2]
    }
}

/// How a picture is made, and so how its rows of macroblocks are kept.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Rows {
    /// One after the other.
    Single,
    /// Two at a time, whose macroblocks come in pairs: either one above the other, or each with
    /// every other line of both.
    Pairs,
    /// Those of the top field, then those of the bottom one: each is a picture of its own.
    Fields,
}
impl Rows {
    /// Those of a frame or of one of its fields.
    pub fn of(part: Part, sps: &Sps) -> Self {
        match part {
            Part::Whole if sps.mb_adaptive_frame_field_flag => Self::Pairs,
            Part::Whole => Self::Single,
            _ => Self::Fields,
        }
    }
    /// How many rows of macroblocks a band has.
    pub fn unit(self) -> usize {
        if self == Self::Pairs {
            2
        } else {
            1
        }
    }
}
/// Which line of a frame is the first one of a part of it, and how far apart its lines are.
pub(super) const fn lines_of(part: Part) -> (usize, usize) {
    match part {
        Part::Whole => (0, 1),
        Part::Top => (0, 2),
        Part::Bottom => (1, 2),
    }
}
/// 0 for the top field and for a whole frame, 1 for the bottom field.
pub(super) const fn field_of(part: Part) -> usize {
    lines_of(part).0
}

/// A row of macroblocks, or two of them. Each plane has as many lines more at the top: the lowest
/// ones of the band above, from before the filter that smooths the edges, as the prediction inside
/// the picture wants them.
pub(super) struct Band<S> {
    /// (Those a picture does not have are empty.)
    pub planes: [Vec<S>; 3],
}
impl<S: Sample> Band<S> {
    /// How many samples of a plane are in it.
    fn long(size: Size, unit: usize, c: usize) -> usize {
        if c < size.planes {
            size.stride(c) * unit * (size.side(c)[1] + 1)
        } else {
            0
        }
    }
    pub fn new(size: Size, unit: usize) -> Self {
        Self {
            planes: [0, 1, 2].map(|c| vec![S::default(); Self::long(size, unit, c)]),
        }
    }
    /// Has the lowest lines of the one above it, as they are now.
    pub fn goes_under(&mut self, above: &Self, size: Size, unit: usize) {
        for (c, plane) in self.planes[..size.planes].iter_mut().enumerate() {
            let (lines, [_, high]) = (size.stride(c) * unit, size.side(c));
            plane[..lines].copy_from_slice(&above.planes[c][high * lines..][..lines]);
        }
    }
}

/// Some lines of a part of a picture, one below the other, from one of its samples on.
#[derive(Clone, Copy)]
pub(super) struct Lines<'a, S> {
    /// They lie in up to four bands: how many there are in each, and these.
    parts: [(usize, &'a [S]); 4],
    /// How far it is from one to the next.
    stride: usize,
}
impl<'a, S> Lines<'a, S> {
    /// Those of each band, `W` samples of each line, and which one is the first.
    #[inline(always)]
    pub fn parts<const W: usize>(self) -> impl Iterator<Item = (usize, rows::Rows<'a, S, W>)> {
        let (mut first, stride) = (0, self.stride);
        let parts = self.parts.into_iter().take_while(|(many, _)| *many > 0);
        parts.map(move |(many, part)| {
            let from = first;
            first += many;
            (from, rows::Rows::new(part, stride, many))
        })
    }
    /// One after the other.
    #[inline(always)]
    pub fn all<const W: usize>(&self) -> All<'_, 'a, S, W> {
        let (many, part) = self.parts[0];
        All {
            now: rows::Rows::new(part, self.stride, many),
            stride: self.stride,
            rest: self.parts[1..].iter(),
        }
    }
}
/// (The bands to come are only pointed at: so what changes from line to line stays in registers.)
pub(super) struct All<'l, 'a, S, const W: usize> {
    now: rows::Rows<'a, S, W>,
    stride: usize,
    rest: std::slice::Iter<'l, (usize, &'a [S])>,
}
impl<'a, S, const W: usize> Iterator for All<'_, 'a, S, W> {
    type Item = &'a [S; W];
    #[inline(always)]
    fn next(&mut self) -> Option<&'a [S; W]> {
        if let Some(line) = self.now.next() {
            return Some(line);
        }
        let (many, part) = *self.rest.next()?;
        self.now = rows::Rows::new(part, self.stride, many);
        self.now.next()
    }
}

/// Lines of two planes of one shape, one after the other, the same ones of both at once.
#[inline(always)]
pub(super) fn twice<'l, 'a, S, const W: usize>(
    lines: &'l [Lines<'a, S>; 2],
) -> AllTwice<'l, 'a, S, W> {
    let [(many, u), (_, v)] = [lines[0].parts[0], lines[1].parts[0]];
    AllTwice {
        now: rows::Twice::new([u, v], lines[0].stride, many),
        lines,
        part: 0,
    }
}
pub(super) struct AllTwice<'l, 'a, S, const W: usize> {
    now: rows::Twice<'a, S, W>,
    lines: &'l [Lines<'a, S>; 2],
    part: usize,
}
impl<'a, S, const W: usize> Iterator for AllTwice<'_, 'a, S, W> {
    type Item = [&'a [S; W]; 2];
    #[inline(always)]
    fn next(&mut self) -> Option<[&'a [S; W]; 2]> {
        if let Some(lines) = self.now.next() {
            return Some(lines);
        }
        self.part += 1;
        let (many, u) = *self.lines[0].parts.get(self.part)?;
        let v = self.lines[1].parts[self.part & 3].1;
        self.now = rows::Twice::new([u, v], self.lines[0].stride, many);
        self.now.next()
    }
}

/// Which picture a block is made from: none.
pub(super) const NOBODY: u32 = u32::MAX;

/// Where the parts of a macroblock are taken from, for both lists.
#[derive(Clone, Copy)]
pub(super) struct Motion {
    /// How far, in quarters of a sample, of each 4 x 4 block.
    pub far: [[[i16; 2]; 16]; 2],
    /// From which entry of the list, of each quarter; -1 for none.
    pub refs: [[i8; 4]; 2],
    /// Which picture that is ([`super::slice::Reference::number`]).
    pub pictures: [[u32; 4]; 2],
    /// The macroblock has every other line of its pair.
    pub field: bool,
}
impl Motion {
    /// Of one that needs no other picture.
    pub const NONE: Self = Self {
        far: [[[0; 2]; 16]; 2],
        refs: [[-1; 4]; 2],
        pictures: [[NOBODY; 4]; 2],
        field: false,
    };
}

/// Rows of pictures nobody needs any more, for the pictures to come: new memory takes the system longer than it takes
/// us to write to it.
pub(super) struct Shelf<S>(Mutex<Spare<S>>);
struct Spare<S> {
    bands: Vec<Band<S>>,
    motion: Vec<Box<[Motion]>>,
}
impl<S> Default for Shelf<S> {
    fn default() -> Self {
        Self(Mutex::new(Spare {
            bands: Vec::new(),
            motion: Vec::new(),
        }))
    }
}
impl<S: Sample> Shelf<S> {
    /// A band, all of whose samples are 0. (To write to all of it first is faster than to have the processor fetch
    /// what it has long forgotten, piece by piece, for whoever writes here and there.)
    pub fn band(&self, size: Size, unit: usize) -> Band<S> {
        let mut shelf = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while let Some(mut band) = shelf.bands.pop() {
            if (0..3).all(|c| band.planes[c].len() == Band::<S>::long(size, unit, c)) {
                drop(shelf);
                for plane in &mut band.planes {
                    plane.fill(S::default());
                }
                return band;
            }
        }
        drop(shelf);
        Band::new(size, unit)
    }
    /// How the macroblocks of a row move: nobody's for now.
    pub fn motion(&self, columns: usize) -> Box<[Motion]> {
        let mut shelf = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        while let Some(mut motion) = shelf.motion.pop() {
            if motion.len() == columns {
                drop(shelf);
                motion.fill(Motion::NONE);
                return motion;
            }
        }
        drop(shelf);
        vec![Motion::NONE; columns].into_boxed_slice()
    }
}

pub(super) struct Frame<S> {
    pub size: Size,
    /// One of its own among all pictures of the stream, below 2^30.
    pub number: u32,
    pub rows: Rows,
    bands: Vec<OnceLock<Band<S>>>,
    motion: Vec<OnceLock<Box<[Motion]>>>,
    /// The one field there is, where the other never came: it does for both.
    alone: OnceLock<usize>,
    pub shelf: Arc<Shelf<S>>,
}
impl<S> Drop for Frame<S> {
    fn drop(&mut self) {
        let mut shelf = self.shelf.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (bands, motion) = (self.bands.drain(..), self.motion.drain(..));
        shelf.bands.extend(bands.filter_map(OnceLock::into_inner));
        shelf.motion.extend(motion.filter_map(OnceLock::into_inner));
    }
}
impl<S: Sample> Frame<S> {
    pub fn new(size: Size, number: u32, rows: Rows, shelf: &Arc<Shelf<S>>) -> Self {
        let bands = size.rows / rows.unit();
        Self {
            size,
            number,
            rows,
            bands: (0..bands).map(|_| OnceLock::new()).collect(),
            motion: (0..size.rows).map(|_| OnceLock::new()).collect(),
            alone: OnceLock::new(),
            shelf: Arc::clone(shelf),
        }
    }
    /// One that is grey all over, for want of a better one.
    pub fn grey(size: Size, number: u32, depth: [u32; 2], shelf: &Arc<Shelf<S>>) -> Self {
        let it = Self::new(size, number, Rows::Single, shelf);
        it.fill(Part::Whole, depth);
        it
    }
    /// Gives a part whatever it still lacks: nobody may wait for what never comes.
    pub fn fill(&self, part: Part, depth: [u32; 2]) {
        let unit = self.rows.unit();
        for band in self.bands_of(part) {
            for row in band * unit..(band + 1) * unit {
                self.motion[row].get_or_init(|| self.shelf.motion(self.size.columns));
            }
            self.bands[band].get_or_init(|| {
                let mut band = self.shelf.band(self.size, unit);
                for (c, plane) in band.planes.iter_mut().enumerate() {
                    plane.fill(S::of(1 << (depth[usize::from(c > 0)] - 1)));
                }
                band
            });
        }
    }
    /// The other field of this one will never come.
    pub fn leave_alone(&self, field: Part) {
        if self.rows == Rows::Fields {
            let _ = self.alone.set(field_of(field));
        }
    }
    /// The field that is there for a field.
    #[inline(always)]
    fn field(&self, field: usize) -> usize {
        self.alone.get().copied().unwrap_or(field)
    }

    /// The bands of a part. (Those of a frame made in one go belong to both fields.)
    pub fn bands_of(&self, part: Part) -> Range<usize> {
        let half = self.bands.len() / 2;
        match (self.rows, part) {
            (Rows::Fields, Part::Top) => 0..half,
            (Rows::Fields, Part::Bottom) => half..self.bands.len(),
            _ => 0..self.bands.len(),
        }
    }
    pub fn give(&self, band: usize, samples: Band<S>) {
        let _ = self.bands[band].set(samples);
    }
    pub fn give_motion(&self, row: usize, motion: Box<[Motion]>) {
        let _ = self.motion[row].set(motion);
    }
    /// Of a row of macroblocks: of the frame, or of that field where the two were made apart.
    pub fn motion(&self, field: usize, row: usize) -> &[Motion] {
        let before = match self.rows {
            Rows::Fields => self.field(field) * (self.size.rows / 2),
            _ => 0,
        };
        self.motion[before + row].wait()
    }
    /// The last bands of what there is of a part. (The bands of each come in their order.)
    fn last(&self, part: Part) -> impl Iterator<Item = &OnceLock<Band<S>>> {
        let parts = match (self.rows, part) {
            (Rows::Fields, Part::Whole) => [Some(Part::Top), Some(Part::Bottom)],
            _ => [Some(part), None],
        };
        parts.into_iter().flatten().filter_map(|part| {
            let part = match self.alone.get() {
                Some(0) => Part::Top,
                Some(_) => Part::Bottom,
                None => part,
            };
            self.bands.get(self.bands_of(part))?.last()
        })
    }
    /// Until all of a part is there.
    pub fn wait(&self, part: Part) {
        self.last(part).for_each(|band| {
            band.wait();
        });
    }
    /// All of a part is there.
    pub fn whole(&self, part: Part) -> bool {
        self.last(part).all(|band| band.get().is_some())
    }

    /// Which band has a line of the frame's plane `c`, and which of its lines that is.
    #[inline(always)]
    fn place(&self, c: usize, y: usize) -> (usize, usize) {
        let [_, high] = self.size.side(c);
        let shift = high.trailing_zeros();
        match self.rows {
            Rows::Single => (y >> shift, (y & (high - 1)) + 1),
            Rows::Pairs => (y >> (shift + 1), (y & (2 * high - 1)) + 2),
            Rows::Fields => {
                let (field, y) = (self.field(y & 1), y >> 1);
                let band = field * (self.bands.len() / 2) + (y >> shift);
                (band, (y & (high - 1)) + 1)
            }
        }
    }
    /// Line `y` of plane `c`.
    pub fn line(&self, c: usize, y: usize) -> &[S] {
        let stride = self.size.stride(c);
        let (band, line) = self.place(c, y);
        &self.band(band).planes[c][line * stride..][..stride]
    }

    /// Hands over `many` lines of plane `c` of a part from line `y` on, each with its number; beyond
    /// an edge, that of the edge.
    #[inline(always)]
    fn each_line<'a>(
        &'a self,
        part: Part,
        c: usize,
        y: i32,
        many: usize,
        mut with: impl FnMut(usize, &'a [S]),
    ) {
        let (first, step) = lines_of(part);
        let (stride, [_, side]) = (self.size.stride(c), self.size.side(c));
        let last = (self.size.lines(c) / step) as i32 - 1;
        let mut i = 0;
        while i < many {
            let at = y + i as i32;
            let inside = at.clamp(0, last);
            let (band, line) = self.place(c, inside as usize * step + first);
            // How far apart those of this part are in the band, and how many of them follow there.
            let (apart, left) = match (self.rows, part) {
                _ if inside != at => (1, 1),
                (Rows::Fields, Part::Whole) => (1, 1),
                (Rows::Fields, _) => (1, side + 1 - line),
                (Rows::Single, _) => (step, (side + step - line) / step),
                (Rows::Pairs, _) => (step, (2 * side + 1 + step - line) / step),
            };
            let plane = &self.band(band).planes[c][line * stride..];
            for line in plane.chunks(stride * apart).take(left.min(many - i)) {
                with(i, &line[..stride]);
                i += 1;
            }
        }
    }
    /// The samples of a part from a place on, `W` to each line of `out`; beyond an edge, those of
    /// the edge.
    #[inline]
    pub fn copy<const W: usize>(&self, part: Part, c: usize, at: (i32, i32), out: &mut [[S; W]]) {
        let (x, y) = at;
        let inside = usize::try_from(x).ok();
        self.each_line(part, c, y, out.len(), |i, line| {
            let samples = inside.and_then(|x| line.get(x..)?.first_chunk::<W>());
            if let Some(samples) = samples {
                out[i] = *samples;
            } else {
                let last = line.len() as i32 - 1;
                for (x, out) in (x..).zip(&mut out[i]) {
                    *out = line[x.clamp(0, last) as usize];
                }
            }
        });
    }
    /// A band, as soon as it is there.
    #[inline(always)]
    fn band(&self, i: usize) -> &Band<S> {
        match self.bands[i].get() {
            Some(band) => band,
            None => self.late(i),
        }
    }
    #[cold]
    #[inline(never)]
    fn late(&self, i: usize) -> &Band<S> {
        self.bands[i].wait()
    }
    /// Has the memory bring what the macroblock after the next few will be made from, if it goes where the one at
    /// column `x` and line `y` went, which lies at `from` in here: a PC does not foresee that from one band to the
    /// next, and samples of two bytes come from twice as much of it. (Each row of a processor's cache is asked for
    /// once: so many macroblocks share it, so many lines to each.)
    #[inline(always)]
    pub fn fetch(&self, x: usize, [from_x, from_y]: [i32; 2]) {
        /// As far ahead as that.
        const AHEAD: i32 = 64;
        if self.rows != Rows::Single {
            return;
        }
        let each = 64 / size_of::<S>() / 16;
        for c in 0..self.size.planes {
            let [wide, high] = self.size.side(c);
            let halved = [wide, high].map(|side| (16 / side).trailing_zeros());
            let (share, lines) = (each * 16 / wide, (high * wide / 16 / each).max(1));
            let at = (from_x >> halved[0]) + AHEAD;
            let first = (from_y >> halved[1]) + (x % share * lines) as i32;
            let stride = self.size.stride(c);
            let Ok(at) = usize::try_from(at) else {
                return;
            };
            for line in first..first + lines as i32 {
                let Ok(line) = usize::try_from(line) else {
                    continue;
                };
                let (band, line) = self.place(c, line);
                let Some(Some(band)) = self.bands.get(band).map(OnceLock::get) else {
                    return;
                };
                if let Some(sample) = band.planes[c].get(line * stride + at) {
                    fetch(sample);
                }
            }
        }
    }
    /// `many` lines of a part, `W` samples of each from a place on, as they lie there; or made in `own`, where an
    /// edge is near. (To read what was just written takes a processor longer than to read from the picture.) From
    /// each of some planes that are of one size.
    #[inline(always)]
    pub fn lines<'a, const W: usize, const P: usize>(
        &'a self,
        part: Part,
        planes: [usize; P],
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> [Lines<'a, S>; P] {
        let c = planes[0];
        let (stride, [_, side]) = (self.size.stride(c), self.size.side(c));
        let (first, step) = lines_of(part);
        // How many of its lines a band has, how many others come before the first one there, how far apart they are;
        // and its first band.
        let (high, before, apart, from) = match self.rows {
            Rows::Single => (side / step, 1 + first, step, 0),
            Rows::Pairs => (2 * side / step, 2 + first, step, 0),
            Rows::Fields => (side, 1, 1, self.field(first) * (self.bands.len() / 2)),
        };
        // (Of a whole picture whose fields lie apart every line is in another band than the one before.)
        let mixed = self.rows == Rows::Fields && part == Part::Whole;
        let [x, y] = [at.0, at.1].map(|v| usize::try_from(v).unwrap_or(usize::MAX >> 1));
        let inside = x + W <= stride && y + many <= self.size.lines(c) / step;
        if !inside || mixed {
            return self.made::<W, P>(part, planes, at, many, own);
        }
        let none = Lines {
            parts: [(0, &[][..]); 4],
            stride: stride * apart,
        };
        let mut lines = [none; P];
        let shift = high.trailing_zeros();
        let (mut band, mut line, mut left) = (from + (y >> shift), y & (high - 1), many);
        for part in 0..4 {
            let here = left.min(high - line);
            let all = self.band(band);
            for (lines, c) in lines.iter_mut().zip(planes) {
                let from = (before + line * apart) * stride + x;
                lines.parts[part] = (here, &all.planes[c][from..]);
            }
            left -= here;
            if left == 0 {
                break;
            }
            (band, line) = (band + 1, 0);
        }
        lines
    }
    #[cold]
    #[inline(never)]
    fn made<'a, const W: usize, const P: usize>(
        &self,
        part: Part,
        planes: [usize; P],
        at: (i32, i32),
        many: usize,
        own: &'a mut [S],
    ) -> [Lines<'a, S>; P] {
        let mut left = own;
        planes.map(|c| {
            let (own, rest) = std::mem::take(&mut left).split_at_mut(many * W);
            left = rest;
            self.copy(part, c, at, own.as_chunks_mut::<W>().0);
            Lines {
                parts: [(many, own), (0, &[]), (0, &[]), (0, &[])],
                stride: W,
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// However a picture is kept, its lines are the right ones, and so are those of its fields;
    /// beyond an edge there is that of the edge.
    #[test]
    fn lines_are_where_they_belong() {
        let value = |c: usize, x: usize, y: usize| (c * 7919 + y * 101 + x) as u16;
        let all = [Rows::Single, Rows::Pairs, Rows::Fields];
        let halved = [[1u32, 1], [1, 0], [0, 0]];
        for (rows, halved) in (all.into_iter()).flat_map(|rows| halved.map(|halved| (rows, halved)))
        {
            let size = Size {
                columns: 3,
                rows: 4,
                planes: 3,
                halved,
            };
            let frame = Frame::<u16>::new(size, 1, rows, &Arc::default());
            let mut bands: Vec<_> = (0..size.rows / rows.unit())
                .map(|_| Band::<u16>::new(size, rows.unit()))
                .collect();
            for c in 0..3 {
                for y in 0..size.lines(c) {
                    let (band, line) = frame.place(c, y);
                    let line = &mut bands[band].planes[c][line * size.stride(c)..];
                    for (x, v) in line[..size.stride(c)].iter_mut().enumerate() {
                        *v = value(c, x, y);
                    }
                }
            }
            for (i, band) in bands.into_iter().enumerate() {
                frame.give(i, band);
            }
            for part in [Part::Whole, Part::Top, Part::Bottom] {
                let (first, step) = lines_of(part);
                for c in 0..3 {
                    let last = [size.stride(c), size.lines(c) / step].map(|n| n as i32 - 1);
                    for (x, y) in (-24..60).flat_map(|x| (-24..80).map(move |y| (x, y))) {
                        let right = |i: usize, k: usize| {
                            let x = (x + i as i32).clamp(0, last[0]) as usize;
                            let y = (y + k as i32).clamp(0, last[1]) as usize;
                            value(c, x, y * step + first)
                        };
                        let right = |lines: &[&[u16; 13]]| {
                            let mut all = lines.iter().enumerate();
                            all.all(|(k, line)| (0..13).all(|i| line[i] == right(i, k)))
                        };
                        let (mut own, mut copy) = ([0; 13 * 21], [[0; 13]; 21]);
                        let [lines] = frame.lines::<13, 1>(part, [c], (x, y), 21, &mut own);
                        let all: Vec<_> = lines.all::<13>().collect();
                        let name = format!("{rows:?} {part:?} {c}: {x}, {y}");
                        assert!(all.len() == 21 && right(&all), "{name}");
                        let parts = lines.parts::<13>();
                        let all: Vec<_> = parts
                            .flat_map(|(first, lines)| (first..).zip(lines))
                            .enumerate()
                            .map(|(i, (k, line))| (i == k).then_some(line).expect("its number"))
                            .collect();
                        assert!(all.len() == 21 && right(&all), "{name}");
                        let mut own = [0; 13 * 42];
                        let two = [c, if c == 1 { 2 } else { c }];
                        let two = frame.lines::<13, 2>(part, two, (x, y), 21, &mut own);
                        let mut both = two.map(|lines| lines.all::<13>().collect::<Vec<_>>());
                        assert!(right(&both[0]), "{name}, one of two");
                        // (The other plane of chroma has the same and so much more.)
                        let less: Vec<_> = both[1]
                            .drain(..)
                            .map(|line| line.map(|v| v - if c == 1 { 7919 } else { 0 }))
                            .collect();
                        let less: Vec<_> = less.iter().collect();
                        assert!(right(&less), "{name}, the other");
                        frame.copy(part, c, (x, y), &mut copy);
                        let copy: Vec<_> = copy.iter().collect();
                        assert!(right(&copy), "{rows:?} {part:?} {c}: {x}, {y}, copied");
                    }
                }
            }
        }
    }
}
