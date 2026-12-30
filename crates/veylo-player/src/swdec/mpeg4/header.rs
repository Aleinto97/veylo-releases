//! What a stream says of its pictures before their macroblocks come (6.2.2 to 6.2.5 of ISO/IEC 14496-2).

use super::super::codes::{Bits, Damaged, Done};
use super::tables::{OWN_WEIGHTS, WEIGHTS, ZIGZAG};
use super::warp::Warp;
use crate::bitstream::{
    color_range_from_flag, color_space_from_matrix, transfer_from_characteristics, ColorSignal,
};
use crate::ChromaLocation;
use veylo_base::log;

/// The first byte of what follows a start code.
pub(super) const LAYERS: std::ops::RangeInclusive<u8> = 0x20..=0x2F;
const WORDS: u8 = 0xB2;
const GROUP: u8 = 0xB3;
const OBJECT: u8 = 0xB5;
pub(super) const PICTURE: u8 = 0xB6;

/// Weights of coefficients, as they lie ([`Block`](super::super::cosine::Block)).
pub(super) type Weights = [u8; 64];

/// What holds for all pictures, until the next one of these comes.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Layer {
    pub size: [usize; 2],
    /// How many parts a second has for the times of pictures.
    pub ticks: u32,
    /// Its pictures may have two fields.
    pub interlaced: bool,
    /// Pictures may be made of another one that moved as a whole: how many of its points are told of, and
    /// how fine it is, as a power of two in halves of a sample.
    pub warped: Option<(usize, u32)>,
    /// The coefficients of blocks that need no other picture, and those of others, have weights.
    pub weights: Option<[Weights; 2]>,
    /// Motions are told in quarters of a sample.
    pub quarters: bool,
    /// Its pictures may come in packets, each of which can be read by itself.
    pub packets: bool,
    /// What a packet says of its macroblocks comes before all coefficients; and these have codes that can be
    /// read backward, from the end of a packet whose middle is lost.
    pub apart: bool,
    pub backward: bool,
    /// No picture waits for others that are shown before it. (`None`: it does not say.)
    pub in_order: Option<bool>,
    /// How wide a sample is, and how high.
    sample: Option<(u32, u32)>,
    /// How many bits each picture has to say how hard it is to decode, or one made from others, or from two,
    /// has more of these.
    efforts: [u32; 3],
    /// Pictures have a name, and say which one they are made from. (It is the last one all the same.)
    pub named: bool,
}
impl Layer {
    /// In macroblocks.
    pub fn blocks(&self) -> [usize; 2] {
        self.size.map(|size| size.div_ceil(16))
    }
}

/// How a picture is made.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    /// Of itself alone.
    Own,
    /// From the one before it.
    After,
    /// From two, one of which is shown after it.
    Between,
    /// From the one before it, some of it as that one moved as a whole.
    Warped,
}
#[derive(Clone, Copy)]
pub(super) struct Picture {
    pub kind: Kind,
    /// When it is shown, in ticks.
    pub time: i64,
    /// (Nothing else is told of it: it is the last one again.)
    pub empty: bool,
    /// Samples between two are rounded down.
    pub down: bool,
    /// From this quantiser on, first coefficients have the same codes as all the others.
    pub alike: u8,
    pub upper_first: bool,
    /// All coefficients come in the order for fields.
    pub upright: bool,
    pub warp: Warp,
    pub q: u8,
    /// How far motions reach, forward and backward.
    pub reach: [u32; 2],
    /// Where its macroblocks begin, in bits.
    pub at: usize,
}

