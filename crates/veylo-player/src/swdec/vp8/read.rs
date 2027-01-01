//! What a picture says of its squares of 16 x 16 samples: how each is made (sections 10, 11, 16 and 17),
//! and its coefficients (section 13).

use super::super::boolean::Bools;
use super::super::kit::widest;
use super::header::{Header, Odds, Quantisers, CHROMA_OF, FIRST_OF, LUMA_OF};
use super::tables::*;

/// How luma or chroma of a square is made from what lies around it: a mean, straight down, straight
/// across, or as far from the left as what is above is from the corner; and luma alone by squares of 4 x 4,
/// each in a way of its own.
pub(super) const MEAN: u8 = 0;
pub(super) const DOWN: u8 = 1;
pub(super) const ACROSS: u8 = 2;
pub(super) const TRUE: u8 = 3;
pub(super) const FOURS: u8 = 4;
/// Or how it is moved, taken from another picture: not at all, by one motion, or by several.
pub(super) const STILL: u8 = 5;
pub(super) const MOVED: u8 = 6;
pub(super) const SPLIT_UP: u8 = 7;

/// How a square of 4 x 4 is made: a mean, as [`TRUE`], down, across, and along six directions.
pub(super) const FOUR_MEAN: u8 = 0;
pub(super) const FOUR_TRUE: u8 = 1;
pub(super) const FOUR_DOWN: u8 = 2;
pub(super) const FOUR_ACROSS: u8 = 3;
pub(super) const DOWN_LEFT: u8 = 4;
pub(super) const DOWN_RIGHT: u8 = 5;
pub(super) const RIGHT_OF_DOWN: u8 = 6;
pub(super) const LEFT_OF_DOWN: u8 = 7;
pub(super) const BELOW_ACROSS: u8 = 8;
pub(super) const ABOVE_ACROSS: u8 = 9;

/// How far something is moved, in quarters of a sample: down, and across.
pub(super) type Far = [i16; 2];

/// A square of 16 x 16.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Square {
    pub luma: u8,
    pub chroma: u8,
    /// 0: made from the picture itself; else from the last one, the golden one or the other one.
    pub from: u8,
    pub segment: u8,
    /// It says that it has no coefficients.
    pub empty: bool,
    /// How each square of 4 x 4 is made, or as good as made, where it is from the picture itself.
    pub fours: [u8; 16],
    /// How far each is moved (not at all where it is made from the picture itself).
    pub far: [Far; 16],
}

