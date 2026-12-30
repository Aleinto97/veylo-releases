//! A picture under way: a row of squares of 16 x 16 after the other is made, its edges are smoothed, and
//! four rows at a time are handed over as soon as nothing below them changes them any more.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use super::super::bands::{Band, Frame, Shape, Shelf};
use super::super::between::{self, From};
use super::super::boolean::Bools;
use super::edges::{Lines, Smooth};
use super::header::Header;
use super::intra::{four, whole, ABOVE, BESIDE};
use super::read::*;
use super::tables::BETWEEN;
use super::transform::{add, first_ones};

/// How a picture is kept: whole squares, for what lies beyond the edge of the film counts for those that
/// are made from it.
pub(super) fn shape_of(size: [usize; 2]) -> Shape {
    let [wide, high] = size.map(|v| v.next_multiple_of(16));
    Shape {
        wide,
        high,
        planes: 3,
        halved: [1, 1],
        band: 6,
        // (Blocks are written to a little beyond their right side.)
        room: 16,
    }
}

/// All that a picture is made from.
pub(super) struct Plan {
    pub header: Header,
    /// The odds of its coefficients.
    pub odds: Box<[[[[u8; 11]; 3]; 8]; 4]>,
    pub squares: Vec<Square>,
    pub data: Vec<u8>,
    /// Where in it the parts with the coefficients lie: every so many-th row is in the same.
    pub parts: Vec<Range<usize>>,
    /// The last picture, the golden one and the other one.
    pub references: [Option<Arc<Frame<u8, ()>>>; 3],
}

/// What one thread needs for a picture, kept for the next one.
pub(super) struct Own {
    /// The lowest line of the row above, from before anything smoothed it, with one sample before it and
    /// four behind it.
    above: [Vec<u8>; 3],
    /// Which blocks of the squares above had coefficients.
    some: Vec<Beside>,
    coefficients: Box<Coefficients>,
    /// Whether the edges within each square of the row at hand are smoothed.
    inside: Vec<bool>,
    between: Box<between::Work<u8>>,
}
impl Default for Own {
    fn default() -> Self {
        Self {
            above: Default::default(),
            some: Vec::new(),
            coefficients: Box::default(),
            inside: Vec::new(),
            between: Box::new(between::Work::new(&BETWEEN)),
        }
    }
}

/// Makes a picture. Says whether every square of it could be made. `smoothed`: with the filter over its
/// edges.
pub(super) fn make(
    frame: &Frame<u8, ()>,
    plan: &Plan,
    own: &mut Own,
    shelf: &Shelf<u8>,
    stop: &AtomicBool,
    smoothed: bool,
) -> bool {
    let (shape, header) = (frame.shape, &plan.header);
    let (rows, columns) = (shape.high / 16, shape.wide / 16);
    let mut parts: Vec<Bools> = (plan.parts.iter())
        .map(|part| Bools::of(&plan.data[part.clone()]))
        .collect();
    for (c, above) in own.above.iter_mut().enumerate() {
        above.clear();
        above.resize(shape.wide(c) + 5, ABOVE);
    }
    own.some.clear();
    own.some.resize(columns, Beside::default());
    let smooth = Smooth::new(header);
    let mut maker = Maker {
        plan,
        strides: [0, 1, 2].map(|c| shape.stride(c)),
        columns,
        own,
        sound: true,
    };
    let (mut now, mut before) = (Band::<u8>::default(), None::<Band<u8>>);
    let squares = plan.squares.chunks_exact(columns);
    let many = parts.len().max(1);
    for (row, squares) in squares.enumerate().take(rows) {
        if row % 4 == 0 {
            if stop.load(Ordering::Relaxed) {
                return false;
            }
            now = shelf.take(shape);
        }
        let bits = &mut parts[row % many];
        maker.row(row, squares, bits, &mut now);
        let first = row % 4 == 0;
        if smoothed {
            let mut none = Band::<u8>::default();
            let mut above = before.as_mut().unwrap_or(&mut none).iter_mut();
            let mut planes = now
                .iter_mut()
                .zip(maker.strides)
                .map(|(now, stride)| Lines {
                    now,
                    before: above.next().expect("three planes"),
                    stride,
                });
            let mut planes: [Lines; 3] = [(); 3].map(|_| planes.next().expect("three planes"));
            for (column, square) in squares.iter().enumerate() {
                let made = match square.luma {
                    FOURS | 0..STILL => usize::from(square.luma != FOURS),
                    how => usize::from(how - STILL) + 1,
                };
                let of = &header.levels[usize::from(square.segment)];
                let level = of[usize::from(square.from & 3)][made & 3];
                let at = [column * 16, row % 4 * 16];
                let there = [column > 0, row > 0];
                smooth.square(&mut planes, at, level, maker.own.inside[column], there);
            }
        }
        if first {
            if let Some(before) = before.take() {
                frame.give(row / 4 - 1, before);
            }
        }
        if row % 4 == 3 || row + 1 == rows {
            before = Some(std::mem::take(&mut now));
        }
    }
    if let Some(last) = before {
        frame.give(rows.div_ceil(4) - 1, last);
    }
    maker.sound && parts.iter().all(|part| !part.overrun())
}

