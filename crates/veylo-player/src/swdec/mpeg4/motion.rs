//! How far macroblocks went, and what is foreseen of that from those around them (7.6.5 of ISO/IEC 14496-2).

use super::super::codes::{Bits, Done};
use super::tables::MOTION;

/// The motion of a macroblock that is not there.
const NONE: [i16; 2] = [i16::MIN; 2];

/// In how many pieces a macroblock went.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Way {
    Whole,
    /// Its blocks.
    Four,
    /// Its fields.
    Fields,
    /// In one, and nothing is told of it here.
    Known([i16; 2]),
}
/// The motions around the macroblock at hand.
#[derive(Default)]
pub(super) struct Motions {
    /// Of the two lower blocks of each in the row above, and one more, which is not there. (Those on the
    /// left are of the same row already.)
    above: Vec<[[i16; 2]; 2]>,
    /// Of the two blocks beside it.
    left: [[i16; 2]; 2],
    column: usize,
}
impl Motions {
    /// Those of a packet that begins in this column: it knows nothing of others.
    pub fn begin(&mut self, columns: usize, column: usize) {
        self.above.clear();
        self.above.resize(columns + 1, [NONE; 2]);
        self.left = [NONE; 2];
        self.column = column;
    }
    /// The motions of the next macroblock: of its blocks, or of its fields. What does not move, or needs no
    /// other picture, has none. `reach`: how far they go.
    #[inline(always)]
    pub fn read(&mut self, bits: &mut Bits, way: Way, reach: u32) -> Done<[[i16; 2]; 4]> {
        let [above, right] = [self.above[self.column], self.above[self.column + 1]];
        let guess = || foreseen(self.left[0], above[0], right[0]);
        let all = match way {
            Way::Known(motion) => [motion; 4],
            Way::Whole => [one(bits, guess(), reach)?; 4],
            Way::Four => {
                let a = one(bits, guess(), reach)?;
                let b = one(bits, foreseen(a, above[1], right[0]), reach)?;
                let c = one(bits, foreseen(self.left[1], a, b), reach)?;
                let d = one(bits, foreseen(c, a, b), reach)?;
                [a, b, c, d]
            }
            Way::Fields => {
                let [across, down] = guess();
                // (Fields have half as many lines.)
                let [upper, lower] = [(); 2].map(|()| one(bits, [across, down / 2], reach));
                let [upper, lower] = [upper?, lower?];
                // For others it went as far as both did on the whole.
                let sum = upper[0] + lower[0];
                self.leave([[sum >> 1 | sum & 1, upper[1] + lower[1]]; 4]);
                return Ok([upper, lower, upper, lower]);
            }
        };
        self.leave(all);
        Ok(all)
    }
    #[inline(always)]
    fn leave(&mut self, [_, b, c, d]: [[i16; 2]; 4]) {
        self.above[self.column] = [c, d];
        self.left = [b, d];
        self.column += 1;
        if self.column + 1 == self.above.len() {
            self.column = 0;
            self.left = [NONE; 2];
        }
    }
}
/// The one in the middle of three. If one of them is not there it did not move; if two are not, they went as
/// the third one did.
#[inline(always)]
fn foreseen(a: [i16; 2], b: [i16; 2], c: [i16; 2]) -> [i16; 2] {
    if a == NONE || b == NONE || c == NONE {
        return with_gaps([a, b, c]);
    }
    std::array::from_fn(|axis| {
        let (a, b, c) = (a[axis], b[axis], c[axis]);
        a.min(b).max(a.max(b).min(c))
    })
}
#[inline(never)]
fn with_gaps(all: [[i16; 2]; 3]) -> [i16; 2] {
    let mut there = all.into_iter().filter(|motion| *motion != NONE);
    match (there.next(), there.next()) {
        (Some(a), Some(b)) => foreseen(a, b, [0; 2]),
        (Some(a), None) => a,
        _ => [0; 2],
    }
}
/// Both numbers of a motion.
#[inline(always)]
fn one(bits: &mut Bits, last: [i16; 2], reach: u32) -> Done<[i16; 2]> {
    Ok([motion(bits, last[0], reach)?, motion(bits, last[1], reach)?])
}
/// A number of a motion, by how far it is from the one foreseen. `reach`: how far it may go.
#[inline(always)]
pub(super) fn motion(bits: &mut Bits, last: i16, reach: u32) -> Done<i16> {
    bits.fill();
    if bits.peek(1) > 0 {
        bits.skip(1);
        return Ok(last);
    }
    let v = match bits.peek(5) {
        0 => {
            bits.skip(5);
            MOTION[1].read(bits)?
        }
        _ => MOTION[0].read(bits)?,
    };
    let less = bits.take(1) > 0;
    let more = reach - 1;
    let v = ((i32::from(v) - 1) << more) + bits.take(more) as i32 + 1;
    let v = i32::from(last) + if less { -v } else { v };
    // (Beyond its reach it comes back at the other end.)
    let half = 32 << more;
    Ok((((v + half) & (2 * half - 1)) - half) as i16)
}
