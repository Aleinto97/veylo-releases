//! The coefficients of blocks: how they are read, and what those of blocks that need no other picture take
//! over from their neighbours (7.1.4, 8.1.3 and 8.3.6 of SMPTE ST 421).

use super::super::codes::{Bits, Codes, Damaged, Done};
use super::super::lanes::I16x8;
use super::header::{Lines, Parts, Picture};
use super::looks::{Runs, Shape, Tables, ALL, OTHERWISE, SHORT};
use super::tables::{SCANS_4X4, SCANS_4X8, SCANS_8X4, SCANS_8X8, SCANS_OF_OWN};
use super::transform::{Block, Reach};

/// How far coefficients lie from each other in a macroblock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Scale {
    pub q: u8,
    /// One step, and how much farther all are from nothing.
    step: i16,
    more: i16,
    /// The step of the first ones of blocks that need no other picture.
    first: i16,
}
impl Scale {
    /// `usual`: it is that of the picture. (Only then there may be half a step more.)
    pub fn new(picture: &Picture, q: u8, usual: bool) -> Self {
        let q = q.clamp(1, 31);
        let v = i16::from(q);
        Self {
            q,
            step: 2 * v + i16::from(picture.half && usual),
            more: if picture.even { 0 } else { v },
            first: match v {
                1 | 2 => 2 * v,
                3 | 4 => 8,
                _ => v / 2 + 6,
            },
        }
    }
    pub fn first_step(&self) -> i16 {
        self.first
    }
    #[inline(always)]
    fn of(&self, v: i16) -> i16 {
        let sign = v >> 15;
        let more = (self.more ^ sign).wrapping_sub(sign);
        v.wrapping_mul(self.step).wrapping_add(more)
    }
    /// All of a block.
    #[inline(always)]
    fn all(&self, block: &mut Block) {
        let none = I16x8::all(0);
        let (step, more) = (I16x8::all(self.step), I16x8::all(self.more));
        for column in block.as_chunks_mut::<8>().0 {
            let v = I16x8::of(*column);
            let (below, above) = (v.less(none), none.less(v));
            let more = more.and(above).sub(more.and(below));
            *column = v.mul(step).add(more).get();
        }
    }
}