/// Reads all of them. `map`: of which segment each is, as far as that is known.
pub(super) fn squares(
    bits: &mut Bools,
    header: &Header,
    odds: &Odds,
    columns: usize,
    map: &mut [u8],
    out: &mut Vec<Square>,
) {
    out.clear();
    let rows = map.len() / columns.max(1);
    for (i, segment) in map.iter_mut().enumerate() {
        let (row, column) = (i / columns, i % columns);
        if let Some([first, low, high]) = header.segments {
            *segment = match bits.read(first) {
                false => bits.read(low) as u8,
                true => 2 + bits.read(high) as u8,
            };
        } else if header.key {
            *segment = 0;
        }
        let mut square = Square {
            segment: *segment & 3,
            empty: header.some.is_some_and(|some| bits.read(some)),
            ..Square::default()
        };
        let above = (row > 0).then(|| &out[i - columns]);
        let left = (column > 0).then(|| &out[i - 1]);
        if header.key {
            key_modes(bits, &mut square, above, left);
        } else if bits.read(header.from[0]) {
            square.from = match bits.read(header.from[1]) {
                false => 1,
                true => 2 + u8::from(bits.read(header.from[2])),
            };
            let corner = (row > 0 && column > 0).then(|| &out[i - columns - 1]);
            // (No motion that others have leads farther out of the picture than one square.)
            let reach = |at: usize, all: usize| {
                let (before, behind) = (at as i32 * 64 + 64, (all - at) as i32 * 64);
                [-before, behind].map(|v| v.clamp(i16::MIN.into(), i16::MAX.into()) as i16)
            };
            let around = Around {
                near: [above, left, corner],
                turned: &header.turned,
                reach: [reach(row, rows), reach(column, columns)],
            };
            motion(bits, odds, &mut square, &around);
        } else {
            modes(bits, odds, &mut square);
        }
        out.push(square);
    }
}
fn chroma_mode(bits: &mut Bools, odds: &[u8; 3]) -> u8 {
    match (bits.read(odds[0]), ()) {
        (false, ()) => MEAN,
        _ if !bits.read(odds[1]) => DOWN,
        _ if !bits.read(odds[2]) => ACROSS,
        _ => TRUE,
    }
}
fn four_mode(bits: &mut Bools, odds: &[u8; 9]) -> u8 {
    if !bits.read(odds[0]) {
        FOUR_MEAN
    } else if !bits.read(odds[1]) {
        FOUR_TRUE
    } else if !bits.read(odds[2]) {
        FOUR_DOWN
    } else if !bits.read(odds[3]) {
        if !bits.read(odds[4]) {
            FOUR_ACROSS
        } else if !bits.read(odds[5]) {
            DOWN_RIGHT
        } else {
            RIGHT_OF_DOWN
        }
    } else if !bits.read(odds[6]) {
        DOWN_LEFT
    } else if !bits.read(odds[7]) {
        LEFT_OF_DOWN
    } else if !bits.read(odds[8]) {
        BELOW_ACROSS
    } else {
        ABOVE_ACROSS
    }
}
/// The mode of 4 x 4 that is most like one of the whole square.
fn alike(mode: u8) -> u8 {
    [FOUR_MEAN, FOUR_DOWN, FOUR_ACROSS, FOUR_TRUE][usize::from(mode & 3)]
}
/// The modes of a square of a key picture (section 11).
fn key_modes(bits: &mut Bools, square: &mut Square, above: Option<&Square>, left: Option<&Square>) {
    let odds = &KEY_LUMA;
    square.luma = match bits.read(odds[0]) {
        false => FOURS,
        true => match bits.read(odds[1]) {
            false => MEAN + u8::from(bits.read(odds[2])),
            true => ACROSS + u8::from(bits.read(odds[3])),
        },
    };
    if square.luma == FOURS {
        for i in 0..16 {
            let above = match i {
                0..4 => above.map_or(FOUR_MEAN, |above| above.fours[i + 12]),
                _ => square.fours[i - 4],
            };
            let left = match i % 4 {
                0 => left.map_or(FOUR_MEAN, |left| left.fours[i + 3]),
                _ => square.fours[i - 1],
            };
            let odds = &KEY_FOURS[usize::from(above)][usize::from(left)];
            square.fours[i] = four_mode(bits, odds);
        }
    } else {
        square.fours = [alike(square.luma); 16];
    }
    square.chroma = chroma_mode(bits, &KEY_CHROMA);
}
/// And of one of another picture that is made from the picture itself (16.1).
fn modes(bits: &mut Bools, odds: &Odds, square: &mut Square) {
    square.luma = match bits.read(odds.luma[0]) {
        false => MEAN,
        true => match bits.read(odds.luma[1]) {
            false => DOWN + u8::from(bits.read(odds.luma[2])),
            true => TRUE + u8::from(bits.read(odds.luma[3])),
        },
    };
    if square.luma == FOURS {
        square.fours = [(); 16].map(|_| four_mode(bits, &FOURS_ODDS));
    }
    square.chroma = chroma_mode(bits, &odds.chroma);
}