/// The bit of the block that the first ones of luma are made of.
const FIRST_ONES: u32 = 1 << 24;

struct Maker<'a> {
    plan: &'a Plan,
    strides: [usize; 3],
    columns: usize,
    own: &'a mut Own,
    /// Nothing was asked for that is not there.
    sound: bool,
}
impl Maker<'_> {
    /// Makes a row of squares, and keeps its lowest line for the next one.
    fn row(&mut self, row: usize, squares: &[Square], bits: &mut Bools, now: &mut Band<u8>) {
        let plan = self.plan;
        let mut left = Beside::default();
        // (To the left of every row but the first there is something else at the corner, too.)
        for above in &mut self.own.above {
            above[0] = if row > 0 { BESIDE } else { ABOVE };
        }
        self.own.inside.clear();
        for (column, square) in squares.iter().enumerate() {
            let beside = [&mut self.own.some[column], &mut left];
            let mut some = match square.empty {
                true => {
                    nothing(square, beside);
                    0
                }
                false => {
                    let by = &plan.header.quantisers[usize::from(square.segment & 3)];
                    let out = &mut *self.own.coefficients;
                    coefficients(bits, &plan.odds, square, by, beside, out)
                }
            };
            let split = matches!(square.luma, FOURS | SPLIT_UP);
            self.own.inside.push(some > 0 || split);
            if some & FIRST_ONES > 0 {
                let c = &mut *self.own.coefficients;
                let first = first_ones(&c.all[24]);
                c.all[24] = [0; 16];
                for (i, first) in first.into_iter().enumerate() {
                    if first != 0 {
                        c.all[i][0] = first;
                        c.many[i] = if some >> i & 1 > 0 { c.many[i] } else { 1 };
                        some |= 1 << i;
                    }
                }
                some &= !FIRST_ONES;
            }
            if square.from > 0 {
                self.taken(now, row, column, square);
            } else {
                self.own(now, row, column, square, some);
            }
            // (Those of 4 x 4 are done, each before the next one was made.)
            self.added(
                now,
                row,
                column,
                if square.luma == FOURS {
                    some >> 16 << 16
                } else {
                    some
                },
            );
        }
        for (c, above) in self.own.above.iter_mut().enumerate() {
            let lines = if c == 0 { 16 } else { 8 };
            let long = self.columns * lines;
            let last = ((row % 4 + 1) * lines - 1) * self.strides[c];
            above[1..=long].copy_from_slice(&now[c][last..last + long]);
            // (Beyond the picture the last one goes on.)
            let end = above[long];
            above[long + 1..].fill(end);
        }
    }
    /// Where a block of 4 x 4 of a square lies: its plane, and its first sample.
    fn place(&self, row: usize, column: usize, i: usize) -> (usize, usize) {
        let (c, side, x, y) = match i {
            0..16 => (0, 16, i % 4, i / 4),
            _ => (1 + (i - 16) / 4, 8, i % 2, i / 2 % 2),
        };
        let line = row % 4 * side + y * 4;
        (c, line * self.strides[c] + column * side + x * 4)
    }
    /// Adds what the coefficients of some blocks come to: a bit for each.
    fn added(&mut self, now: &mut Band<u8>, row: usize, column: usize, mut these: u32) {
        while these > 0 {
            let i = these.trailing_zeros() as usize;
            these &= these - 1;
            let (c, at) = self.place(row, column, i);
            let Coefficients { all, many } = &mut *self.own.coefficients;
            let block = &mut all[i];
            add(block, many[i], &mut now[c][at..], self.strides[c]);
            *block = [0; 16];
        }
    }

    /// A square made from what lies around it.
    fn own(&mut self, now: &mut Band<u8>, row: usize, column: usize, square: &Square, some: u32) {
        let there = [column > 0, row > 0];
        if square.luma == FOURS {
            self.fours(now, row, column, square, some);
        } else {
            self.whole::<16>(now, 0, row, column, square.luma, there);
        }
        for c in 1..3 {
            self.whole::<8>(now, c, row, column, square.chroma, there);
        }
    }
    fn whole<const N: usize>(
        &mut self,
        now: &mut Band<u8>,
        c: usize,
        row: usize,
        column: usize,
        mode: u8,
        there: [bool; 2],
    ) {
        let stride = self.strides[c];
        let at = row % 4 * N * stride + column * N;
        let above = &self.own.above[c][column * N..];
        let mut left = [BESIDE; N];
        if there[0] {
            for (left, line) in left.iter_mut().zip(now[c][at - 1..].chunks(stride)) {
                *left = line[0];
            }
        }
        let over = above[1..].first_chunk().expect("as many");
        whole::<N>(
            mode,
            &mut now[c][at..],
            stride,
            over,
            above[0],
            &left,
            there,
        );
    }
    /// Squares of 4 x 4, each made before the next one, for that is made from it.
    fn fours(&mut self, now: &mut Band<u8>, row: usize, column: usize, square: &Square, some: u32) {
        let stride = self.strides[0];
        // The line above the square, with the four samples beyond it on its right: for all of its fours at
        // its right side these are what lies there.
        let above: [u8; 21] = self.own.above[0][column * 16..][..21]
            .try_into()
            .expect("as many");
        for (i, mode) in square.fours.into_iter().enumerate() {
            let (x, y) = (i % 4 * 4, i / 4 * 4);
            let at = (row % 4 * 16 + y) * stride + column * 16 + x;
            let plane = &mut now[0];
            let mut around = [BESIDE; 13];
            if column > 0 || x > 0 {
                for (k, around) in around[..4].iter_mut().rev().enumerate() {
                    *around = plane[at + k * stride - 1];
                }
            }
            if y == 0 {
                around[4..].copy_from_slice(&above[x..x + 9]);
            } else {
                let over = &plane[at - stride..];
                around[5..9].copy_from_slice(&over[..4]);
                match x {
                    12 => around[9..].copy_from_slice(&above[17..]),
                    _ => around[9..].copy_from_slice(&over[4..8]),
                }
                if column > 0 || x > 0 {
                    around[4] = plane[at - stride - 1];
                }
            }
            four(mode, &mut plane[at..], stride, &around);
            self.added(now, row, column, some & 1 << i);
        }
    }

    /// A square taken from another picture (section 18).
    fn taken(&mut self, now: &mut Band<u8>, row: usize, column: usize, square: &Square) {
        let from = &self.plan.references[usize::from(square.from.clamp(1, 3)) - 1];
        let Some(from) = from else {
            self.sound = false;
            return;
        };
        let header = &self.plan.header;
        let mut piece = |c: usize, at: [usize; 2], size: usize, far: [i32; 2]| {
            let side = if c == 0 { 16 } else { 8 };
            let (x, y) = (column * side + at[0], row % 4 * side + at[1]);
            let stride = self.strides[c];
            let from = From {
                frame: from,
                at: [
                    (x * 16) as i32 + far[1],
                    ((row * side + at[1]) * 16) as i32 + far[0],
                ],
                step: [16; 2],
                filter: header.between,
                wide: size,
                high: size,
            };
            let to = between::To {
                out: &mut now[c][y * stride + x..],
                stride,
                top: 255,
                second: false,
            };
            from.make(&mut self.own.between, c, to);
        };
        // (Told in quarters of a sample of luma, which are eighths of one of chroma.)
        let luma = |far: Far| far.map(|v| i32::from(v) * 4);
        let chroma = |far: [i32; 2]| match header.whole {
            true => far.map(|v| (v & !7) * 2),
            false => far.map(|v| v * 2),
        };
        if square.luma != SPLIT_UP {
            let far = square.far[0];
            piece(0, [0; 2], 16, luma(far));
            for c in 1..3 {
                piece(c, [0; 2], 8, chroma(far.map(i32::from)));
            }
            return;
        }
        for (quarter, first) in [0, 2, 8, 10].into_iter().enumerate() {
            let at = [quarter % 2 * 8, quarter / 2 * 8];
            let these = [first, first + 1, first + 4, first + 5].map(|i| square.far[i]);
            if these == [these[0]; 4] {
                piece(0, at, 8, luma(these[0]));
            } else {
                for (i, far) in these.into_iter().enumerate() {
                    piece(0, [at[0] + i % 2 * 4, at[1] + i / 2 * 4], 4, luma(far));
                }
            }
            // The mean of the four, rounded away from zero.
            let mean = [0, 1].map(|k| {
                let sum: i32 = these.iter().map(|far| i32::from(far[k])).sum();
                (sum.abs() + 2) / 4 * sum.signum()
            });
            for c in 1..3 {
                piece(c, [at[0] / 2, at[1] / 2], 4, chroma(mean));
            }
        }
    }
}