/// How many bits a coefficient has, and the zeros before it, where no code says them: told once in a picture
/// or a slice, when the first such one comes.
#[derive(Clone, Copy, Default)]
pub(super) struct Sizes {
    known: bool,
    v: u32,
    zeros: u32,
}
/// How the coefficients of a picture are read.
#[derive(Clone, Copy)]
pub(super) struct Way {
    /// Codes of coefficients: of luma that needs no other picture, and of all others.
    own: &'static Runs,
    others: &'static Runs,
    firsts: [&'static Codes; 2],
    shapes: &'static Codes,
    shapes_of_one: &'static Codes,
    quarters: &'static Codes,
    /// Sizes may be anything.
    wide: bool,
    /// Which order they come in: that of the simple and the main profile, that of the advanced one, and there
    /// where a picture has fields.
    order: usize,
    /// Both of them are in it.
    woven: bool,
    parts: Option<Parts>,
}
impl Way {
    pub fn new(picture: &Picture, tables: &'static Tables, advanced: bool) -> Self {
        let lines = picture.front.lines;
        // (High rate for small quantisers, else little motion.)
        let set = |i: usize| match i {
            0 if picture.fine => 0,
            0 => 3,
            i => i,
        };
        let rate = match picture.q {
            1..=4 => 0,
            5..=12 => 1,
            _ => 2,
        };
        Self {
            own: &tables.own[set(picture.sets[1])],
            others: &tables.others[set(picture.sets[0])],
            firsts: [0, 1].map(|c| &tables.firsts[picture.firsts * 2 + c]),
            shapes: &tables.shapes[rate],
            shapes_of_one: &tables.shapes_of_one[rate],
            quarters: &tables.quarters[rate],
            wide: picture.q < 8 || picture.varies(),
            order: match lines {
                _ if !advanced => 0,
                Lines::All => 1,
                _ => 2,
            },
            woven: lines == Lines::Woven,
            parts: picture.parts,
        }
    }
    /// The scans of blocks of 8 x 8 and of 4 x 4 differ only where there are fields.
    fn fields(&self) -> usize {
        self.order >> 1
    }
    /// One coefficient, and how many zeros come before it, 64 more if it is the last one, where a longer code
    /// says so, or none of its own.
    #[cold]
    #[inline(never)]
    fn otherwise(&self, bits: &mut Bits, runs: &Runs, sizes: &mut Sizes) -> Done<(usize, i16)> {
        bits.fill();
        let v = runs.codes.read(bits)?;
        if v != OTHERWISE {
            return Ok((usize::from(v >> 8), i16::from(v as u8 as i8)));
        }
        bits.fill();
        let farther = match (bits.flag(), bits.peek(1)) {
            (true, _) => true,
            (false, 1) => {
                bits.skip(1);
                false
            }
            _ => {
                bits.skip(1);
                return self.plain(bits, sizes);
            }
        };
        // One that is farther from nothing than any behind as many zeros, or that comes later than any that
        // is as far.
        bits.fill();
        let v = runs.codes.read(bits)?;
        if v == OTHERWISE {
            return Err(Damaged);
        }
        let (zeros, v) = (usize::from(v >> 8), i16::from(v as u8 as i8));
        let last = zeros >> 6 & 1;
        if farther {
            let more = runs.most[last].get(zeros & 63).ok_or(Damaged)?;
            return Ok((zeros, v + v.signum() * i16::from(*more)));
        }
        let more = runs.farthest[last][usize::from(v.unsigned_abs())];
        let far = (zeros & 63) + usize::from(more) + 1;
        match far < 64 {
            true => Ok((far | last << 6, v)),
            false => Err(Damaged),
        }
    }
    fn plain(&self, bits: &mut Bits, sizes: &mut Sizes) -> Done<(usize, i16)> {
        let last = bits.read(1) as usize;
        if !sizes.known {
            sizes.known = true;
            sizes.v = match self.wide {
                true => match bits.read(3) {
                    0 => 8 + bits.read(2),
                    v => v,
                },
                false => {
                    let zeros = (0..6).take_while(|_| !bits.flag()).count();
                    2 + zeros as u32
                }
            };
            sizes.zeros = 3 + bits.read(2);
        }
        let zeros = bits.read(sizes.zeros) as usize;
        let below = bits.flag();
        let v = bits.read(sizes.v) as i16;
        Ok((zeros | last << 6, if below { -v } else { v }))
    }
    /// Reads coefficients to where `scan` puts them, from its place `at` on, each as `with` makes it; the
    /// places are counted from `first` on.
    #[inline(always)]
    fn coefficients(
        &self,
        bits: &mut Bits,
        (runs, sizes): (&Runs, &mut Sizes),
        (scan, mut at): (&[u8], usize),
        (block, first): (&mut Block, usize),
        with: impl Fn(i16) -> i16,
    ) -> Done<Reach> {
        // (A copy of its own, so that all of it stays in registers.)
        let mut own = *bits;
        let mut reach = 0;
        loop {
            own.fill_to(SHORT);
            let run = runs.short[own.peek(SHORT) as usize & ((1 << SHORT) - 1)];
            let (zeros, v) = if run.bits > 0 {
                own.skip(run.bits.into());
                (usize::from(run.zeros), i16::from(run.v))
            } else {
                *bits = own;
                let run = self.otherwise(bits, runs, sizes)?;
                own = *bits;
                run
            };
            at += zeros & 63;
            let place = *scan.get(at).ok_or(Damaged)?;
            reach |= place;
            block[(usize::from(place) + first) & 63] = with(v);
            at += 1;
            if zeros > 63 {
                *bits = own;
                return Ok(reach);
            }
        }
    }

