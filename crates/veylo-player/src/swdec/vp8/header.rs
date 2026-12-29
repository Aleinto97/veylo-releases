//! What the beginning of a picture says (sections 9 and 19.2), and what of it goes on for those after it.

use super::super::boolean::Bools;
use super::super::decode_error;
use super::tables::*;
use crate::Result;

/// The odds of what a picture is read by. Those a picture changes stay so, unless it says that they were
/// for itself alone.
#[derive(Clone)]
pub(super) struct Odds {
    pub coefficients: [[[[u8; 11]; 3]; 8]; 4],
    /// Of motions, down and across.
    pub motion: [[u8; 19]; 2],
    /// Of the modes of luma and of chroma, where these are made from the picture itself.
    pub luma: [u8; 4],
    pub chroma: [u8; 3],
}
impl Default for Odds {
    fn default() -> Self {
        Self {
            coefficients: COEFFICIENTS,
            motion: MOTION,
            luma: LUMA,
            chroma: CHROMA,
        }
    }
}
/// Up to four kinds of squares, each with a quantiser and a level of the filter of its own.
#[derive(Clone, Default)]
struct Segments {
    on: bool,
    /// These numbers are what counts, instead of being added to those of the picture.
    alone: bool,
    quantisers: [i32; 4],
    levels: [i32; 4],
}
/// By how much the level of the filter goes up or down, by where a square is from and by how it is made.
#[derive(Clone, Default)]
struct Deltas {
    on: bool,
    from: [i32; 4],
    made: [i32; 4],
}
/// What goes on from one picture to the next.
#[derive(Clone, Default)]
pub(super) struct State {
    odds: Odds,
    segments: Segments,
    deltas: Deltas,
    /// Samples across and down; nothing before the first key picture.
    pub size: [usize; 2],
}

/// The multipliers of a segment: of the first coefficient and of the others, for luma, for its first
/// ones where these are coded by themselves, and for chroma.
pub(super) type Quantisers = [[i16; 2]; 3];
pub(super) const LUMA_OF: usize = 0;
pub(super) const FIRST_OF: usize = 1;
pub(super) const CHROMA_OF: usize = 2;

pub(super) struct Header {
    /// It is made from itself alone.
    pub key: bool,
    pub shown: bool,
    /// Which filter is between samples (of [`BETWEEN`]), and that chroma moves by whole samples alone.
    pub between: u8,
    pub whole: bool,
    /// The filter over the edges is the simple one; and how it goes by sharpness.
    pub simple: bool,
    pub sharpness: u8,
    /// Its level, by the segment of a square, by where it is from, and by how it is made: from a mode of
    /// 4 x 4 or not at all, as it lies, by one motion, or by several. (0: no filter.)
    pub levels: [[[u8; 4]; 4]; 4],
    /// Of each segment.
    pub quantisers: [Quantisers; 4],
    /// Each square says of which segment it is, by these odds; or it is as it was in the last picture.
    pub segments: Option<[u8; 3]>,
    /// The odds that a square has coefficients, if any has none.
    pub some: Option<u8>,
    /// The odds that a square is made from the picture itself, else from the last one, else from the
    /// golden one.
    pub from: [u8; 3],
    /// Which pictures are this one from now on: the last, the golden, and the other one.
    pub renewed: [bool; 3],
    /// Which other picture the golden one and the other one are from now on, if they are not this: 1 for
    /// the last, 2 for each other.
    pub copied: [u8; 2],
    /// Motions from there are the other way round, by where a square is from.
    pub turned: [bool; 4],
    /// How many parts the coefficients are in.
    pub parts: usize,
}

fn signed(bits: &mut Bools, long: u32) -> i32 {
    let v = bits.number(long) as i32;
    if bits.read(128) {
        -v
    } else {
        v
    }
}
/// One that is there or not, which is nothing then.
fn maybe(bits: &mut Bools, long: u32) -> i32 {
    if bits.read(128) {
        signed(bits, long)
    } else {
        0
    }
}