/// What the motion of a square goes by.
struct Around<'a> {
    /// The squares above it, to its left, and at the corner between, as far as there are any.
    near: [Option<&'a Square>; 3],
    turned: &'a [bool; 4],
    /// How far a motion of others may lead, up and down, left and right.
    reach: [[i16; 2]; 2],
}
impl Around<'_> {
    /// The motions they have (16.3): the likeliest, or none at all; and the two likeliest that are any;
    /// and how much each way to be moved weighs among them.
    fn motions(&self, from: u8) -> ([Far; 3], [usize; 4]) {
        let (mut far, mut weights, mut last) = ([[0; 2]; 4], [0; 4], 0);
        for (square, weight) in self.near.iter().zip([2, 2, 1]) {
            let Some(square) = square.filter(|square| square.from > 0) else {
                continue;
            };
            let mut own = square.far[15];
            if own == [0; 2] {
                weights[0] += weight;
                continue;
            }
            let turned = |from: u8| self.turned[usize::from(from & 3)];
            if turned(square.from) != turned(from) {
                own = own.map(i16::wrapping_neg);
            }
            if own != far[last] {
                last += 1;
                far[last] = own;
            }
            weights[last] += weight;
        }
        // (Three different ones, or the third like the first.)
        if weights[3] > 0 && far[3] == far[1] {
            weights[1] += 1;
        }
        weights[3] = (self.near.iter().zip([2, 2, 1]))
            .filter(|(square, _)| square.is_some_and(|square| square.luma == SPLIT_UP))
            .map(|(_, weight)| weight)
            .sum();
        if weights[2] > weights[1] {
            weights.swap(1, 2);
            far.swap(1, 2);
        }
        if weights[1] >= weights[0] {
            far[0] = far[1];
        }
        let far = [far[0], far[1], far[2]].map(|[down, across]| {
            let [[up, below], [left, right]] = self.reach;
            [down.clamp(up, below), across.clamp(left, right)]
        });
        (far, weights)
    }
}
/// One part of a motion (17.1).
fn part_of_motion(bits: &mut Bools, odds: &[u8; 19]) -> i16 {
    let (short, bit) = (&odds[2..9], &odds[9..19]);
    let v = if bits.read(odds[0]) {
        let low = (0..3).fold(0, |v, i| v | (bits.bit(bit[i]) as i16) << i);
        let v = (4..10)
            .rev()
            .fold(low, |v, i| v | (bits.bit(bit[i]) as i16) << i);
        // (It is a long one: if no higher bit says so, this one does.)
        if v & !15 == 0 || bits.read(bit[3]) {
            v + 8
        } else {
            v
        }
    } else {
        let high = bits.bit(short[0]);
        let middle = bits.bit(short[1 + 3 * high]);
        let low = bits.bit(short[2 + 3 * high + middle]);
        (high * 4 + middle * 2 + low) as i16
    };
    if v > 0 && bits.read(odds[1]) {
        -v
    } else {
        v
    }
}
fn new_motion(bits: &mut Bools, odds: &Odds, best: Far) -> Far {
    let down = part_of_motion(bits, &odds.motion[0]);
    let across = part_of_motion(bits, &odds.motion[1]);
    [best[0].wrapping_add(down), best[1].wrapping_add(across)]
}
/// How a square is moved that is taken from another picture (16.3 and 16.4).
fn motion(bits: &mut Bools, odds: &Odds, square: &mut Square, around: &Around) {
    let ([best, nearest, near], weights) = around.motions(square.from);
    let likely = |i: usize| NEAR[weights[i].min(5)][i];
    square.luma = MOVED;
    let far = if !bits.read(likely(0)) {
        square.luma = STILL;
        return;
    } else if !bits.read(likely(1)) {
        nearest
    } else if !bits.read(likely(2)) {
        near
    } else if !bits.read(likely(3)) {
        new_motion(bits, odds, best)
    } else {
        square.luma = SPLIT_UP;
        return split(bits, odds, square, around, best);
    };
    square.far = [far; 16];
}
/// Each part by itself: sixteen of them, four, or two one below or beside the other.
fn split(bits: &mut Bools, odds: &Odds, square: &mut Square, around: &Around, best: Far) {
    // How many fours each part has, across and down.
    let [wide, high] = if !bits.read(SPLIT[0]) {
        [1, 1]
    } else if !bits.read(SPLIT[1]) {
        [2, 2]
    } else if !bits.read(SPLIT[2]) {
        [4, 2]
    } else {
        [2, 4]
    };
    let [above, left, _] = around.near;
    let far = &mut square.far;
    for y in (0..4).step_by(high) {
        for x in (0..4).step_by(wide) {
            let at = y * 4 + x;
            // (Beyond the picture nothing moves, nor in what is made from the picture itself.)
            let beside = match x {
                0 => left.map_or([0; 2], |left| left.far[at + 3]),
                _ => far[at - 1],
            };
            let over = match y {
                0 => above.map_or([0; 2], |above| above.far[at + 12]),
                _ => far[at - 4],
            };
            let by = match (beside == over, over == [0; 2], beside == [0; 2]) {
                (true, true, _) => 4,
                (true, ..) => 3,
                (_, true, _) => 2,
                (.., true) => 1,
                _ => 0,
            };
            let likely = &PART[by];
            let own = if !bits.read(likely[0]) {
                beside
            } else if !bits.read(likely[1]) {
                over
            } else if !bits.read(likely[2]) {
                [0; 2]
            } else {
                new_motion(bits, odds, best)
            };
            for line in far[at..].chunks_mut(4).take(high) {
                line[..wide].fill(own);
            }
        }
    }
}

/// The coefficients of a square: 16 blocks of 4 x 4 of luma, four of either chroma, and what the first ones
/// of luma are made of.
#[derive(Default)]
pub(super) struct Coefficients {
    pub all: [[i16; 16]; 25],
    /// How many of each may be something, the first ones first, of those that have any.
    pub many: [u8; 25],
}
/// Which blocks beside a square had some: four of luma, two of either chroma, and the first ones.
pub(super) type Beside = [u8; 9];

/// Where each coefficient lies in its block.
const PLACES: [u8; 16] = [0, 1, 4, 8, 5, 2, 3, 6, 9, 12, 13, 10, 7, 11, 14, 15];
/// The band of each, and of what would come after the last one.
const BANDS: [u8; 17] = [0, 1, 2, 3, 6, 4, 5, 6, 6, 6, 6, 6, 6, 6, 6, 7, 0];