/// What wrote the stream, as far as it says so.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct Writer {
    divx: Option<(u32, u32)>,
    xvid: Option<u32>,
    lavc: Option<u32>,
}
/// What some of them did otherwise than the standard has it, and what their films need to be right.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(super) struct Habits {
    /// Beyond an edge it is the last sample of the picture itself that goes on, not that of its last
    /// macroblock, which may reach farther.
    pub bare: bool,
    /// How the motions of chroma come from those in quarters: 0 as they should
    /// ([`chroma_of`](super::picture)).
    pub chroma: u8,
    /// Those of chroma in fields are rounded down.
    pub chroma_down: bool,
    /// First coefficients are not cut off at the top.
    pub no_top: bool,
    /// The very first way to tell how a whole picture moves.
    pub early: bool,
}
impl Writer {
    pub fn read(&mut self, words: &[u8]) {
        // (Up to the first zero.)
        let words = words.split(|v| *v == 0).next().unwrap_or(&[]);
        let end = words.iter().rposition(|v| *v > b' ');
        let words = &words[..end.map_or(0, |end| end + 1)];
        let number = |from: &[u8]| -> (u32, usize) {
            let long = from
                .iter()
                .take_while(|v| v.is_ascii_digit())
                .count()
                .min(9);
            let v = from[..long]
                .iter()
                .fold(0, |v, digit| v * 10 + u32::from(digit - b'0'));
            (v, long)
        };
        if let Some(rest) = words.strip_prefix(b"DivX") {
            let (version, long) = number(rest);
            let rest = &rest[long..];
            let build = rest.strip_prefix(b"Build").or(rest.strip_prefix(b"b"));
            if let (true, Some(build)) = (long > 0, build) {
                self.divx = Some((version, number(build).0));
            }
        } else if let Some(rest) = words.strip_prefix(b"XviD") {
            let (build, long) = number(rest);
            if long > 0 {
                self.xvid = Some(build);
            }
        } else if let Some(rest) = words.strip_prefix(b"Lavc") {
            let mut parts = rest.split(|v| *v == b'.').map(|part| number(part).0);
            let mut part = || parts.next().unwrap_or(0) & 0xFF;
            self.lavc = Some(part() << 16 | part() << 8 | part());
        } else if words.starts_with(b"FFmpe") {
            // ("FFmpeg0.4.6b4600", or with words between.)
            let digits = words.iter().rev().take_while(|v| v.is_ascii_digit());
            let (build, long) = number(&words[words.len() - digits.count()..]);
            if long > 0 {
                self.lavc = Some(build);
            }
        } else if words == b"ffmpeg" {
            self.lavc = Some(4600);
        }
    }
    pub fn habits(&self) -> Habits {
        let (xvid, lavc) = (self.xvid.unwrap_or(u32::MAX), self.lavc.unwrap_or(u32::MAX));
        // (Some of Xvid's say that they are DivX, for the sake of old players.)
        let divx = self.divx.filter(|_| self.xvid.is_none());
        let version = divx.map_or(u32::MAX, |divx| divx.0);
        Habits {
            bare: xvid <= 12 || lavc < 4670 || version < 500,
            chroma: match divx {
                Some((500..=502, ..1814)) => 1,
                Some((503.., ..1814)) => 2,
                _ => u8::from(xvid <= 1),
            },
            chroma_down: divx.is_some(),
            no_top: xvid <= 32 || lavc <= 4712,
            early: divx == Some((500, 413)),
        }
    }
}

