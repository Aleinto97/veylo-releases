//! A picture under way, a frame or one field of it: its macroblocks in their order, row by row (two
//! rows at a time where they come in pairs). A finished row waits for the one below it, whose filter
//! still changes its lowest lines, and then goes to whoever needs it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::super::bands::Sample;
use super::bits::{Damaged, Done};
use super::depth_of;
use super::edges::Smooth;
use super::frame::{field_of, lines_of, side, Band, Frame, Motion, Rows, Size};
use super::slice::{Job, Slice};
use crate::bitstream::h264::{Pps, SliceHeader, Sps};
use crate::bitstream::h264_dpb::Part;

/// How a macroblock is predicted.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Kind {
    #[default]
    Parts4,
    Parts8,
    Whole,
    Raw,
    Inter,
}

/// What the macroblocks after this one, and the filter of the edges, ask about it.
#[derive(Clone, Copy)]
pub(super) struct Mb {
    /// Its slice, from 1 on; 0 while it is not made.
    pub slice: u16,
    pub kind: Kind,
    /// It said nothing at all.
    pub skipped: bool,
    /// Its lines are every other one of its pair.
    pub field: bool,
    /// All of it is taken from the same place.
    pub one: bool,
    /// All of it goes as its neighbours do, and so do these quarters.
    pub all_direct: bool,
    pub direct: u8,
    /// It has the transform of 8 x 8.
    pub eight: bool,
    /// Which quarters have luma coefficients, and how much of the chroma (0 to 2).
    pub luma: u8,
    pub chroma: u8,
    pub chroma_mode: u8,
    /// Whether the averages of luma and of each chroma plane were there.
    pub averages: u8,
    pub qp: i8,
    /// Which 4 x 4 blocks of luma are in a transform with any coefficient.
    pub filled: u16,
    /// How many coefficients the blocks have (or whether any): 16 of luma, 4 of each chroma plane.
    pub counts: [u8; 24],
    /// The modes of its parts, 2 where it has none.
    pub modes: [u8; 16],
    /// How far from what was likely its parts were told to be.
    pub told: [[[u8; 2]; 16]; 2],
}
impl Default for Mb {
    fn default() -> Self {
        Self {
            slice: 0,
            kind: Kind::default(),
            skipped: false,
            field: false,
            one: false,
            all_direct: false,
            direct: 0,
            eight: false,
            luma: 0,
            chroma: 0,
            chroma_mode: 0,
            averages: 0,
            qp: 0,
            filled: 0,
            counts: [0; 24],
            modes: [2; 16],
            told: [[[0; 2]; 16]; 2],
        }
    }
}

/// What one thread needs for a picture, kept for the next one.
#[derive(Default)]
pub(super) struct Room {
    mbs: Vec<Mb>,
}

pub(super) struct Maker<'a, S: Sample> {
    pub frame: &'a Frame<S>,
    /// What of the frame is made: all of it, or one of its fields.
    pub part: Part,
    /// When its two fields are shown.
    pub orders: [i32; 2],
    /// Of the part, in macroblocks.
    pub size: Size,
    /// The macroblocks come in pairs.
    pub pairs: bool,
    pub depth: [u32; 2],
    /// The largest sample.
    pub top: [i32; 2],
    /// Direct parts go by quarters.
    pub inference: bool,
    pub mbs: &'a mut Vec<Mb>,
    /// How each slice wants its edges.
    pub slices: Vec<Smooth>,
    /// The row at hand, or the upper one of the two.
    pub row: usize,
    /// Of the one row or of both.
    pub motion: Vec<Motion>,
    pub band: Band<S>,
    /// The one above it.
    pub above: Option<Band<S>>,
    /// The macroblock that comes next.
    pub next: usize,
    /// What a macroblock is taken from that nobody can read, and whether there was one.
    spare: Option<Spare<S>>,
    borrowed: bool,
    smooth: bool,
    stop: &'a AtomicBool,
}
/// A picture that is all there, or will be, and what of it has the shape of the one that is made.
pub(super) type Spare<S> = (Arc<Frame<S>>, Part);
/// What is made.
#[derive(Clone, Copy)]
pub(super) struct Picture {
    pub part: Part,
    pub orders: [i32; 2],
    /// The edges of its blocks are smoothed as the stream wants it.
    pub smooth: bool,
}

impl<'a, S: Sample> Maker<'a, S> {
    pub fn new(
        frame: &'a Frame<S>,
        picture: Picture,
        sps: &Sps,
        room: &'a mut Room,
        spare: Option<Spare<S>>,
        stop: &'a AtomicBool,
    ) -> Self {
        let size = Size {
            rows: frame.size.rows / lines_of(picture.part).1,
            ..frame.size
        };
        let unit = frame.rows.unit();
        let depth = depth_of(sps);
        room.mbs.clear();
        room.mbs.resize(size.columns * size.rows, Mb::default());
        Self {
            frame,
            part: picture.part,
            orders: picture.orders,
            size,
            pairs: frame.rows == Rows::Pairs,
            depth,
            top: depth.map(|depth| (1 << depth) - 1),
            // (Said of every stream that may have fields.)
            inference: sps.direct_8x8_inference_flag || !sps.frame_mbs_only_flag,
            mbs: &mut room.mbs,
            slices: Vec::new(),
            row: 0,
            motion: vec![Motion::NONE; size.columns * unit],
            band: Band::new(size, unit),
            above: None,
            next: 0,
            spare,
            borrowed: false,
            smooth: picture.smooth,
            stop,
        }
    }
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    /// How far below 0 the quantisers of plane `c` go.
    pub fn deeper(&self, c: usize) -> i32 {
        6 * (self.depth[c] as i32 - 8)
    }
    pub fn new_slice(&mut self, header: &SliceHeader, pps: &Pps) -> Done<u16> {
        self.slices.push(Smooth::new(header, pps));
        u16::try_from(self.slices.len()).map_err(|_| Damaged)
    }