/// Reads the header of a picture. Hands back what the bits of its squares are read from, the odds they
/// go by, and where in the data the parts with the coefficients begin.
pub(super) fn read<'a>(
    data: &'a [u8],
    state: &mut State,
) -> Result<(Header, Bools<'a>, Odds, usize)> {
    let short = || decode_error("VP8: a picture that is cut off");
    let [a, b, c, ..] = *data else {
        return Err(short());
    };
    let tag = u32::from_le_bytes([a, b, c, 0]);
    let (key, version, long) = (tag & 1 == 0, tag >> 1 & 7, (tag >> 5) as usize);
    let mut first = 3;
    if key {
        let Some([0x9d, 0x01, 0x2a, a, b, c, d]) = data.get(3..10) else {
            return Err(decode_error("VP8: no key picture"));
        };
        // (The two upper bits ask for it to be shown larger.)
        let size = [[*a, *b], [*c, *d]].map(|v| usize::from(u16::from_le_bytes(v) & 0x3fff));
        if size.contains(&0) {
            return Err(decode_error("VP8: a picture of nothing"));
        }
        first = 10;
        *state = State {
            size,
            ..State::default()
        };
    } else if state.size == [0; 2] {
        return Err(decode_error("VP8: no key picture before this one"));
    }
    let own = data.get(first..first + long).ok_or_else(short)?;
    let mut bits = Bools::of(own);
    let bits = &mut bits;
    if key {
        // (What the colours are, of which there is only one kind, and that no sample needs to be cut off:
        // then it does no harm.)
        bits.number(2);
    }

    let mut segments = None;
    state.segments.on = bits.read(128);
    if state.segments.on {
        let (map, numbers) = (bits.read(128), bits.read(128));
        if numbers {
            state.segments.alone = bits.read(128);
            state.segments.quantisers = [(); 4].map(|_| maybe(bits, 7));
            state.segments.levels = [(); 4].map(|_| maybe(bits, 6));
        }
        if map {
            segments = Some([(); 3].map(|_| match bits.read(128) {
                true => bits.number(8) as u8,
                false => 255,
            }));
        }
    }
    let simple = bits.read(128);
    let (level, sharpness) = (bits.number(6) as i32, bits.number(3) as u8);
    state.deltas.on = bits.read(128);
    if state.deltas.on && bits.read(128) {
        let deltas = &mut state.deltas;
        for delta in deltas.from.iter_mut().chain(&mut deltas.made) {
            if bits.read(128) {
                *delta = signed(bits, 6);
            }
        }
    }
    let parts = 1 << bits.number(2);
    let base = bits.number(7) as i32;
    let more = [(); 5].map(|_| maybe(bits, 4));

    let (mut renewed, mut copied, mut turned) = ([true; 3], [0; 2], [false; 4]);
    let stays;
    if key {
        stays = bits.read(128);
    } else {
        renewed[1] = bits.read(128);
        renewed[2] = bits.read(128);
        for (copied, renewed) in copied.iter_mut().zip(&renewed[1..]) {
            if !renewed {
                *copied = bits.number(2) as u8;
            }
        }
        turned[2] = bits.read(128);
        turned[3] = bits.read(128);
        stays = bits.read(128);
        renewed[0] = bits.read(128);
    }
    let mut odds = state.odds.clone();
    let all = odds.coefficients.iter_mut().flatten().flatten().flatten();
    for (odds, new) in all.zip(COEFFICIENTS_NEW.iter().flatten().flatten().flatten()) {
        if bits.read(*new) {
            *odds = bits.number(8) as u8;
        }
    }
    let some = bits.read(128).then(|| bits.number(8) as u8);
    let mut from = [0; 3];
    if !key {
        from = from.map(|_| bits.number(8) as u8);
        if bits.read(128) {
            odds.luma = odds.luma.map(|_| bits.number(8) as u8);
        }
        if bits.read(128) {
            odds.chroma = odds.chroma.map(|_| bits.number(8) as u8);
        }
        let all = odds.motion.iter_mut().flatten();
        for (odds, new) in all.zip(MOTION_NEW.iter().flatten()) {
            if bits.read(*new) {
                *odds = (bits.number(7) as u8 * 2).max(1);
            }
        }
    }
    if stays {
        state.odds = odds.clone();
    }
    let header = Header {
        key,
        shown: tag >> 4 & 1 == 1,
        between: u8::from(version > 0),
        whole: version >= 3,
        simple,
        sharpness,
        levels: levels(state, level),
        quantisers: quantisers(state, base, more),
        segments,
        some,
        from,
        renewed,
        copied,
        turned,
        parts,
    };
    Ok((header, *bits, odds, first + long))
}
/// What a segment makes of a number of the picture.
fn of_segment(segments: &Segments, numbers: [i32; 4], own: i32) -> [i32; 4] {
    numbers.map(|v| match (segments.on, segments.alone) {
        (false, _) => own,
        (_, true) => v,
        _ => own + v,
    })
}
/// (Sections 9.3 and 9.4.)
fn levels(state: &State, own: i32) -> [[[u8; 4]; 4]; 4] {
    // (Where the picture has none, no part of it has one, whatever that says.)
    if own == 0 {
        return Default::default();
    }
    let State {
        segments, deltas, ..
    } = state;
    of_segment(segments, segments.levels, own).map(|level| {
        let level = level.clamp(0, 63);
        std::array::from_fn(|from| {
            std::array::from_fn(|made| {
                if !deltas.on {
                    return level as u8;
                }
                // (Of those made from the picture itself only those by 4 x 4 have one.)
                let more = match (from, made) {
                    (0, 1..) => 0,
                    _ => deltas.made[made],
                };
                (level + deltas.from[from] + more).clamp(0, 63) as u8
            })
        })
    })
}
/// (Section 14.1.) `more`: than the picture's number, for the first of luma, the first and the others of
/// its first ones, and both of chroma.
fn quantisers(state: &State, base: i32, more: [i32; 5]) -> [Quantisers; 4] {
    let segments = &state.segments;
    of_segment(segments, segments.quantisers, base).map(|base| {
        let base = base.clamp(0, 127);
        let of = |table: &[i16; 128], more: i32| table[(base + more).clamp(0, 127) as usize];
        [
            [of(&FIRST, more[0]), of(&OTHERS, 0)],
            [
                of(&FIRST, more[1]) * 2,
                (i32::from(of(&OTHERS, more[2])) * 155 / 100).max(8) as i16,
            ],
            [of(&FIRST, more[3]).min(132), of(&OTHERS, more[4])],
        ]
    })
}