/// What came so far.
#[derive(Clone, Default)]
pub(super) struct Headers {
    pub layer: Option<Layer>,
    pub writer: Writer,
    /// The first pictures of the group need nothing from before it (`Some(true)`), or that is not there any
    /// more (`Some(false)`).
    pub closed: Option<bool>,
    /// Range and colours.
    range: Option<bool>,
    colours: Option<[u8; 3]>,
    /// The second in which the last picture but one, and the last one, were that others are made from; and
    /// when that one is shown.
    seconds: [i64; 2],
    pub last: Option<i64>,
    version: u32,
    /// How large the container says that pictures are.
    size: [usize; 2],
}
impl Headers {
    pub fn new(size: [usize; 2]) -> Self {
        Self {
            size,
            ..Self::default()
        }
    }
    /// Reads what stands behind a start code, if it is one of these.
    pub fn read(&mut self, unit: &[u8]) -> Done {
        let Some((code, rest)) = unit.split_first() else {
            return Ok(());
        };
        let mut bits = Bits::new(rest);
        match *code {
            code if LAYERS.contains(&code) => {
                self.layer = None;
                self.layer = Some(layer(&mut bits, self.version)?);
            }
            WORDS => self.writer.read(rest),
            OBJECT => self.object(&mut bits),
            GROUP => {
                let hours = bits.read(5);
                let minutes = bits.read(6);
                bits.read(1);
                let seconds = bits.read(6);
                self.seconds[1] = i64::from((hours * 60 + minutes) * 60 + seconds);
                self.last = None;
                self.closed = match (bits.flag(), bits.flag()) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    _ => None,
                };
            }
            _ => return Ok(()),
        }
        Ok(())
    }
    fn object(&mut self, bits: &mut Bits) {
        self.version = 1;
        if bits.flag() {
            self.version = bits.read(4);
            bits.read(3);
        }
        let kind = bits.read(4);
        if (kind == 1 || kind == 2) && bits.flag() {
            // (After its format.)
            bits.read(3);
            self.range = Some(bits.flag());
            self.colours = bits.flag().then(|| {
                let [primaries, transfer, matrix] = [0; 3].map(|_| bits.read(8) as u8);
                [primaries, transfer, matrix]
            });
        }
    }
    pub fn signal(&self) -> ColorSignal {
        let of = |i: usize| self.colours.map(|colours| colours[i]);
        ColorSignal {
            color_space: of(2).and_then(color_space_from_matrix),
            transfer: of(1).and_then(transfer_from_characteristics),
            color_range: self.range.map(color_range_from_flag),
            sar: self.layer.and_then(|layer| layer.sample),
            chroma_location: Some(ChromaLocation::Left),
            ..Default::default()
        }
    }
    /// The header of a picture, which is all that stands behind its start code: that has already gone.
    pub fn picture(&mut self, data: &[u8]) -> Done<Picture> {
        let layer = match self.layer {
            Some(layer) => layer,
            None => *self.layer.insert(guess(data, self.size)?),
        };
        let habits = self.writer.habits();
        let mut bits = Bits::new(data);
        let bits = &mut bits;
        let kind = match bits.read(2) {
            0 => Kind::Own,
            1 => Kind::After,
            2 => Kind::Between,
            _ if layer.warped.is_some() => Kind::Warped,
            _ => return Err(Damaged),
        };
        let mut seconds = 0;
        while bits.flag() {
            seconds += 1;
            if seconds > 3600 || bits.lost() {
                return Err(Damaged);
            }
        }
        bits.read(1);
        let part = i64::from(bits.read(width(layer.ticks)));
        bits.read(1);
        let second = match kind {
            Kind::Between => self.seconds[0] + seconds,
            _ => {
                self.seconds = [self.seconds[1], self.seconds[1] + seconds];
                self.seconds[1]
            }
        };
        let ticks = i64::from(layer.ticks);
        let mut time = second * ticks + part;
        if kind != Kind::Between {
            // (Some cameras do not say when a second is over.)
            if self
                .last
                .is_some_and(|last| (1..ticks).contains(&(last - time)))
            {
                self.seconds[1] += 1;
                time += ticks;
            }
            self.last = Some(time);
        }
        let mut picture = Picture {
            kind,
            time,
            empty: !bits.flag(),
            down: false,
            alike: 0,
            upper_first: false,
            upright: false,
            warp: Warp::default(),
            q: 1,
            reach: [1; 2],
            at: 0,
        };
        if picture.empty {
            return Ok(picture);
        }
        if layer.named {
            name(bits, &layer);
        }
        if matches!(kind, Kind::After | Kind::Warped) {
            picture.down = bits.flag();
        }
        let efforts = match kind {
            Kind::Own => 1,
            Kind::Between => 3,
            _ => 2,
        };
        for effort in &layer.efforts[..efforts] {
            for _ in 0..effort / 4 {
                bits.read(4);
            }
        }
        // (With 0 all have codes of their own, with 7 none.)
        picture.alike = [32, 13, 15, 17, 19, 21, 23, 0][bits.read(3) as usize];
        if layer.interlaced {
            picture.upper_first = bits.flag();
            picture.upright = bits.flag();
        }
        if let (Kind::Warped, Some((points, fine))) = (kind, layer.warped) {
            let mut told = [[0; 2]; 3];
            for told in &mut told[..points] {
                *told = trajectory(bits, habits.early)?;
            }
            picture.warp = Warp::new(layer.size, &told[..points], fine, habits.early);
        }
        picture.q = bits.read(5) as u8;
        if kind != Kind::Own {
            picture.reach[0] = bits.read(3);
        }
        if kind == Kind::Between {
            picture.reach[1] = bits.read(3);
        }
        if picture.q == 0 || picture.reach.contains(&0) || bits.lost() {
            return Err(Damaged);
        }
        picture.at = bits.place();
        Ok(picture)
    }
}
/// How many bits the numbers below `many` take, one at least.
pub(super) fn width(many: u32) -> u32 {
    (u32::BITS - many.saturating_sub(1).leading_zeros()).max(1)
}
/// The name of a picture, and of the one it is made from.
pub(super) fn name(bits: &mut Bits, layer: &Layer) {
    let long = (width(layer.ticks) + 3).min(15);
    bits.read(long);
    if bits.flag() {
        bits.read(long);
    }
    bits.read(1);
}
/// How far a point of the picture went, across and down.
pub(super) fn trajectory(bits: &mut Bits, early: bool) -> Done<[i32; 2]> {
    let mut far = [0; 2];
    for (axis, far) in far.iter_mut().enumerate() {
        bits.fill();
        let long = match bits.peek(3) {
            0b000 | 0b001 => {
                bits.skip(2);
                0
            }
            short @ 0b010..=0b110 => {
                bits.skip(3);
                short - 1
            }
            _ => {
                let ones = (!bits.peek(12) << 20).leading_zeros();
                if ones > 11 {
                    return Err(Damaged);
                }
                bits.skip(ones + 1);
                ones + 3
            }
        };
        *far = difference(bits, long);
        if axis == 1 || !early {
            bits.read(1);
        }
    }
    Ok(far)
}
/// A number of so many bits (up to 14), where those below the middle are below zero.
#[inline(always)]
pub(super) fn difference(bits: &mut Bits, long: u32) -> i32 {
    if long == 0 {
        return 0;
    }
    let v = bits.take(long) as i32;
    match v >> (long - 1) {
        0 => v + 1 - (1 << long),
        _ => v,
    }
}