    /// A block that is taken from another picture and has coefficients. `first`: it is the first one of its
    /// macroblock that has any, whose shape is known. Says what it is like, and, if it is in one piece, how
    /// far they reach.
    #[inline(always)]
    pub fn other(
        &self,
        bits: &mut Bits,
        scale: &Scale,
        sizes: &mut Sizes,
        shape: Option<Shape>,
        first: bool,
        block: &mut Block,
    ) -> Done<(Parts, u8, Reach)> {
        let (parts, mut some) = match (shape, self.parts) {
            (Some(shape), _) if first => (shape.parts, Some(shape.some)),
            (Some(shape), _) if shape.apart => {
                bits.fill();
                let shape = Shape::of(self.shapes_of_one.read(bits)?);
                (shape.parts, Some(shape.some))
            }
            (Some(shape), _) => (shape.parts, None),
            (None, parts) => (parts.unwrap_or_default(), None),
        };
        if parts == Parts::Fours {
            bits.fill();
            some = Some(self.quarters.read(bits)? as u8);
        }
        let some = match (some, parts) {
            (Some(some), _) => some,
            (None, Parts::Whole) => ALL,
            // One of the halves, or both.
            (None, parts) => match (bits.flag(), parts) {
                (false, _) => ALL,
                (true, parts) => Shape::half(parts, bits.flag()),
            },
        };
        let mut read = |scan: &[u8], first: usize| {
            let runs = (self.others, &mut *sizes);
            self.coefficients(bits, runs, (scan, 0), (&mut *block, first), |v| scale.of(v))
        };
        let (order, fields) = (self.order, self.fields());
        let mut reach = 0;
        match parts {
            Parts::Whole => reach = read(&SCANS_8X8[fields], 0)?,
            Parts::Halves => {
                for (half, first) in [(0b0001, 0), (0b0100, 4)] {
                    if some & half > 0 {
                        read(&SCANS_8X4[order], first)?;
                    }
                }
            }
            Parts::Beside => {
                for (half, first) in [(0b0001, 0), (0b0010, 32)] {
                    if some & half > 0 {
                        read(&SCANS_4X8[order], first)?;
                    }
                }
            }
            Parts::Fours => {
                for (i, first) in [0, 32, 4, 36].into_iter().enumerate() {
                    if some >> i & 1 > 0 {
                        read(&SCANS_4X4[fields], first)?;
                    }
                }
            }
        }
        Ok((parts, some, reach))
    }
    pub fn shape(&self, bits: &mut Bits) -> Done<Shape> {
        bits.fill();
        Ok(Shape::of(self.shapes.read(bits)?))
    }

