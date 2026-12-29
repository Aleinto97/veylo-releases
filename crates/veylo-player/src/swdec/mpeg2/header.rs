//! What a stream says of its pictures before their slices come (6.2.2 and 6.2.3 of H.262; what MPEG-1 has
//! otherwise is in its clause D.9).

use super::super::codes::{Bits, Damaged, Done};
use super::tables::{OWN_WEIGHTS, PLACES};
use crate::bitstream::{color_space_from_matrix, transfer_from_characteristics, ColorSignal};
use crate::ChromaLocation;

/// The first byte of what follows a start code.
pub(super) const PICTURE: u8 = 0x00;
pub(super) const SLICES: std::ops::RangeInclusive<u8> = 0x01..=0xAF;
const SEQUENCE: u8 = 0xB3;
const EXTENSION: u8 = 0xB5;
pub(super) const GROUP: u8 = 0xB8;

/// Weights of coefficients, as they lie ([`Block`](super::super::cosine::Block)).
pub(super) type Weights = [u8; 64];

/// What holds for all pictures of a sequence.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Sequence {
    pub size: [usize; 2],
    /// It is MPEG-1.
    pub old: bool,
    /// None of its pictures has two fields.
    pub progressive: bool,
    /// How often chroma is halved, across and down.
    pub halved: [u32; 2],
    /// No picture waits for others that are shown before it.
    pub in_order: bool,
    /// The number that says how wide a sample is, or the whole picture.
    shape: u32,
    /// How much of the picture somebody wants to be shown.
    display: Option<[u32; 2]>,
    transfer: u8,
    matrix: u8,
    /// Of luma in blocks that need no other picture and in others, and the same of chroma.
    pub weights: [Weights; 4],
}
impl Sequence {
    /// In macroblocks. (Where there may be fields each of them has whole ones.)
    pub fn blocks(&self) -> [usize; 2] {
        let [wide, high] = self.size;
        let rows = match self.progressive {
            true => high.div_ceil(16),
            false => high.div_ceil(32) * 2,
        };
        [wide.div_ceil(16), rows]
    }
    /// Pictures of one can be made from those of the other.
    pub fn is_like(&self, other: &Self) -> bool {
        (self.blocks(), self.halved) == (other.blocks(), other.halved)
    }
    pub fn signal(&self) -> ColorSignal {
        ColorSignal {
            color_space: color_space_from_matrix(self.matrix),
            transfer: transfer_from_characteristics(self.transfer),
            sar: self.sample(),
            chroma_location: Some(match self.old {
                true => ChromaLocation::Center,
                false => ChromaLocation::Left,
            }),
            ..Default::default()
        }
    }
    /// How wide a sample is, and how high.
    fn sample(&self) -> Option<(u32, u32)> {
        let [wide, high] = self.size.map(|v| v as u32);
        if self.old {
            // (The height of one by its width, in parts of 10,000, of all kinds there are.)
            const HIGH: [u32; 13] = [
                6735, 7031, 7615, 8055, 8437, 8935, 9157, 9815, 10255, 10695, 10950, 11575, 12015,
            ];
            return match self.shape {
                1 => Some((1, 1)),
                shape => {
                    let high = *HIGH.get((shape as usize).checked_sub(2)?)?;
                    Some(least(10_000, high))
                }
            };
        }
        let whole = match self.shape {
            1 => return Some((1, 1)),
            2 => (4, 3),
            3 => (16, 9),
            4 => (221, 100),
            _ => return None,
        };
        // The standard means that of the part that is shown. Few encoders know: what they say of that part
        // counts where the whole picture then is as wide as pictures are.
        if let Some([part_wide, part_high]) = self.display {
            let of_all = least(
                u64::from(whole.0) * u64::from(part_high) * u64::from(wide),
                u64::from(whole.1) * u64::from(part_wide) * u64::from(high),
            );
            if [(4, 3), (16, 9)].contains(&of_all) {
                return Some(least(whole.0 * part_high, whole.1 * part_wide));
            }
        }
        (wide > 0 && high > 0).then(|| least(whole.0 * high, whole.1 * wide))
    }
}
/// The same ratio in the smallest numbers.
fn least<T>(a: T, b: T) -> (T, T)
where
    T: Copy + PartialEq + Default + std::ops::Rem<Output = T> + std::ops::Div<Output = T>,
{
    let (mut one, mut other) = (a, b);
    while other != T::default() {
        (one, other) = (other, one % other);
    }
    if one == T::default() {
        return (a, b);
    }
    (a / one, b / one)
}

