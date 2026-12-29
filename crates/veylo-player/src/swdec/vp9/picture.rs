//! A picture under way: read from its first bit to its last, then made, a row of blocks of 64 x 64
//! after the other, each smoothed as soon as it is whole and handed over with the next one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::super::bands::{Band, Frame, Sample, Shape, Shelf};
use super::super::threads::Turn;
use super::edges::{Edges, Lines, Outline, Smooth, Smoothed};
use super::inter::{self, From};
use super::intra::{looks_right, predict, Around};
use super::read::{fours, Block, Column, Far, Part, Reader, EIGHT};
use super::tables::{HIGH, WIDE};
use super::transform;
use crate::bitstream::vp9::Vp9FrameHeader;

/// How a picture is kept.
pub(super) fn shape_of(header: &Vp9FrameHeader) -> Shape {
    let wide = header.width as usize;
    Shape {
        wide,
        high: header.height as usize,
        planes: 3,
        halved: [
            u32::from(header.color.subsampling_x),
            u32::from(header.color.subsampling_y),
        ],
        band: 6,
        // (Blocks reach over the edge up to the next 64th sample, and are written to a little beyond
        // their right side.)
        room: wide.next_multiple_of(64) - wide + 16,
    }
}

/// A picture this one is made from.
pub(super) struct Reference<S: Sample> {
    pub frame: Arc<Frame<S, ()>>,
    /// How large it is against this one, in parts of `2^14`, across and down.
    scale: [i32; 2],
}
impl<S: Sample> Reference<S> {
    /// `None` if it is so much larger or smaller that the format does not allow it.
    pub fn new(frame: Arc<Frame<S, ()>>, shape: Shape) -> Option<Self> {
        let from = frame.shape;
        let fits = |own: usize, other: usize| 2 * own >= other && own <= 16 * other;
        if !fits(shape.wide, from.wide) || !fits(shape.high, from.high) {
            return None;
        }
        let scale = [(from.wide, shape.wide), (from.high, shape.high)];
        Some(Self {
            frame,
            scale: scale.map(|(other, own)| ((other << 14) / own) as i32),
        })
    }
}

/// All that a picture is made from.
pub(super) struct Plan<S: Sample> {
    pub header: Vp9FrameHeader,
    pub data: Arc<Vec<u8>>,
    pub references: [Option<Reference<S>>; 3],
    /// What stands in for a part nobody can read.
    pub spare: Option<Arc<Frame<S, ()>>>,
}

/// What one thread needs for a picture, kept for the next one.
pub(super) struct Own<S: Sample> {
    /// What the bits say, for each column of tiles.
    columns: Vec<Box<Column>>,
    /// The edges of the blocks of the row at hand, of luma and of chroma.
    edges: Vec<[Edges; 2]>,
    /// The lowest line of the row above, from before anything smoothed it, as the prediction inside
    /// the picture wants it.
    above: [Vec<S>; 3],
    around: Around<S>,
    transform: Box<transform::Work>,
    inter: Box<inter::Work<S>>,
}
impl<S: Sample> Default for Own<S> {
    fn default() -> Self {
        Self {
            columns: Vec::new(),
            edges: Vec::new(),
            above: Default::default(),
            around: Around::default(),
            transform: Box::default(),
            inter: Box::default(),
        }
    }
}