/// What seems to hold for the pictures of a stream that never says so, by the first one, `data`, which
/// needs no other: some cameras, and the first DivX, left it to the container to say how large they are. How
/// many bits its time has is where what follows makes sense.
fn guess(data: &[u8], size: [usize; 2]) -> Done<Layer> {
    let start = Bits::new(data);
    if start.peek(4) != 0b0001 || size.contains(&0) {
        return Err(Damaged);
    }
    let long = (1..=16).find(|long| {
        let mut bits = start;
        bits.skip(4 + long);
        bits.fill();
        // (It is there, first coefficients have their own codes, and there is a quantiser.)
        bits.take(5) == 0b11000 && bits.take(5) > 0
    });
    let ticks = 1 << long.ok_or(Damaged)?;
    log::debug!("MPEG-4: the stream does not say what its pictures are like");
    Ok(Layer {
        size,
        ticks,
        interlaced: false,
        warped: None,
        weights: None,
        quarters: false,
        packets: false,
        apart: false,
        backward: false,
        in_order: None,
        sample: None,
        efforts: [0; 3],
        named: false,
    })
}
fn layer(bits: &mut Bits, version: u32) -> Done<Layer> {
    // (Whether one can begin with each of its pictures, and what kind of object it is.)
    bits.read(1 + 8);
    let mut version = version.max(1);
    if bits.flag() {
        version = bits.read(4);
        bits.read(3);
    }
    let sample = match bits.read(4) {
        1 => Some((1, 1)),
        2 => Some((12, 11)),
        3 => Some((10, 11)),
        4 => Some((16, 11)),
        5 => Some((40, 33)),
        15 => Some((bits.read(8), bits.read(8))),
        _ => None,
    };
    let mut in_order = None;
    if bits.flag() {
        // (There is only one format of chroma.)
        bits.read(2);
        in_order = Some(bits.flag());
        if bits.flag() {
            // (What a decoder has to keep of it.)
            bits.read(32);
            bits.read(32);
            bits.read(15);
        }
    }
    // Only whole pictures: no shapes that others show through.
    if bits.read(2) != 0 {
        return Err(Damaged);
    }
    bits.read(1);
    let ticks = bits.read(16);
    if ticks == 0 {
        return Err(Damaged);
    }
    bits.read(1);
    if bits.flag() {
        bits.read(width(ticks));
    }
    bits.read(1);
    let wide = bits.read(13) as usize;
    bits.read(1);
    let high = bits.read(13) as usize;
    bits.read(1);
    let interlaced = bits.flag();
    // (Nobody has blocks that overlap.)
    bits.read(1);
    let warped = match bits.read(if version == 1 { 1 } else { 2 }) {
        0 => None,
        2 => {
            let points = bits.read(6) as usize;
            let fine = bits.read(2);
            // (It may get brighter, too. Nobody has that.)
            if points > 3 || bits.flag() {
                return Err(Damaged);
            }
            Some((points, fine))
        }
        _ => return Err(Damaged),
    };
    if bits.flag() && (bits.read(4), bits.read(4)) != (5, 8) {
        return Err(Damaged);
    }
    let mut weights = None;
    if bits.flag() {
        let mut all = [OWN_WEIGHTS, WEIGHTS];
        for all in &mut all {
            if bits.flag() {
                *all = own_weights(bits)?;
            }
        }
        weights = Some(all);
    }
    let quarters = version != 1 && bits.flag();
    let efforts = match bits.flag() {
        true => [0; 3],
        false => efforts(bits),
    };
    let packets = !bits.flag();
    let apart = bits.flag();
    let backward = apart && bits.flag();
    let named = version != 1 && bits.flag();
    if named {
        bits.read(3);
    }
    if version != 1 && bits.flag() {
        // Pictures of half the size.
        return Err(Damaged);
    }
    // (More of it may come in another stream. This one is whole. And what it lacks at its end are zeros.)
    Ok(Layer {
        size: [wide, high],
        ticks,
        interlaced,
        warped,
        weights,
        quarters,
        packets,
        apart,
        backward,
        in_order,
        sample: sample.filter(|sample| sample.0 > 0 && sample.1 > 0),
        efforts,
        named,
    })
}
/// What pictures say of how hard they are to decode: how many bits that takes ([`Layer::efforts`]).
fn efforts(bits: &mut Bits) -> [u32; 3] {
    let mut all = [0; 3];
    let method = bits.read(2);
    if method > 1 {
        return all;
    }
    // Which pictures say each of these (eight bits, but for one of four), if any of a group is said.
    let mut group = |bits: &mut Bits, which: &[usize], last: u32| {
        if bits.flag() {
            return;
        }
        for (i, picture) in which.iter().enumerate() {
            if bits.flag() {
                all[*picture] += if i + 1 == which.len() { last } else { 8 };
            }
        }
    };
    group(bits, &[0; 6], 8);
    group(bits, &[0, 1, 1, 0], 8);
    bits.read(1);
    group(bits, &[0; 4], 4);
    group(bits, &[1, 1, 2, 2, 1, 1], 8);
    bits.read(1);
    if method == 1 {
        group(bits, &[0, 1], 8);
    }
    all
}
/// Weights in the usual order; the last one goes on where a zero comes.
fn own_weights(bits: &mut Bits) -> Done<Weights> {
    let mut all = [0; 64];
    let mut last = 0;
    let mut over = false;
    for place in ZIGZAG {
        if !over {
            match bits.read(8) as u8 {
                0 => over = true,
                v => last = v,
            }
        }
        all[usize::from(place & 63)] = last;
    }
    if last == 0 {
        return Err(Damaged);
    }
    Ok(all)
}