/// Which lines of a frame a picture has: all, or those of a field.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Lines {
    All,
    /// The upper one (0) or the lower one (1).
    Field(usize),
}
/// How a picture is made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    /// Of itself alone.
    Own,
    /// From one that is shown before it.
    After,
    /// From two, one of which is shown after it.
    Between,
    /// Of itself, and only one number to a block.
    Rough,
}
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Picture {
    pub kind: Kind,
    pub lines: Lines,
    /// How far motions reach, forward and backward, across and down.
    pub reach: [[u32; 2]; 2],
    /// Motions are told in whole samples, forward and backward.
    pub whole: [bool; 2],
    /// How many bits more than eight the first coefficients have.
    pub finer: u32,
    pub upper_first: bool,
    /// All of it is made of whole frames, and never of fields.
    pub frames: bool,
    /// Macroblocks that need no other picture have motions all the same, should they be lost.
    pub spare_motions: bool,
    /// The numbers of quantisers do not stand for twice themselves.
    pub scaled: bool,
    /// Which codes those blocks have that need no other picture, and in which order coefficients come.
    pub codes: usize,
    pub order: usize,
    /// Something was said of it beyond what MPEG-1 has.
    extended: bool,
}

/// What came so far.
#[derive(Clone, Default)]
pub(super) struct Headers {
    pub sequence: Option<Sequence>,
    pub picture: Option<Picture>,
    /// The first pictures of the group need nothing from before it (`Some(true)`), or that is not there any
    /// more (`Some(false)`).
    pub closed: Option<bool>,
}
impl Headers {
    /// Reads what stands behind a start code, if it is one of these. Says whether it is.
    pub fn read(&mut self, unit: &[u8]) -> Done<bool> {
        let Some((code, rest)) = unit.split_first() else {
            return Ok(false);
        };
        let mut bits = Bits::new(rest);
        match *code {
            SEQUENCE => self.sequence = Some(sequence(&mut bits)?),
            PICTURE => {
                self.picture = None;
                self.picture = Some(picture(&mut bits)?);
            }
            EXTENSION => self.extension(&mut bits)?,
            GROUP => {
                // (After the time of its first picture.)
                bits.read(25);
                let (closed, broken) = (bits.flag(), bits.flag());
                self.closed = match (closed, broken) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    _ => None,
                };
            }
            _ => return Ok(false),
        }
        if bits.overrun() {
            return Err(Damaged);
        }
        Ok(true)
    }
    fn extension(&mut self, bits: &mut Bits) -> Done {
        match (bits.read(4), &mut self.sequence, &mut self.picture) {
            (1, Some(sequence), _) => {
                // (Its profile.)
                bits.read(8);
                sequence.old = false;
                sequence.progressive = bits.flag();
                sequence.halved = match bits.read(2) {
                    1 => [1, 1],
                    2 => [1, 0],
                    3 => [0, 0],
                    _ => return Err(Damaged),
                };
                for size in &mut sequence.size {
                    *size = *size & 4095 | (bits.read(2) as usize) << 12;
                }
                // (Its rate, and what a decoder has to keep of it.)
                bits.read(12 + 1 + 8);
                sequence.in_order = bits.flag();
            }
            (2, Some(sequence), _) => {
                bits.read(3);
                if bits.flag() {
                    bits.read(8);
                    (sequence.transfer, sequence.matrix) = (bits.read(8) as u8, bits.read(8) as u8);
                }
                let wide = bits.read(14);
                bits.read(1);
                let size = [wide, bits.read(14)];
                sequence.display = (!size.contains(&0)).then_some(size);
            }
            (3, Some(sequence), _) => {
                let all = &mut sequence.weights;
                if bits.flag() {
                    all[0] = weights(bits)?;
                    all[2] = all[0];
                }
                if bits.flag() {
                    all[1] = weights(bits)?;
                    all[3] = all[1];
                }
                for weight in &mut all[2..] {
                    if bits.flag() {
                        *weight = weights(bits)?;
                    }
                }
            }
            (8, _, Some(picture)) => {
                for reach in picture.reach.iter_mut().flatten() {
                    *reach = bits.read(4);
                }
                picture.finer = bits.read(2);
                picture.lines = match bits.read(2) {
                    1 => Lines::Field(0),
                    2 => Lines::Field(1),
                    3 => Lines::All,
                    _ => return Err(Damaged),
                };
                picture.upper_first = bits.flag();
                picture.frames = bits.flag();
                picture.spare_motions = bits.flag();
                picture.scaled = bits.flag();
                picture.codes = bits.read(1) as usize;
                picture.order = bits.read(1) as usize;
                picture.whole = [false; 2];
                picture.extended = true;
            }
            // (Others say nothing that matters here.)
            _ => {}
        }
        Ok(())
    }
    /// The picture whose slices come now, if all that belongs before them is there.
    pub fn ready(&self) -> Option<(Sequence, Picture)> {
        let (sequence, picture) = (self.sequence?, self.picture?);
        // (That of a picture of MPEG-2 says more than one of MPEG-1 does.)
        (sequence.old != picture.extended).then_some((sequence, picture))
    }
}
fn sequence(bits: &mut Bits) -> Done<Sequence> {
    let size = [bits.read(12) as usize, bits.read(12) as usize];
    let shape = bits.read(4);
    // (Its rates, and what a decoder has to keep of it.)
    bits.read(4 + 18);
    bits.read(1 + 10 + 1);
    let mut all = [OWN_WEIGHTS, [16; 64], OWN_WEIGHTS, [16; 64]];
    for i in 0..2 {
        if bits.flag() {
            all[i] = weights(bits)?;
            all[i + 2] = all[i];
        }
    }
    Ok(Sequence {
        size,
        old: true,
        progressive: true,
        halved: [1, 1],
        in_order: false,
        shape,
        display: None,
        transfer: 2,
        matrix: 2,
        weights: all,
    })
}
fn weights(bits: &mut Bits) -> Done<Weights> {
    let mut all = [0; 64];
    // (They come in the usual order, whatever that of the coefficients is.)
    for place in PLACES[0] {
        all[usize::from(place & 63)] = bits.read(8) as u8;
    }
    if all.contains(&0) {
        return Err(Damaged);
    }
    Ok(all)
}
fn picture(bits: &mut Bits) -> Done<Picture> {
    // (Its place among those shown: the times of the packets say more.)
    bits.read(10);
    let kind = match bits.read(3) {
        1 => Kind::Own,
        2 => Kind::After,
        3 => Kind::Between,
        4 => Kind::Rough,
        _ => return Err(Damaged),
    };
    bits.read(16);
    let mut picture = Picture {
        kind,
        lines: Lines::All,
        reach: [[0; 2]; 2],
        whole: [false; 2],
        finer: 0,
        upper_first: true,
        frames: true,
        spare_motions: false,
        scaled: false,
        codes: 0,
        order: 0,
        extended: false,
    };
    let sides = match kind {
        Kind::After => 1,
        Kind::Between => 2,
        _ => 0,
    };
    for side in 0..sides {
        picture.whole[side] = bits.flag();
        picture.reach[side] = [bits.read(3); 2];
    }
    Ok(picture)
}