    /// A block that needs no other picture. Returns what it leaves for those below it and on its right, and
    /// how far its coefficients reach.
    #[inline(always)]
    pub fn own(
        &self,
        bits: &mut Bits,
        (scale, sizes): (&Scale, &mut Sizes),
        how: Own,
        near: &Near,
        block: &mut Block,
    ) -> Done<([Edge; 2], Reach)> {
        bits.fill();
        let far = self.firsts[usize::from(how.chroma)].read(bits)?;
        let far = self.first(bits, far, scale.q);
        let (from, foreseen) = near.foreseen(how.missing);
        let first = foreseen.wrapping_add(far);
        let side = how.foreseen.then_some(from).flatten();
        let mut reach = 0;
        if how.some {
            let scan = match (how.foreseen, side) {
                _ if !(how.scans || self.woven) => &SCANS_8X8[self.fields()],
                (true, Some(Side::Above)) => &SCANS_OF_OWN[1],
                (true, Some(Side::Left)) => &SCANS_OF_OWN[2],
                (true, None) if !self.woven => &SCANS_OF_OWN[2],
                _ if self.woven => &SCANS_8X8[1],
                _ => &SCANS_OF_OWN[0],
            };
            let runs = if how.chroma { self.others } else { self.own };
            reach = self.coefficients(bits, (runs, sizes), (scan, 1), (&mut *block, 0), |v| v)?;
        }
        // The first line, or the first column, is what it differs by from that of the block above or beside.
        match side {
            Some(Side::Above) => {
                if let Some((edge, q)) = near.above {
                    reach |= 0b111_000;
                    for (i, more) in edge.scaled(q, scale).into_iter().enumerate() {
                        let v = &mut block[(i + 1) * 8];
                        *v = v.wrapping_add(more);
                    }
                }
            }
            Some(Side::Left) => {
                if let Some((edge, q)) = near.left {
                    reach |= 0b000_111;
                    for (v, more) in block[1..8].iter_mut().zip(edge.scaled(q, scale)) {
                        *v = v.wrapping_add(more);
                    }
                }
            }
            None => {}
        }
        let mut edges = [Edge {
            first,
            more: [0; 7],
        }; 2];
        if reach > 0 {
            edges[0].more = std::array::from_fn(|i| block[(i + 1) * 8]);
            edges[1].more = std::array::from_fn(|i| block[i + 1]);
            scale.all(block);
        }
        block[0] = first.wrapping_mul(scale.first);
        Ok((edges, reach))
    }
    /// How far the first coefficient is from the one foreseen (figure 37).
    #[inline(always)]
    fn first(&self, bits: &mut Bits, code: u16, q: u8) -> i16 {
        let finer = match q {
            1 => 2,
            2 => 1,
            _ => 0,
        };
        let v = match code {
            1 => return 0,
            0 => bits.read(8 + finer) as i16,
            code => {
                let v = (code as i16 - 1) << finer;
                v + bits.read(finer) as i16 - ((1 << finer) - 1)
            }
        };
        if bits.flag() {
            -v
        } else {
            v
        }
    }
}
impl Shape {
    /// One of the halves of a block: the first one, or the other.
    fn half(parts: Parts, first: bool) -> u8 {
        match (parts, first) {
            (Parts::Halves, true) => 0b0011,
            (Parts::Halves, false) => 0b1100,
            (_, true) => 0b0101,
            (_, false) => 0b1010,
        }
    }
}

/// How a block is read that needs no other picture.
#[derive(Clone, Copy)]
pub(super) struct Own {
    pub chroma: bool,
    /// It has more coefficients than the first one.
    pub some: bool,
    /// They differ from those of a neighbour.
    pub foreseen: bool,
    /// The picture has others only like it: then the order they come in says where they are foreseen from.
    pub scans: bool,
    /// What stands in for the first coefficient of a neighbour that is not there. (None: the other one
    /// counts.)
    pub missing: Option<i16>,
}
/// The first coefficients of a block, not yet times their step: of its first line, or of its first column.
#[derive(Clone, Copy)]
pub(super) struct Edge {
    pub first: i16,
    pub more: [i16; 7],
}
pub(super) const NO_EDGE: Edge = Edge {
    first: 0,
    more: [0; 7],
};
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Side {
    Above,
    Left,
}
/// The neighbours of a block, those that need no other picture either, each with its scale. Of the one
/// between the two others the first coefficient is enough, as it is with the scale of this block.
pub(super) struct Near<'a> {
    pub above: Option<(&'a Edge, &'a Scale)>,
    pub left: Option<(&'a Edge, &'a Scale)>,
    pub corner: Option<i16>,
    pub scale: Scale,
}
impl Near<'_> {
    /// Where the first coefficient is foreseen from, and what it is then (figures 39 and 40).
    #[inline(always)]
    fn foreseen(&self, missing: Option<i16>) -> (Option<Side>, i16) {
        let first = |near: Option<(&Edge, &Scale)>| {
            near.map(|(edge, scale)| scale.first_for(&self.scale, edge.first))
        };
        let (above, left) = (first(self.above), first(self.left));
        let (above, left, corner) = match (above, left, missing) {
            (above, left, Some(missing)) => (
                above.unwrap_or(missing),
                left.unwrap_or(missing),
                self.corner.unwrap_or(missing),
            ),
            (Some(above), Some(left), None) => (above, left, self.corner.unwrap_or(0)),
            (Some(above), None, None) => return (Some(Side::Above), above),
            (None, Some(left), None) => return (Some(Side::Left), left),
            (None, None, None) => return (None, 0),
        };
        let far = |v: i16| i32::from(corner).abs_diff(i32::from(v));
        match far(above) <= far(left) {
            true => (Some(Side::Left), left),
            false => (Some(Side::Above), above),
        }
    }
}
/// `2^18 / v`, to the nearest.
#[inline(always)]
fn part(v: i16) -> i32 {
    let v = i32::from(v);
    ((1 << 18) + v / 2) / v
}
#[inline(always)]
fn scaled(v: i16, from: i16, to: i16) -> i16 {
    // (What does not fit is lost at the top, which no stream means.)
    let v = (i32::from(v) * i32::from(from)).wrapping_mul(part(to));
    (v.wrapping_add(0x2_0000) >> 18) as i16
}
impl Scale {
    /// A first coefficient of a block with this scale, as it would be with another one (8.1.3.9).
    #[inline(always)]
    pub fn first_for(&self, other: &Self, v: i16) -> i16 {
        match self.first == other.first {
            true => v,
            false => scaled(v, self.first, other.first),
        }
    }
}
impl Edge {
    /// The others of it, likewise.
    #[inline(always)]
    fn scaled(&self, scale: &Scale, other: &Scale) -> [i16; 7] {
        match scale.step == other.step {
            true => self.more,
            false => (self.more).map(|v| scaled(v, scale.step - 1, other.step - 1)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Table 74.
    #[test]
    fn a_part_is_that_of_the_table() {
        for (v, right) in [
            (1, 262_144),
            (3, 87_381),
            (5, 52_429),
            (11, 23_831),
            (22, 11_916),
            (30, 8_738),
            (46, 5_699),
            (57, 4_599),
            (62, 4_228),
            (63, 4_161),
        ] {
            assert_eq!(part(v), right, "{v}");
        }
    }
}