/// Makes a picture. Says whether every block of it could be read. `turn`: when its bits are read, for
/// the odds of one go by all symbols of the one before it.
pub(super) fn make<S: Smoothed>(
    frame: &Frame<S, ()>,
    plan: &Plan<S>,
    turn: Turn<Box<Reader>>,
    own: &mut Own<S>,
    shelf: &Shelf<S>,
    stop: &AtomicBool,
) -> bool {
    // (Whoever had it before gave it up: then this one begins anew.)
    let mut reader = turn.wait().unwrap_or_default();
    let stopped = || stop.load(Ordering::Relaxed);
    if stopped() {
        return false;
    }
    let header = &plan.header;
    let whole = reader.read(header, &plan.data, &mut own.columns, &turn);
    turn.pass(reader);
    let Own {
        columns: tiles,
        edges,
        above,
        around,
        transform,
        inter,
    } = own;
    let shape = frame.shape;
    let (rows, columns) = (shape.high.div_ceil(8), shape.wide.div_ceil(8));
    for (c, above) in above.iter_mut().enumerate() {
        above.resize(shape.stride(c), S::default());
    }
    let depth = u32::from(header.color.bit_depth);
    let sharpness = header.loop_filter.sharpness;
    let smooth = Smooth::new(sharpness, depth);
    let mut maker = Maker {
        plan,
        shape,
        depth,
        rows,
        columns,
        lossless: header.lossless(),
        row: 0,
        above,
        around,
        transform,
        inter,
        sound: true,
    };
    let mut before: Option<Band<S>> = None;
    for row in 0..rows.div_ceil(8) {
        if stopped() {
            return false;
        }
        let mut now = shelf.take(shape);
        maker.row = row * 8;
        let parts = || {
            tiles
                .iter()
                .filter_map(|tile| Some((tile.first, tile.parts.get(row)?)))
        };
        if parts().count() == 0 || parts().any(|(_, part)| !part.whole) {
            borrow(plan.spare.as_deref(), &mut now, shape, row, depth);
        }
        edges.clear();
        edges.resize(columns.div_ceil(8), Default::default());
        for (first, part) in parts() {
            maker.part(first, part, &mut now, edges);
        }
        for (c, above) in maker.above.iter_mut().enumerate() {
            let lines = 1 << shape.band(c);
            above.copy_from_slice(&now[c][(lines - 1) * shape.stride(c)..]);
        }
        if header.loop_filter.level > 0 {
            let mut none = Band::<S>::default();
            let before = before.as_mut().unwrap_or(&mut none);
            let mut planes: Vec<Lines<S>> = now
                .iter_mut()
                .zip(before.iter_mut())
                .enumerate()
                .map(|(c, (now, before))| Lines {
                    now,
                    before,
                    stride: shape.stride(c),
                })
                .collect();
            smooth.row(edges, shape, &mut planes);
        }
        if let Some(before) = before.replace(now) {
            frame.give(row - 1, before);
        }
    }
    if let Some(last) = before {
        frame.give(rows.div_ceil(8) - 1, last);
    }
    whole && maker.sound
}

/// A row nobody can read is what was there in another picture, if there is one of its size.
fn borrow<S: Sample>(
    spare: Option<&Frame<S, ()>>,
    now: &mut Band<S>,
    shape: Shape,
    row: usize,
    depth: u32,
) {
    let spare = spare.filter(|spare| spare.shape == shape);
    for (c, plane) in now.iter_mut().enumerate() {
        plane.fill(S::of(1 << (depth - 1)));
        let first = row << shape.band(c);
        let lines = plane.chunks_exact_mut(shape.stride(c)).enumerate();
        for (y, line) in lines.take(shape.high(c).saturating_sub(first)) {
            if let Some(spare) = spare {
                line[..shape.wide(c)].copy_from_slice(spare.line(c, first + y));
            }
        }
    }
}

