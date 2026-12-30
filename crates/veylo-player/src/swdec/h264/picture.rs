//! A picture under way, a frame or one field of it: its macroblocks in their order, row by row (two
//! rows at a time where they come in pairs). A finished row waits for the one below it, whose filter
//! still changes its lowest lines, and then goes to whoever needs it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use veylo_base::log;

use super::bits::{Damaged, Done};
use super::depth_of;
use super::edges::Smooth;
use super::filter::Samples;
use super::frame::{field_of, lines_of, Band, Frame, Motion, Rows, Size};
use super::groups::groups;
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
    /// Not even each of its quarters is.
    pub small: bool,
    /// All of it goes as its neighbours do, and so do these quarters.
    pub all_direct: bool,
    pub direct: u8,
    /// It has the transform of 8 x 8.
    pub eight: bool,
    /// Which quarters have luma coefficients, and how much of the chroma (0 to 2).
    pub luma: u8,
    pub chroma: u8,
    pub chroma_mode: u8,
    /// It is of the kind only slices that switch streams have (SI).
    pub switching: bool,
    /// Its edges are smoothed like those of an intra one.
    pub hard: bool,
    /// Whether the averages of luma and of each chroma plane were there.
    pub averages: u8,
    pub qp: i8,
    /// Which 4 x 4 blocks of luma are in a transform with any coefficient.
    pub filled: u16,
    /// How many coefficients the blocks of each plane have (or whether any): 16 of luma, and of chroma four,
    /// eight or as many.
    pub counts: [[u8; 16]; 3],
    /// The modes of its parts, 2 where it has none.
    pub modes: [u8; 16],
    /// How far from what was likely its parts were told to be.
    pub told: [[[u8; 2]; 16]; 2],
}
impl Mb {
    /// These blocks of plane `c` have coefficients. (For the filter only those of luma count, also where the
    /// others are made like it.)
    #[inline(always)]
    pub fn fill(&mut self, c: usize, blocks: u16) {
        if c == 0 {
            self.filled |= blocks;
        }
    }
}
impl Default for Mb {
    fn default() -> Self {
        Self {
            slice: 0,
            kind: Kind::default(),
            skipped: false,
            field: false,
            one: false,
            small: false,
            all_direct: false,
            direct: 0,
            eight: false,
            luma: 0,
            chroma: 0,
            chroma_mode: 0,
            switching: false,
            hard: false,
            averages: 0,
            qp: 0,
            filled: 0,
            counts: [[0; 16]; 3],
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

/// A picture whose macroblocks are dealt out to groups, one slice after the other: no row is done before the last
/// macroblock came.
struct Scattered<S> {
    /// The group of each macroblock, by its number.
    groups: Vec<u8>,
    /// Every row (or two, of pairs), but for the one at hand, whose place is empty.
    rows: Vec<Row<S>>,
}
struct Row<S> {
    band: Band<S>,
    motion: [Vec<Motion>; 2],
}
/// How the macroblocks of one row move, or of two; nobody's for now.
fn no_motion(columns: usize, unit: usize) -> [Vec<Motion>; 2] {
    [1, 2].map(|row| vec![Motion::NONE; if row > unit { 0 } else { columns }])
}

pub(super) struct Maker<'a, S: Samples> {
    sps: &'a Sps,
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
    /// Macroblocks of the finest quantiser have no transform.
    pub plain: bool,
    pub own_way: bool,
    pub mbs: &'a mut Vec<Mb>,
    /// How each slice wants its edges.
    pub slices: Vec<Smooth>,
    /// The row at hand, or the upper one of the two.
    pub row: usize,
    /// Of the one row or of both.
    pub motion: [Vec<Motion>; 2],
    pub band: Band<S>,
    /// The one above it.
    pub above: Option<Band<S>>,
    /// The macroblock that comes next.
    next: usize,
    scattered: Option<Scattered<S>>,
    /// The rows of one that was scattered, after the one at hand; the next one is the last here.
    waiting: Vec<Row<S>>,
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
    /// It is by an x264 from before its build 151, which differed from the standard: parts of 8 x 8 without a
    /// transform are predicted from neighbours that are not smoothed, and where it is said of each whether it
    /// has any coefficients, neighbours with another transform count as not there.
    pub own_way: bool,
}

impl<'a, S: Samples> Maker<'a, S> {
    pub fn new(
        frame: &'a Frame<S>,
        picture: Picture,
        sps: &'a Sps,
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
        // (Of those of the picture before only that they are made is forgotten: whoever looks at one asks that first.)
        room.mbs.iter_mut().for_each(|mb| mb.slice = 0);
        room.mbs.resize(size.columns * size.rows, Mb::default());
        Self {
            sps,
            frame,
            part: picture.part,
            orders: picture.orders,
            size,
            pairs: frame.rows == Rows::Pairs,
            depth,
            top: depth.map(|depth| (1 << depth) - 1),
            // (Said of every stream that may have fields.)
            inference: sps.direct_8x8_inference_flag || !sps.frame_mbs_only_flag,
            plain: sps.qpprime_y_zero_transform_bypass_flag,
            own_way: picture.own_way,
            mbs: &mut room.mbs,
            slices: Vec::new(),
            row: 0,
            motion: no_motion(size.columns, unit),
            band: Band::new(size, unit),
            above: None,
            next: 0,
            scattered: None,
            waiting: Vec::new(),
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

    /// All of a picture. `jobs`: its slices, whose macroblocks come in their order, but where they are dealt out
    /// to groups. Says whether each macroblock was one of theirs.
    pub fn make(mut self, jobs: &[Job<S>]) -> bool {
        // (All slices of a picture say the same of its groups.)
        let of = |job: &Job<S>| groups(self.sps, &job.pps, &job.header);
        if let Some(groups) = jobs.first().and_then(of) {
            self.scatter(groups);
        }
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
            let _ = if job.of_films(self.size) && !self.plain {
                Slice::<S, true>::new(job, &mut self).and_then(|mut slice| slice.run())
            } else {
                Slice::<S, false>::new(job, &mut self).and_then(|mut slice| slice.run())
            };
        }
        self.gather();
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
        let of_rows = |at: usize| match at.checked_sub(columns) {
            Some(at) => (1, at),
            None => (0, at),
        };
        if let Some(at) = at.checked_sub(first) {
            let (row, at) = of_rows(at);
            return self.motion[row].get(at);
        }
        if let Some(all) = &self.scattered {
            let many = columns * self.frame.rows.unit();
            let motion = &all.rows.get(at / many)?.motion;
            let (row, at) = of_rows(at % many);
            return motion[row].get(at);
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
        if self.scattered.is_some() {
            let (y, x) = self.place(mb);
            // (None comes twice.)
            let there = self.mbs.get(y * self.size.columns + x);
            there.filter(|mb| mb.slice == 0).ok_or(Damaged)?;
            self.turn_to(y / self.frame.rows.unit());
            return Ok(());
        }
        while self.next < mb {
            self.enter(self.next);
            let (y, x) = self.place(self.next);
            if self.mbs[y * self.size.columns + x].slice == 0 {
                self.borrow(self.next);
            }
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
    /// A macroblock is made. Says which one of its slice comes next.
    pub fn after(&mut self, mb: usize) -> usize {
        if let Some(Scattered { groups, .. }) = &self.scattered {
            let own = groups.get(mb);
            let rest = groups.iter().skip(mb + 1);
            return mb + 1 + rest.take_while(|group| Some(*group) != own).count();
        }
        self.next = mb + 1;
        self.next
    }

    /// The macroblocks of the picture come in no order from now on.
    fn scatter(&mut self, groups: Vec<u8>) {
        let unit = self.frame.rows.unit();
        let rows = (0..self.size.rows / unit).map(|_| Row {
            band: Band::new(self.size, unit),
            motion: no_motion(self.size.columns, unit),
        });
        self.scattered = Some(Scattered {
            groups,
            rows: rows.collect(),
        });
    }
    /// Has another row of a scattered picture at hand, with the lowest lines of the one above as they are now.
    fn turn_to(&mut self, row: usize) {
        let unit = self.frame.rows.unit();
        let Some(Scattered { rows, .. }) = &mut self.scattered else {
            return;
        };
        if row == self.row / unit {
            return;
        }
        for i in [self.row / unit, row] {
            std::mem::swap(&mut self.band, &mut rows[i].band);
            std::mem::swap(&mut self.motion, &mut rows[i].motion);
        }
        self.row = row * unit;
        if let Some(above) = row.checked_sub(1).and_then(|above| rows.get(above)) {
            self.band.goes_under(&above.band, self.size, unit);
        }
    }
    /// All slices of a scattered picture came: now its rows are finished one after the other, and what did not
    /// come is found on the way.
    fn gather(&mut self) {
        self.turn_to(0);
        if let Some(all) = self.scattered.take() {
            self.waiting = all.rows;
            self.waiting.reverse();
            // (That of the row at hand.)
            self.waiting.pop();
        }
    }

    /// The row at hand is made: its edges are smoothed, and the one above it is done.
    fn finish_row(&mut self) {
        let unit = self.frame.rows.unit();
        let before = match self.frame.rows {
            Rows::Fields => field_of(self.part) * self.size.rows,
            _ => 0,
        };
        let (motion, next) = match self.waiting.pop() {
            Some(row) => (row.motion, row.band),
            None => {
                let mut next = Band::new(self.size, unit);
                next.goes_under(&self.band, self.size, unit);
                (no_motion(self.size.columns, unit), next)
            }
        };
        let done = std::mem::replace(&mut self.motion, motion);
        for (i, motion) in done.into_iter().enumerate().take(unit) {
            self.frame
                .give_motion(before + self.row + i, motion.into_boxed_slice());
        }
        if self.smooth {
            self.smooth_rows();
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
            let ([wide, high], stride) = (self.size.side(c), self.size.stride(c));
            for line in 0..high {
                let line = if field {
                    2 * line + 1
                } else {
                    row * high + line
                };
                let out = &mut self.band.planes[c][(unit + line) * stride + x * wide..][..wide];
                if let Some((from, part)) = &self.spare {
                    let (first, step) = lines_of(*part);
                    let line = (self.row * high + line) * step + first;
                    out.copy_from_slice(&from.line(c, line)[x * wide..][..wide]);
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
        self.motion[row][x] = Motion {
            field,
            ..Motion::NONE
        };
    }
}
