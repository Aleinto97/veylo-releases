//! What the stream says of macroblocks before their coefficients (6.2.6 and 7.6 of ISO/IEC 14496-2).

use super::super::codes::{Bits, Damaged, Done};
use super::blocks::first;
use super::header::Kind;
use super::motion::{motion, Way as Go};
use super::picture::{Maker, Own};
use super::tables::*;

/// What is noted of a macroblock for the pictures that lie between its own and the one before.
#[derive(Clone, Copy, Default)]
pub(super) struct Moved {
    /// Of its blocks, or of its two fields.
    pub motions: [[i16; 2]; 4],
    pub was: Was,
}
#[derive(Clone, Copy, Default, PartialEq)]
pub(super) enum Was {
    /// It went in one piece, or not at all.
    #[default]
    Whole,
    Four,
    /// Each field by itself, and from which one.
    Fields([u8; 2]),
    /// Nothing was told of it: it is what was there before.
    Same,
}

/// Where a macroblock comes from.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum How {
    /// It needs no other picture.
    Own,
    /// In one piece.
    Whole,
    /// Each of its four blocks by itself.
    Four,
    /// Each of its fields by itself.
    Fields,
    /// From where the picture as a whole went.
    Warped,
}
/// What the stream tells of a macroblock before its coefficients.
#[derive(Clone, Copy)]
pub(super) struct Told {
    pub how: How,
    /// From the picture before it, from the one after it, or from both.
    pub sides: [bool; 2],
    /// Its motions to either side, in halves or in quarters of a sample: of its blocks, or of its fields.
    pub motions: [[[i16; 2]; 4]; 2],
    /// From which fields these are.
    pub from: [[u8; 2]; 2],
    /// A bit for each block that has coefficients, but for the first ones.
    pub these: u32,
    pub q: u8,
    /// First coefficients have the same codes as all the others.
    pub alike: bool,
    /// Those of the first row or column come from its neighbours.
    pub foreseen: bool,
    /// The lines of its luma are apart by fields.
    pub fields: bool,
    /// The differences of first coefficients, where they came before.
    pub firsts: Option<[i16; 6]>,
    /// Something is told of it at all; and a step to another quantiser.
    pub told: bool,
    pub requantised: bool,
}
impl Told {
    /// From the same place in the picture before it.
    pub const SAME: Self = Self {
        how: How::Whole,
        sides: [true, false],
        motions: [[[0; 2]; 4]; 2],
        from: [[0; 2]; 2],
        these: 0,
        q: 1,
        alike: false,
        foreseen: false,
        fields: false,
        firsts: None,
        told: false,
        requantised: false,
    };
    pub fn note(&self) -> Moved {
        Moved {
            motions: self.motions[0],
            was: match self.how {
                How::Four => Was::Four,
                How::Fields => Was::Fields(self.from[0]),
                How::Whole if !self.told => Was::Same,
                _ => Was::Whole,
            },
        }
    }
}

/// Which blocks are something, a bit for each, the lowest one for the first: in the stream it is the other
/// way round.
#[inline(always)]
pub(super) fn pattern(luma: u8, chroma: u8) -> u32 {
    (u32::from(luma << 2 | chroma) << 26).reverse_bits()
}
impl Told {
    /// How its motions are told.
    pub fn way(&self) -> Go {
        match self.how {
            How::Whole if self.told => Go::Whole,
            How::Four => Go::Four,
            How::Fields => Go::Fields,
            // (It is known already, or there is none.)
            _ => Go::Known(self.motions[0][0]),
        }
    }
}