struct Maker<'a, S: Sample> {
    plan: &'a Plan<S>,
    shape: Shape,
    depth: u32,
    /// Of the picture, in blocks of 8 x 8.
    rows: usize,
    columns: usize,
    lossless: bool,
    /// The first of the row at hand.
    row: usize,
    above: &'a mut [Vec<S>; 3],
    around: &'a mut Around<S>,
    transform: &'a mut transform::Work,
    inter: &'a mut inter::Work<S>,
    /// Nothing was asked for that is not there.
    sound: bool,
}
impl<S: Sample> Maker<'_, S> {
    /// The blocks of a tile, which begins at column `first`, in the row at hand.
    fn part(&mut self, first: usize, part: &Part, now: &mut Band<S>, edges: &mut [[Edges; 2]]) {
        let (mut counts, mut coefficients) = (part.counts.iter(), part.coefficients.get());
        let mut next = || {
            let count = counts.next().copied().unwrap_or(0);
            let list = coefficients.split_off(..usize::from(count & 0x7ff).min(coefficients.len()));
            (list.unwrap_or_default(), (count >> 14) as u8)
        };
        for b in &part.blocks {
            let (row, column) = (usize::from(b.row), usize::from(b.column));
            let inter = b.refs[0] != 0;
            let of = usize::from(b.size);
            let mut outline = Outline {
                at: [row, column],
                size: [usize::from(HIGH[of]), usize::from(WIDE[of])],
                tx: b.tx[0],
                inside: !inter || !b.empty,
                level: b.level,
            };
            let end = [self.rows, self.columns];
            let [luma, chroma] = &mut edges[column / 8];
            luma.add(&outline, end, [false; 2]);
            outline.tx = b.tx[1];
            let [across, down] = self.shape.halved(1).map(|half| half == 1);
            chroma.add(&outline, end, [down, across]);
            if inter {
                self.taken(now, 0, b);
                self.taken(now, 1, b);
                if b.empty {
                    continue;
                }
            }
            for (c, plane) in now.iter_mut().enumerate() {
                self.rest(plane, c, b, column > first, &mut next);
            }
        }
    }
    /// What a block has in a plane: its first sample in the row at hand, and how many of its samples
    /// lie in the picture (up to the next eighth line and column).
    fn place(&self, c: usize, b: &Block) -> ([usize; 2], [usize; 2]) {
        let half = self.shape.halved(c);
        let of = usize::from(b.size.max(EIGHT));
        let one = |at: u16, long: u8, all: usize, first: usize, half: u32| {
            let at = usize::from(at);
            let long = usize::from(long).min(all - at);
            (((at - first) * 8) >> half, (long * 8) >> half)
        };
        let (x, wide) = one(b.column, WIDE[of], self.columns, 0, half[0]);
        let (y, high) = one(b.row, HIGH[of], self.rows, self.row, half[1]);
        ([x, y], [wide, high])
    }
    /// Its transforms one after the other: predicted, if it is made from the picture itself, and with
    /// what the coefficients add.
    fn rest<'b>(
        &mut self,
        plane: &mut [S],
        c: usize,
        b: &Block,
        beside: bool,
        next: &mut impl FnMut() -> (&'b [u32], u8),
    ) {
        let ([x0, y0], [wide, high]) = self.place(c, b);
        let stride = self.shape.stride(c);
        let tx = b.tx[usize::from(c > 0)];
        let side = 4usize << tx;
        let top = (1 << self.depth) - 1;
        let inter = b.refs[0] != 0;
        // (As far as the block goes, in the picture or not.)
        let whole =
            (usize::from(WIDE[usize::from(b.size.max(EIGHT))]) * 8) >> self.shape.halved(c)[0];
        for y in (0..high).step_by(side) {
            for x in (0..wide).step_by(side) {
                let (px, py) = (x0 + x, y0 + y);
                if !inter {
                    let mode = match (c, b.size) {
                        (0, size) if size < EIGHT => b.modes[(y / 4 * 2 + x / 4) & 3],
                        (0, _) => b.modes[3],
                        _ => b.chroma_mode,
                    };
                    let there = [beside || x > 0, self.row > 0 || py > 0];
                    self.look_around(plane, c, (px, py), tx, mode, there, x + side < whole);
                    let out = &mut plane[py * stride + px..];
                    predict(out, stride, tx, mode, self.around, there, self.depth);
                }
                if b.empty {
                    continue;
                }
                let (list, kind) = next();
                if list.is_empty() {
                    continue;
                }
                let to = transform::To {
                    out: &mut plane[py * stride + px..],
                    stride,
                    top,
                };
                match self.lossless {
                    true => transform::add_exact(list, to),
                    false => transform::add(self.transform, tx, kind, list, to),
                }
            }
        }
    }
    /// The samples around a transform (8.5.1).
    #[allow(clippy::too_many_arguments)]
    fn look_around(
        &mut self,
        plane: &[S],
        c: usize,
        (px, py): (usize, usize),
        tx: u8,
        mode: u8,
        there: [bool; 2],
        inner: bool,
    ) {
        let half = self.shape.halved(c);
        let (stride, side) = (self.shape.stride(c), 4usize << tx);
        let near = |v: i32| S::of((1 << (self.depth - 1)) + v);
        let around = &mut *self.around;
        if there[1] {
            let line = match py {
                0 => &self.above[c][..],
                _ => &plane[(py - 1) * stride..][..stride],
            };
            // As many as there are in the picture; the rest is as the last one.
            let end = (self.columns * 8) >> half[0];
            let many = if tx == 0 && inner { 8 } else { side };
            let inside = many.min(end - px);
            around.above[..inside].copy_from_slice(&line[px..px + inside]);
            if inside < 2 * side && (looks_right(mode) || inside < side) {
                let last = around.above[inside - 1];
                around.above[inside..2 * side].fill(last);
            }
            around.corner = if there[0] { line[px - 1] } else { near(1) };
        } else {
            around.above[..2 * side].fill(near(-1));
            around.corner = near(-1);
        }
        if there[0] {
            let end = ((self.rows - self.row) * 8) >> half[1];
            let lines = plane[py * stride..].chunks(stride);
            let mut last = near(0);
            for (left, line) in around.left[..side].iter_mut().zip(lines.take(end - py)) {
                *left = line[px - 1];
                last = *left;
            }
            if end - py < side {
                around.left[end - py..side].fill(last);
            }
        } else {
            around.left[..side].fill(near(1));
        }
    }

    /// A block of luma (`c` is 0) or of both planes of chroma from one or two other pictures (8.5.2).
    fn taken(&mut self, now: &mut Band<S>, c: usize, b: &Block) {
        let (at, size) = self.place(c, b);
        let pictures = 0..1 + usize::from(b.refs[1] != 0);
        if b.size >= EIGHT {
            for which in pictures {
                self.from(now, c, b, which, b.far[3][which], at, size);
            }
            return;
        }
        // The smallest ones by their quarters, and chroma with what these have in common. (Each from
        // both pictures before the next: it is written to a little beyond its right side.)
        let halved = self.shape.halved(c).map(|v| v == 1);
        let (step_x, step_y) = match c {
            0 => fours(b.size),
            _ => (1, 1),
        };
        let across = size[0] / 4;
        for y in (0..size[1] / 4).step_by(step_y) {
            for x in (0..across).step_by(step_x) {
                let i = y * across + x;
                let of: &[usize] = match (c, halved) {
                    (0, _) => &[y * 2 + x],
                    (_, [false, false]) => &[i],
                    (_, [false, true]) => &[i, i + 2],
                    (_, [true, false]) => &[i, i + 1],
                    _ => &[0, 1, 2, 3],
                };
                let at = [at[0] + 4 * x, at[1] + 4 * y];
                for which in pictures.clone() {
                    let far = mean(of.iter().map(|quarter| b.far[quarter & 3][which]));
                    self.from(now, c, b, which, far, at, [4 * step_x, 4 * step_y]);
                }
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn from(
        &mut self,
        now: &mut Band<S>,
        c: usize,
        b: &Block,
        which: usize,
        far: Far,
        [x, y]: [usize; 2],
        [wide, high]: [usize; 2],
    ) {
        let reference = &self.plan.references[usize::from(b.refs[which].max(1) - 1) % 3];
        let Some(reference) = reference else {
            self.sound = false;
            return;
        };
        let half = self.shape.halved(c);
        let of = usize::from(b.size);
        // No farther out of the picture than the block is long, and a little more (8.5.2.2).
        let clamp = |far: i16, at: u16, long: u8, all: usize, half: u32| {
            let (at, long) = (i32::from(at), i32::from(long));
            let (before, behind) = (
                -(at * 128) >> half,
                ((all as i32 - long - at) * 128) >> half,
            );
            let more = (4 + ((long * 8) >> half)) << 4;
            let far = (2 * i32::from(far)) >> half;
            far.max(before - more).min(behind + more - 16)
        };
        let far = [
            clamp(far[1], b.column, WIDE[of], self.columns, half[0]),
            clamp(far[0], b.row, HIGH[of], self.rows, half[1]),
        ];
        let first = (self.row * 8) >> half[1];
        let here = [x as i32, (first + y) as i32];
        let (mut at, mut step) = ([0; 2], [16; 2]);
        for i in 0..2 {
            let scale = reference.scale[i];
            if scale == 1 << 14 {
                at[i] = here[i] * 16 + far[i];
                continue;
            }
            // (8.5.2.3: the parts of a sample go by where luma lies, for chroma as well.)
            let scaled = |v: i32| ((i64::from(v) * i64::from(scale)) >> 14) as i32;
            let part = scaled(16 * (here[i] << half[i])) & 15;
            at[i] = scaled(here[i]) * 16 + scaled(far[i]) + part;
            step[i] = scaled(16);
        }
        let from = From {
            frame: &reference.frame,
            c,
            at,
            step,
            filter: b.filter,
            wide,
            high,
        };
        let stride = self.shape.stride(c);
        let top = (1 << self.depth) - 1;
        fn to<S>(
            plane: &mut [S],
            y: usize,
            x: usize,
            stride: usize,
            top: i32,
            second: bool,
        ) -> inter::To<'_, S> {
            inter::To {
                out: &mut plane[y * stride..],
                stride,
                x,
                top,
                second,
            }
        }
        let [luma, u, v] = now;
        match c {
            0 => from.make(self.inter, &mut [to(luma, y, x, stride, top, which == 1)]),
            _ => from.make(
                self.inter,
                &mut [u, v].map(|plane| to(plane, y, x, stride, top, which == 1)),
            ),
        }
    }
}
/// The mean of one, two or four motions, rounded away from zero.
fn mean(all: impl ExactSizeIterator<Item = Far>) -> Far {
    let many = all.len() as i32;
    let sum = all.fold([0; 2], |sum: [i32; 2], far| {
        [sum[0] + i32::from(far[0]), sum[1] + i32::from(far[1])]
    });
    sum.map(|v| ((v + v.signum() * (many / 2)) / many) as i16)
}
