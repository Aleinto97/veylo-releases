//! What macroblocks are made of: pieces of other pictures, and what their coefficients come to (7.4 to 7.8
//! of ISO/IEC 14496-2).

use super::super::codes::{Bits, Damaged, Done};
use super::super::cosine::Block;
use super::super::halves::{between, Blend};
use super::blocks::{others, own as own_block, Edge, First, Near, Way, NO_EDGE};
use super::header::Kind;
use super::picture::{Maker, Own, Spot};
use super::quarter::quarters;
use super::told::{How, Told};
use super::Kept;

/// What a macroblock leaves for the one below it, or for the one beside it: the edges of two blocks of luma
/// and of both of chroma.
#[derive(Clone, Copy)]
pub(super) struct Kin {
    /// It needed no other picture. (Else there is nothing.)
    pub own: bool,
    pub q: u8,
    pub edges: [Edge; 4],
}
pub(super) const NO_KIN: Kin = Kin {
    own: false,
    q: 1,
    edges: [NO_EDGE; 4],
};
/// What macroblocks are made of.
impl Maker<'_> {
    /// Reads its blocks and makes it.
    #[inline(always)]
    pub fn made(&mut self, bits: &mut Bits, told: &Told, own: &mut Own) -> Done {
        let (plan, column) = (self.plan, self.spot.column);
        let way = Way {
            q: told.q,
            weights: plan.layer.weights.as_ref(),
            upright: plan.picture.upright,
            backward: plan.layer.backward && plan.picture.kind != Kind::Between,
            // (What was not cut off is a little more: they are multiples of up to 46.)
            top: if plan.habits.no_top { 2111 } else { 2047 },
        };
        if told.how == How::Own {
            return self.made_alone(bits, told, way, own);
        }
        if told.these > 0 {
            others(bits, way, told.these, &mut own.blocks)?;
        }
        self.taken(told)?;
        let mut these = told.these;
        while these > 0 {
            let i = these.trailing_zeros() as usize;
            these &= these - 1;
            self.block::<true>(&mut own.blocks[i % 6], i, told.fields);
        }
        // What it leaves for those that need no other picture: nothing.
        if plan.picture.kind != Kind::Between {
            if let Some(above) = own.above.get_mut(column) {
                if above.own {
                    self.corner = above.corner();
                    *above = NO_KIN;
                } else {
                    self.corner = [1024; 3];
                }
            }
            self.left.own = false;
        }
        Ok(())
    }
    #[inline(never)]
    pub fn made_alone(&mut self, bits: &mut Bits, told: &Told, way: Way, own: &mut Own) -> Done {
        let Some(place) = own.above.get_mut(self.spot.column) else {
            return Err(Damaged);
        };
        let above = *place;
        let left = if self.left.own { self.left } else { NO_KIN };
        let mut made = [[NO_EDGE; 2]; 6];
        for i in 0..6 {
            // Those beside it and above it, and the one between them.
            let [one, two, three, four] = &left.edges;
            let (beside, inside) = match i {
                0 => (one, false),
                1 => (&made[0][1], true),
                2 => (two, false),
                3 => (&made[2][1], true),
                4 => (three, false),
                _ => (four, false),
            };
            let [one, two, three, four] = &above.edges;
            let (over, under) = match i {
                0 => (one, false),
                1 => (two, false),
                2 => (&made[0][0], true),
                3 => (&made[1][0], true),
                4 => (three, false),
                _ => (four, false),
            };
            let corner = match i {
                0 => self.corner[0],
                1 => above.edges[0].first,
                2 => left.edges[0].first,
                3 => made[0][0].first,
                4 => self.corner[1],
                _ => self.corner[2],
            };
            let near = Near {
                left: beside,
                above: over,
                corner,
                q: [
                    if inside { told.q } else { left.q },
                    if under { told.q } else { above.q },
                ],
            };
            let how = match (told.firsts, told.alike) {
                (Some(all), _) => First::Told(all[i]),
                (_, false) => First::Own,
                (_, true) => First::Alike,
            };
            let some = told.these >> i & 1 > 0;
            let block = &mut own.blocks[i];
            made[i] = own_block(bits, way, (i, how, some, told.foreseen), near, block)?;
            self.block::<false>(block, i, told.fields);
        }
        self.corner = above.corner();
        *place = Kin {
            own: true,
            q: told.q,
            edges: [made[2][0], made[3][0], made[4][0], made[5][0]],
        };
        self.left = Kin {
            own: true,
            q: told.q,
            edges: [made[1][1], made[3][1], made[4][1], made[5][1]],
        };
        Ok(())
    }
    /// Puts block `i` to its place, or adds it to what is there.
    #[inline(always)]
    pub fn block<const ADD: bool>(&mut self, block: &mut Block, i: usize, fields: bool) {
        let c = i.saturating_sub(3).min(2);
        let (first, stride) = (self.spot.first[c], self.strides[c]);
        let (at, stride) = match (i, fields) {
            (0..4, true) => (i / 2 * stride + i % 2 * 8, stride * 2),
            (0..4, false) => (i / 2 * 8 * stride + i % 2 * 8, stride),
            _ => (0, stride),
        };
        block.make::<ADD>(&mut self.now[c][first + at..], stride);
    }

    /// Writes what a macroblock is taken from to its place (7.6 and 7.8).
    #[inline(always)]
    pub fn taken(&mut self, told: &Told) -> Done {
        let mut blend = match self.plan.picture.down {
            true => Blend::PutDown,
            false => Blend::Put,
        };
        for side in 0..2 {
            if told.sides[side] {
                let from = self.plan.references[side].as_ref().ok_or(Damaged)?;
                self.side(told, from, side, blend);
                blend = Blend::Mean;
            }
        }
        Ok(())
    }
    #[inline(always)]
    pub fn side(&mut self, told: &Told, from: &Kept, side: usize, blend: Blend) {
        let motions = &told.motions[side];
        let quarters = self.plan.layer.quarters;
        match told.how {
            How::Own => {}
            How::Whole => {
                self.luma::<16, 17>((from, None), motions[0], [0; 2], 16, blend);
                let far = self.chroma_of(motions[0], false);
                self.chroma((from, None), far, 8, blend);
            }
            How::Four => {
                let mut sum = [0; 2];
                for (i, motion) in motions.iter().enumerate() {
                    let place = [i % 2 * 8, i / 2 * 8];
                    self.luma::<8, 9>((from, None), *motion, place, 8, blend);
                    for (sum, motion) in sum.iter_mut().zip(motion) {
                        *sum += i32::from(if quarters { motion / 2 } else { *motion });
                    }
                }
                // The mean of all four, to the nearest half; what lies about a quarter from one is one.
                const NEAREST: [u8; 16] = [0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2];
                let far = sum.map(|v| (v >> 4) * 2 + i32::from(NEAREST[v as usize & 15]));
                self.chroma((from, None), far, 8, blend);
            }
            How::Fields => {
                for field in 0..2 {
                    let place = Some((usize::from(told.from[side][field]), field));
                    let motion = motions[field];
                    if quarters {
                        self.luma::<8, 9>((from, place), motion, [0; 2], 8, blend);
                        self.luma::<8, 9>((from, place), motion, [8, 0], 8, blend);
                    } else {
                        self.luma::<16, 17>((from, place), motion, [0; 2], 8, blend);
                    }
                    let far = self.chroma_of(motion, true);
                    self.chroma((from, place), far, 4, blend);
                }
            }
            How::Warped => {
                let down = blend == Blend::PutDown;
                for c in 0..3 {
                    let size = if c == 0 { 16 } else { 8 };
                    let place = [self.spot.column * size, self.spot.row * size];
                    let out = &mut self.now[c][self.spot.first[c]..];
                    let (out, own) = ((out, self.strides[c]), &mut self.beyond[..]);
                    let warp = &self.plan.picture.warp;
                    match c {
                        0 => warp.taken::<16, _>((from, c), place, down, own, out),
                        _ => warp.taken::<8, _>((from, c), place, down, own, out),
                    }
                }
            }
        }
    }
    /// How far a piece of chroma goes, in halves of a sample, for luma that went so far.
    #[inline(always)]
    pub fn chroma_of(&self, motion: [i16; 2], fields: bool) -> [i32; 2] {
        let habits = &self.plan.habits;
        let [across, down] = motion.map(i32::from);
        // (Everything between two samples is half-way.)
        let half = |v: i32| v >> 1 | v & 1;
        if !self.plan.layer.quarters {
            let down = match fields && habits.chroma_down {
                true => down >> 1,
                false => half(down),
            };
            return [half(across), down];
        }
        if fields {
            return [half(across / 2), half(down >> 1)];
        }
        [across, down].map(|v| {
            half(match habits.chroma {
                0 => v / 2,
                1 => half(v),
                _ => (v >> 1) + [0, 0, 1, 1, 0, 0, 0, 1][v as usize & 7],
            })
        })
    }
    /// A piece of luma, `W` samples wide and `high` lines high. `field`: of which field it is taken, and of
    /// which one it is; `place`: where it lies in the macroblock.
    #[inline(always)]
    pub fn luma<const W: usize, const L: usize>(
        &mut self,
        (from, field): (&Kept, Option<(usize, usize)>),
        motion: [i16; 2],
        place: [usize; 2],
        high: usize,
        blend: Blend,
    ) {
        let Spot {
            row, column, first, ..
        } = self.spot;
        let stride = self.strides[0];
        let (y, out, apart) = match field {
            None => (row * 16 + place[1], place[1] * stride, stride),
            Some((_, field)) => (row * 8 + place[1], field * stride, stride * 2),
        };
        let quarter = self.plan.layer.quarters;
        let bits = if quarter { 2 } else { 1 };
        let far = motion.map(|v| i32::from(v) >> bits);
        let part = motion.map(|v| v as u32 & ((1 << bits) - 1));
        let place_ = ((column * 16 + place[0]) as i32 + far[0], y as i32 + far[1]);
        let many = high + usize::from(part[1] > 0);
        let own = &mut self.beyond[..];
        let from = from.of_field::<L>(field.map(|field| field.0), 0, place_, many, own);
        let out = (&mut self.now[0][first[0] + out + place[0]..], apart);
        match quarter {
            true => quarters::<W, L>(from, part, out, blend),
            false => between::<W, L>(from, part.map(|v| v > 0), out, high, blend),
        }
    }
    /// Both pieces of chroma, eight samples wide.
    #[inline(always)]
    pub fn chroma(
        &mut self,
        (from, field): (&Kept, Option<(usize, usize)>),
        far: [i32; 2],
        high: usize,
        blend: Blend,
    ) {
        let Spot {
            row, column, first, ..
        } = self.spot;
        let part = far.map(|v| v & 1 > 0);
        let place = (
            (column * 8) as i32 + (far[0] >> 1),
            (row * high) as i32 + (far[1] >> 1),
        );
        let many = high + usize::from(part[1]);
        for c in 1..3 {
            let stride = self.strides[c];
            let (line, apart) = match field {
                None => (0, stride),
                Some((_, field)) => (field * stride, stride * 2),
            };
            let own = &mut self.beyond[..];
            let from = from.of_field::<9>(field.map(|field| field.0), c, place, many, own);
            let out = (&mut self.now[c][first[c] + line..], apart);
            between::<8, 9>(from, part, out, high, blend);
        }
    }
}
impl Kin {
    /// The first coefficients of the last of its blocks of luma, and of both of chroma.
    pub fn corner(&self) -> [i16; 3] {
        [1, 2, 3].map(|i| self.edges[i].first)
    }
}