    /// All of a picture. `jobs`: its slices, whose macroblocks come in their order. Says whether each
    /// macroblock was one of theirs.
    pub fn make(mut self, jobs: &[Job<S>]) -> bool {
        for job in jobs {
            if self.stopped() {
                return false;
            }
            let first = job.header.first_mb_in_slice as usize * self.frame.rows.unit();
            if first < self.next {
                log::debug!("H.264: a slice over what is made already");
                continue;
            }
            // (One whose slice is damaged is as if it had not come: the next one goes on.)
            let _ = Slice::new(job, &mut self).and_then(|mut slice| slice.run());
        }
        // (It ends with an error: there is none after the last one.)
        let _ = self.go_to(self.mbs.len());
        self.finish_row();
        if let Some(last) = self.above.take() {
            self.give(self.size.rows / self.frame.rows.unit() - 1, last);
        }
        !self.borrowed
    }
    /// A band of what is made is done.
    fn give(&self, band: usize, samples: Band<S>) {
        let first = self.frame.bands_of(self.part).start;
        self.frame.give(first + band, samples);
    }
    /// The row a macroblock stands in and its place there, by its number: pairs are numbered from
    /// top to bottom first.
    pub fn place(&self, mb: usize) -> (usize, usize) {
        let columns = self.size.columns;
        if self.pairs {
            (mb / 2 / columns * 2 + mb % 2, mb / 2 % columns)
        } else {
            (mb / columns, mb % columns)
        }
    }
    /// How the macroblock at a place moves: in one of the rows at hand, or in the one or two above.
    pub fn motion_of(&self, at: usize) -> Option<&Motion> {
        let columns = self.size.columns;
        let first = self.row * columns;
        if let Some(at) = at.checked_sub(first) {
            return self.motion.get(at);
        }
        let (up, at) = match (at + columns).checked_sub(first) {
            Some(at) => (1, at),
            None => (2, (at + 2 * columns).checked_sub(first)?),
        };
        let row = self.row.checked_sub(up)?;
        self.frame.motion(field_of(self.part), row).get(at)
    }

    /// Makes ready for a macroblock: those before it that never came are taken from another picture.
    pub fn go_to(&mut self, mb: usize) -> Done {
        if mb > self.mbs.len() {
            return Err(Damaged);
        }
        while self.next < mb {
            self.enter(self.next);
            self.borrow(self.next);
            self.next += 1;
        }
        if mb == self.mbs.len() {
            return Err(Damaged);
        }
        self.enter(mb);
        Ok(())
    }
    /// The row of a macroblock is at hand.
    fn enter(&mut self, mb: usize) {
        let unit = self.frame.rows.unit();
        while self.row + unit <= self.place(mb).0 {
            self.finish_row();
        }
    }

    /// The row at hand is made: its edges are smoothed, and the one above it is done.
    fn finish_row(&mut self) {
        let unit = self.frame.rows.unit();
        let mut next = Band::new(self.size, unit);
        for (c, plane) in next.planes[..self.size.planes].iter_mut().enumerate() {
            let lines = self.size.stride(c) * unit;
            plane[..lines].copy_from_slice(&self.band.planes[c][side(c) * lines..][..lines]);
        }
        let before = match self.frame.rows {
            Rows::Fields => field_of(self.part) * self.size.rows,
            _ => 0,
        };
        for (i, motion) in self.motion.chunks_mut(self.size.columns).enumerate() {
            self.frame.give_motion(before + self.row + i, motion.into());
            motion.fill(Motion::NONE);
        }
        match (self.smooth, self.pairs) {
            (false, _) => {}
            (true, true) => self.smooth_pairs(),
            (true, false) => self.smooth_row(),
        }
        let made = std::mem::replace(&mut self.band, next);
        if let Some(done) = self.above.replace(made) {
            self.give(self.row / unit - 1, done);
        }
        self.row += unit;
    }

    /// A macroblock nobody can read is what was there in another picture.
    fn borrow(&mut self, mb: usize) {
        self.borrowed = true;
        let (y, x) = self.place(mb);
        let (at, columns) = (y * self.size.columns + x, self.size.columns);
        let row = y - self.row;
        // (The lower one of a pair has the lines the upper one left it.)
        let field = row == 1 && self.mbs[at - columns].field;
        let unit = self.frame.rows.unit();
        for c in 0..self.size.planes {
            let (n, stride) = (side(c), self.size.stride(c));
            for line in 0..n {
                let line = if field { 2 * line + 1 } else { row * n + line };
                let out = &mut self.band.planes[c][(unit + line) * stride + x * n..][..n];
                if let Some((from, part)) = &self.spare {
                    let (first, step) = lines_of(*part);
                    let line = (self.row * n + line) * step + first;
                    out.copy_from_slice(&from.line(c, line)[x * n..][..n]);
                } else {
                    out.fill(S::of(1 << (self.depth[usize::from(c > 0)] - 1)));
                }
            }
        }
        self.mbs[at] = Mb {
            kind: Kind::Inter,
            field,
            ..Mb::default()
        };
        self.motion[row * columns + x] = Motion {
            field,
            ..Motion::NONE
        };
    }
}
