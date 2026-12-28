//! A picture that some threads read while another one still makes it: its rows come from the top
//! down, each once and for good, and whoever needs one that is not there waits for it.

use std::ops::Range;
use std::sync::OnceLock;

use crate::bitstream::h264::Sps;
use crate::bitstream::h264_dpb::Part;

/// A sample: one byte, or two where a picture has more than 8 bits.
pub(super) trait Sample: Copy + Default + PartialEq + Send + Sync + 'static {
    /// Of a number that fits it.
    fn of(v: i32) -> Self;
    fn get(self) -> i32;
    /// Of two, rounded up.
    fn mean(self, other: Self) -> Self;
}
impl Sample for u8 {
    #[inline(always)]
    fn of(v: i32) -> Self {
        v as u8
    }
    #[inline(always)]
    fn get(self) -> i32 {
        i32::from(self)
    }
    #[inline(always)]
    fn mean(self, other: Self) -> Self {
        ((u16::from(self) + u16::from(other) + 1) >> 1) as Self
    }
}
impl Sample for u16 {
    #[inline(always)]
    fn of(v: i32) -> Self {
        v as u16
    }
    #[inline(always)]
    fn get(self) -> i32 {
        i32::from(self)
    }
    #[inline(always)]
    fn mean(self, other: Self) -> Self {
        ((u32::from(self) + u32::from(other) + 1) >> 1) as Self
    }
}

/// In macroblocks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Size {
    pub columns: usize,
    pub rows: usize,
    /// Three, or one where there is no colour.
    pub planes: usize,
}
impl Size {
    /// Lines of plane `c`.
    pub fn lines(self, c: usize) -> usize {
        self.rows * side(c)
    }
    /// Samples to a line of plane `c`: luma, then the two of chroma.
    pub fn stride(self, c: usize) -> usize {
        self.columns * side(c)
    }
}
/// Samples to the side of a macroblock in plane `c`.
pub(super) const fn side(c: usize) -> usize {
    if c == 0 {
        16
    } else {
        8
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
    pub fn new(size: Size, unit: usize) -> Self {
        Self {
            planes: [0, 1, 2].map(|c| {
                let lines = if c < size.planes { side(c) + 1 } else { 0 };
                vec![S::default(); size.stride(c) * unit * lines]
            }),
        }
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

pub(super) struct Frame<S> {
    pub size: Size,
    /// One of its own among all pictures of the stream, below 2^30.
    pub number: u32,
    pub rows: Rows,
    bands: Vec<OnceLock<Band<S>>>,
    motion: Vec<OnceLock<Box<[Motion]>>>,
    /// The one field there is, where the other never came: it does for both.
    alone: OnceLock<usize>,
}
impl<S: Sample> Frame<S> {
    pub fn new(size: Size, number: u32, rows: Rows) -> Self {
        let bands = size.rows / rows.unit();
        Self {
            size,
            number,
            rows,
            bands: (0..bands).map(|_| OnceLock::new()).collect(),
            motion: (0..size.rows).map(|_| OnceLock::new()).collect(),
            alone: OnceLock::new(),
        }
    }
    /// One that is grey all over, for want of a better one.
    pub fn grey(size: Size, number: u32, depth: [u32; 2]) -> Self {
        let it = Self::new(size, number, Rows::Single);
        it.fill(Part::Whole, depth);
        it
    }
    /// Gives a part whatever it still lacks: nobody may wait for what never comes.
    pub fn fill(&self, part: Part, depth: [u32; 2]) {
        let unit = self.rows.unit();
        for band in self.bands_of(part) {
            for row in band * unit..(band + 1) * unit {
                let none = || vec![Motion::NONE; self.size.columns].into_boxed_slice();
                self.motion[row].get_or_init(none);
            }
            self.bands[band].get_or_init(|| {
                let mut band = Band::new(self.size, unit);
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
        let shift = side(c).trailing_zeros();
        match self.rows {
            Rows::Single => (y >> shift, (y & (side(c) - 1)) + 1),
            Rows::Pairs => (y >> (shift + 1), (y & (2 * side(c) - 1)) + 2),
            Rows::Fields => {
                let (field, y) = (self.field(y & 1), y >> 1);
                let band = field * (self.bands.len() / 2) + (y >> shift);
                (band, (y & (side(c) - 1)) + 1)
            }
        }
    }
    /// Line `y` of plane `c`.
    pub fn line(&self, c: usize, y: usize) -> &[S] {
        let stride = self.size.stride(c);
        let (band, line) = self.place(c, y);
        &self.bands[band].wait().planes[c][line * stride..][..stride]
    }

    /// The samples of a part from a place on, `W` to each line of `out`; beyond an edge, those of
    /// the edge.
    #[inline]
    pub fn copy<const W: usize>(&self, part: Part, c: usize, at: (i32, i32), out: &mut [[S; W]]) {
        if part == Part::Whole && self.rows == Rows::Single {
            let shift = side(c).trailing_zeros();
            let last = self.size.rows * side(c) - 1;
            let place = |y: usize| (y >> shift, (y & (side(c) - 1)) + 1);
            return self.copy_lines(c, at, last, place, out);
        }
        let (first, step) = lines_of(part);
        let last = self.size.rows * side(c) / step - 1;
        self.copy_lines(c, at, last, |y| self.place(c, y * step + first), out);
    }
    #[inline(always)]
    fn copy_lines<const W: usize>(
        &self,
        c: usize,
        (x, y): (i32, i32),
        last: usize,
        place: impl Fn(usize) -> (usize, usize),
        out: &mut [[S; W]],
    ) {
        let stride = self.size.stride(c);
        let mut known: Option<(usize, &[S])> = None;
        for (y, out) in (y..).zip(out) {
            let (band, line) = place(y.clamp(0, last as i32) as usize);
            // (Most lines are in the same band as the one before.)
            let plane = match known {
                Some((known, plane)) if known == band => plane,
                _ => &self.bands[band].wait().planes[c][..],
            };
            known = Some((band, plane));
            let line = &plane[line * stride..][..stride];
            let part = usize::try_from(x)
                .ok()
                .and_then(|x| line.get(x..)?.first_chunk::<W>());
            if let Some(part) = part {
                *out = *part;
            } else {
                for (x, out) in (x..).zip(out) {
                    *out = line[x.clamp(0, stride as i32 - 1) as usize];
                }
            }
        }
    }
}