/// What the stream says of macroblocks.
impl Maker<'_> {
    /// A step to another quantiser.
    #[inline(always)]
    pub fn requantise(&mut self, bits: &mut Bits) {
        bits.fill();
        let step = [-1, -2, 1, 2][bits.take(2) as usize];
        self.q = (self.q as i8 + step).clamp(1, 31) as u8;
    }
    /// The first coefficients, where they have codes of their own.
    pub fn firsts(&mut self, bits: &mut Bits, told: &mut Told) -> Done {
        if !told.alike {
            let mut all = [0; 6];
            for (i, one) in all.iter_mut().enumerate() {
                *one = first(bits, i < 4)?;
            }
            told.firsts = Some(all);
        }
        Ok(())
    }
    /// What kind of macroblock comes next in a picture that needs no other one. (`None`: nothing, but to
    /// fill.)
    #[inline(always)]
    pub fn kind_own(&mut self, bits: &mut Bits) -> Done<Option<Told>> {
        bits.fill();
        let kind = KIND[0].read(bits)?;
        Ok((kind < 255).then(|| Told {
            how: How::Own,
            sides: [false; 2],
            told: true,
            these: pattern(0, kind % 4),
            alike: self.q >= self.plan.picture.alike,
            requantised: kind / 4 == 4,
            ..Told::SAME
        }))
    }
    /// The same in one that is made from another. `at`: which one it is.
    #[inline(always)]
    pub fn kind_after(&mut self, bits: &mut Bits, at: usize) -> Done<Option<Told>> {
        let picture = &self.plan.picture;
        bits.fill();
        let warped = picture.kind == Kind::Warped;
        let told = bits.take(1) == 0;
        let kind = match told {
            true => KIND[1].read(bits)?,
            false => 0,
        };
        if kind == 255 {
            return Ok(None);
        }
        let (kind, chroma) = (kind / 4, kind % 4);
        // (In one that moved as a whole, those that nothing is told of went with it.)
        let how = match kind {
            3.. => How::Own,
            2 => How::Four,
            _ if warped && (!told || bits.take(1) > 0) => How::Warped,
            _ => How::Whole,
        };
        let mut motions = [[[0; 2]; 4]; 2];
        if how == How::Warped {
            let place = [at % self.blocks[0], at / self.blocks[0]];
            let quarters = self.plan.layer.quarters;
            motions[0] = [picture.warp.motion(place, quarters, picture.reach[0]); 4];
        }
        Ok(Some(Told {
            how,
            sides: [how != How::Own, false],
            motions,
            told,
            these: pattern(0, chroma),
            alike: self.q >= picture.alike,
            requantised: kind % 3 == 1,
            ..Told::SAME
        }))
    }
    #[inline(always)]
    pub fn told_own(&mut self, bits: &mut Bits) -> Done<Option<(Told, Moved)>> {
        let Some(mut told) = self.kind_own(bits)? else {
            return Ok(None);
        };
        told.foreseen = bits.take(1) > 0;
        told.these |= pattern(PATTERN.read(bits)?, 0);
        if told.requantised {
            self.requantise(bits);
        }
        told.q = self.q;
        told.fields = self.plan.layer.interlaced && bits.read(1) > 0;
        Ok(Some((told, Moved::default())))
    }
    #[inline(always)]
    pub fn told_after(&mut self, bits: &mut Bits, own: &mut Own) -> Done<Option<(Told, Moved)>> {
        let Some(mut told) = self.kind_after(bits, self.spot.at)? else {
            return Ok(None);
        };
        if told.told {
            let alone = told.how == How::Own;
            bits.fill();
            told.foreseen = alone && bits.take(1) > 0;
            let luma = PATTERN.read(bits)?;
            told.these |= pattern(if alone { luma } else { 15 - luma }, 0);
            if told.requantised {
                self.requantise(bits);
            }
            told.q = self.q;
            if self.plan.layer.interlaced {
                bits.fill();
                told.fields = (alone || told.these > 0) && bits.take(1) > 0;
                if told.how == How::Whole && bits.take(1) > 0 {
                    told.how = How::Fields;
                    told.from[0] = [bits.take(1) as u8, bits.take(1) as u8];
                }
            }
        }
        let reach = self.plan.picture.reach[0];
        told.motions[0] = own.motions.read(bits, told.way(), reach)?;
        Ok(Some((told, told.note())))
    }
    /// The same in a picture between two others (6.2.6 and 7.6.9).
    #[inline(always)]
    pub fn told_between(&mut self, bits: &mut Bits) -> Done<(Told, Moved)> {
        let (plan, picture) = (self.plan, &self.plan.picture);
        let note = Moved::default();
        let after = self.after.get(self.spot.column).copied();
        let after = after.unwrap_or_default();
        if after.was == Was::Same || plan.same {
            // Nothing is said of it here either.
            return Ok((Told::SAME, note));
        }
        bits.fill();
        if bits.take(1) > 0 {
            return Ok((self.halfway(after, [0; 2]), note));
        }
        let some = bits.take(1) == 0;
        let kind = (bits.peek(4) << 28).leading_zeros();
        if kind > 3 {
            return Err(Damaged);
        }
        bits.skip(kind + 1);
        let these = if some { bits.take(6) } else { 0 };
        let these = (these << 26).reverse_bits();
        let mut told = Told {
            sides: [kind != 2, kind != 3],
            told: true,
            these,
            ..Told::SAME
        };
        if kind > 0 && these > 0 && bits.take(1) > 0 {
            let step = if bits.take(1) > 0 { 2 } else { -2 };
            self.q = (self.q as i8 + step).clamp(1, 31) as u8;
        }
        told.q = self.q;
        if plan.layer.interlaced {
            told.fields = these > 0 && bits.take(1) > 0;
            if kind > 0 && bits.take(1) > 0 {
                told.how = How::Fields;
                for (from, side) in told.from.iter_mut().zip(told.sides) {
                    if side {
                        *from = [bits.take(1) as u8, bits.take(1) as u8];
                    }
                }
            }
        }
        if kind == 0 {
            // (Its motions are those of the one after it, and a little.)
            let more = [motion(bits, 0, 1)?, motion(bits, 0, 1)?];
            let half = self.halfway(after, more);
            return Ok((
                Told {
                    these,
                    q: told.q,
                    fields: told.fields,
                    ..half
                },
                note,
            ));
        }
        for side in 0..2 {
            if !told.sides[side] {
                continue;
            }
            let (last, reach) = (&mut self.last[side], picture.reach[side]);
            if told.how == How::Fields {
                for (field, last) in last.iter_mut().enumerate() {
                    let across = motion(bits, last[0], reach)?;
                    let down = motion(bits, last[1] / 2, reach)?;
                    *last = [across, down * 2];
                    told.motions[side][field] = [across, down];
                }
            } else {
                let one = [
                    motion(bits, last[0][0], reach)?,
                    motion(bits, last[0][1], reach)?,
                ];
                *last = [one; 2];
                told.motions[side] = [one; 4];
            }
        }
        Ok((told, note))
    }
    /// A macroblock on the way that the one in its place takes, `after` this picture, and `more` than that
    /// (7.6.9.5).
    #[inline(always)]
    pub fn halfway(&self, after: Moved, more: [i16; 2]) -> Told {
        let mut told = Told {
            sides: [true; 2],
            told: true,
            q: self.q,
            ..Told::SAME
        };
        let [frames, fields] = self.plan.apart;
        // Forward so much of the way as this picture is far from the first one, and backward the rest.
        let part = |motion: [i16; 2], [here, whole]: [i32; 2]| {
            let one = |axis: usize| {
                let (motion, more) = (i32::from(motion[axis]), i32::from(more[axis]));
                let forward = motion * here / whole + more;
                let backward = match more {
                    0 => motion * (here - whole) / whole,
                    _ => forward - motion,
                };
                [forward as i16, backward as i16]
            };
            let [across, down] = [one(0), one(1)];
            [[across[0], down[0]], [across[1], down[1]]]
        };
        if let Was::Fields(from) = after.was {
            told.how = How::Fields;
            told.from = [from, [0, 1]];
            for (i, from) in from.into_iter().enumerate() {
                // (One field more, or less, where they do not follow each other as frames do.)
                let turn = i as i32 - i32::from(from);
                let turn = if self.plan.picture.upper_first {
                    turn
                } else {
                    -turn
                };
                let both = part(after.motions[i], fields.map(|v| v + turn));
                (told.motions[0][i], told.motions[1][i]) = (both[0], both[1]);
            }
            return told;
        }
        let whole = after.was == Was::Whole;
        if !whole || self.plan.layer.quarters {
            told.how = How::Four;
        }
        if whole {
            told.motions = part(after.motions[0], frames).map(|motion| [motion; 4]);
        } else {
            for (i, motion) in after.motions.into_iter().enumerate() {
                let both = part(motion, frames);
                (told.motions[0][i], told.motions[1][i]) = (both[0], both[1]);
            }
        }
        told
    }

    pub fn tell_apart(
        &mut self,
        bits: &mut Bits,
        next: usize,
        own: &mut Own,
        told: &mut Vec<Told>,
    ) -> Done {
        let alone = self.plan.picture.kind == Kind::Own;
        let all = self.blocks[0] * self.blocks[1];
        let (marker, long) = match alone {
            true => (0b110_1011_0000_0000_0001, 19),
            false => (0b1_1111_0000_0000_0001, 17),
        };
        loop {
            bits.fill();
            if bits.peek(long) == marker {
                bits.skip(long);
                break;
            }
            if next + told.len() == all || bits.lost() {
                return Err(Damaged);
            }
            let one = match alone {
                true => self.kind_own(bits)?,
                false => self.kind_after(bits, next + told.len())?,
            };
            let Some(mut one) = one else {
                continue;
            };
            if alone {
                if one.requantised {
                    self.requantise(bits);
                }
                one.q = self.q;
                self.firsts(bits, &mut one)?;
            } else {
                one.motions[0] = own
                    .motions
                    .read(bits, one.way(), self.plan.picture.reach[0])?;
            }
            told.push(one);
        }
        for one in told.iter_mut().filter(|one| one.told) {
            bits.fill();
            let own = one.how == How::Own;
            one.foreseen = own && bits.take(1) > 0;
            let luma = PATTERN.read(bits)?;
            one.these |= pattern(if own { luma } else { 15 - luma }, 0);
            if !alone {
                one.alike = self.q >= self.plan.picture.alike;
                if one.requantised {
                    self.requantise(bits);
                }
                one.q = self.q;
                if own {
                    self.firsts(bits, one)?;
                }
            }
            if bits.lost() {
                return Err(Damaged);
            }
        }
        Ok(())
    }
}