/// Reads those of a square. Says which of its blocks have some, a bit for each. (All of `out` must be
/// nothing.)
#[inline(never)]
pub(super) fn coefficients(
    bits: &mut Bools,
    odds: &[[[[u8; 11]; 3]; 8]; 4],
    square: &Square,
    by: &Quantisers,
    arg4: [&mut Beside; 2],
    out: &mut Coefficients,
) -> u32 {
    widest(
        #[inline(always)]
        || coefficients_made(bits, odds, square, by, arg4, out),
    )
}
#[inline(always)]
fn coefficients_made(
    bits: &mut Bools,
    odds: &[[[[u8; 11]; 3]; 8]; 4],
    square: &Square,
    by: &Quantisers,
    [above, left]: [&mut Beside; 2],
    out: &mut Coefficients,
) -> u32 {
    // (A copy that stays in registers, for as long as this takes: so what reads a block is written out in
    // each of these places.)
    let mut own = *bits;
    let mut some = 0;
    let whole = square.luma != FOURS && square.luma != SPLIT_UP;
    macro_rules! block {
        ($i:expr, $kind:expr, $first:expr, $by:expr, $a:expr, $l:expr) => {{
            let near = usize::from(*$a + *$l);
            let (i, first) = ($i, $first);
            let many = one_block(
                &mut own,
                &odds[$kind],
                near,
                first,
                &by[$by],
                &mut out.all[i],
            );
            let there = many > first;
            (*$a, *$l) = (u8::from(there), u8::from(there));
            out.many[i] = many as u8;
            some |= u32::from(there) << i;
        }};
    }
    let (above_luma, above) = above.split_first_chunk_mut::<4>().expect("nine");
    let (left_luma, left) = left.split_first_chunk_mut::<4>().expect("nine");
    let (kind, first) = if whole { (0, 1) } else { (3, 0) };
    if whole {
        block!(24, 1, 0, FIRST_OF, &mut above[4], &mut left[4]);
    }
    for (y, left) in left_luma.iter_mut().enumerate() {
        for (x, above) in above_luma.iter_mut().enumerate() {
            block!(y * 4 + x, kind, first, LUMA_OF, above, left);
        }
    }
    for i in 0..8 {
        let (plane, y, x) = (i / 4 * 2, i / 2 % 2, i % 2);
        block!(
            16 + i,
            2,
            0,
            CHROMA_OF,
            &mut above[plane + x],
            &mut left[plane + y]
        );
    }
    *bits = own;
    some
}
/// Where a square says that it has none.
pub(super) fn nothing(square: &Square, beside: [&mut Beside; 2]) {
    // (Whether the first ones of luma had some goes on past squares that do not have such.)
    let whole = square.luma != FOURS && square.luma != SPLIT_UP;
    for beside in beside {
        beside[..if whole { 9 } else { 8 }].fill(0);
    }
}
/// The coefficients of a block from place `first` on, each times its quantiser. Says after how many there
/// are no more.
#[inline(always)]
fn one_block(
    bits: &mut Bools,
    odds: &[[[u8; 11]; 3]; 8],
    near: usize,
    first: usize,
    by: &[i16; 2],
    out: &mut [i16; 16],
) -> usize {
    let of = |i: usize, large: usize| &odds[usize::from(BANDS[i & 15])][large];
    let mut likely = of(first, near.min(2));
    if !bits.read(likely[0]) {
        return first;
    }
    let mut i = first;
    loop {
        // (After a zero there is always another one.)
        while !bits.read(likely[1]) {
            i += 1;
            if i == 16 {
                return 16;
            }
            likely = of(i, 0);
        }
        let (v, large) = match bits.read(likely[2]) {
            false => (1, 1),
            true => (larger(bits, likely), 2),
        };
        let v = if bits.read(128) { -v } else { v };
        // (16 bits is what they are kept in.)
        let v = v.wrapping_mul(i32::from(by[usize::from(i > 0)])) as i16;
        out[usize::from(PLACES[i & 15]) & 15] = v;
        i += 1;
        if i == 16 {
            return 16;
        }
        likely = of(i, large);
        if !bits.read(likely[0]) {
            return i;
        }
    }
}
/// One of more than one.
#[inline(always)]
fn larger(bits: &mut Bools, likely: &[u8; 11]) -> i32 {
    if !bits.read(likely[3]) {
        return match bits.read(likely[4]) {
            false => 2,
            true => 3 + bits.bit(likely[5]) as i32,
        };
    }
    let (least, more): (i32, &[u8]) = if !bits.read(likely[6]) {
        match bits.read(likely[7]) {
            false => (5, &[159]),
            true => (7, &[165, 145]),
        }
    } else {
        let high = bits.bit(likely[8]);
        match (high, bits.bit(likely[9 + high])) {
            (0, 0) => (11, &[173, 148, 140]),
            (0, _) => (19, &[176, 155, 140, 135]),
            (_, 0) => (35, &[180, 157, 141, 134, 130]),
            _ => (67, &[254, 254, 243, 230, 196, 177, 153, 140, 133, 130, 129]),
        }
    };
    least
        + more
            .iter()
            .fold(0, |v, odds| v << 1 | bits.bit(*odds) as i32)
}
