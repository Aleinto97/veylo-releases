//! MPEG audio decoder: Layers I, II and III (MP3) of MPEG-1 and 2, and of the "2.5" of the lowest
//! rates (ISO/IEC 11172-3, 13818-3).
//!
//! Every frame's own header decides its layer, rate and channels: the containers do not tell Layer
//! II from III reliably, and a joined stream may change. A frame of Layer III may lean on the bytes
//! of the ones before it; after a jump, what needs those that are not there is silent for its time.
//!
//! Output is interleaved f32, as the file has it: a loud one goes past full scale.

// Bands, slots and channels of several arrays are walked side by side, as the standard does it:
// indexing reads best.
#![allow(clippy::needless_range_loop)]

mod layer3;
mod synthesis;
#[rustfmt::skip]
mod tables;
#[cfg(test)]
mod tests;

use crate::AudioFrame;
use synthesis::{Slot, Synthesis};
use veylo_base::log;

/// Why a frame cannot be decoded (logged, then played as silence).
type Res<T> = std::result::Result<T, &'static str>;

const CHANNELS: usize = 2;

/// What the four bytes at the beginning of a frame say.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Header {
    /// 1, 2 or 3.
    pub layer: u8,
    pub sample_rate: u32,
    pub channels: u16,
    /// Bytes, with these four; 0 where the stream leaves it open ("free format").
    pub length: usize,
    /// Sounds of each channel in it.
    pub samples: usize,
    /// Which of the three rates it is: 44.1, 48, 32 kHz, or a half or a quarter of them.
    rate: usize,
    /// 0 for MPEG-1, 1 for the half rates of MPEG-2, 2 for the quarters.
    low: usize,
    kbps: u32,
    checked: bool,
    /// The channels share what they have in common; how, the layers read differently.
    joint: Option<u8>,
}
impl Header {
    pub(crate) fn read(data: &[u8]) -> Option<Self> {
        /// kbit/s of the Layers I, II and III, and of the low rates: Layer I, the other two.
        #[rustfmt::skip]
        const KBPS: [[u16; 15]; 5] = [
            [0, 32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
            [0, 32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
            [0, 32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
            [0, 32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
            [0, 8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
        ];
        let &[a, b, c, d] = data.first_chunk::<4>()?;
        let low = match b >> 3 & 3 {
            3 => 0,
            2 => 1,
            0 => 2,
            _ => return None,
        };
        let layer = 4 - (b >> 1 & 3);
        let (rate, kbps) = (usize::from(c >> 2 & 3), usize::from(c >> 4));
        if a != 0xff || b & 0xe0 != 0xe0 || layer == 4 || rate == 3 || kbps == 15 {
            return None;
        }
        let table = match (low, layer) {
            (0, _) => usize::from(layer) - 1,
            (_, 1) => 3,
            _ => 4,
        };
        let kbps = u32::from(KBPS[table][kbps]);
        let sample_rate = [44_100, 48_000, 32_000][rate] >> low;
        let samples = match (layer, low) {
            (1, _) => 384,
            (3, 1..) => 576,
            _ => 1152,
        };
        // Layer I counts in fours, one of which the padding is.
        let unit = if layer == 1 { 4 } else { 1 };
        let bytes = samples as u32 / 8 * kbps * 1000 / (sample_rate * unit);
        let length = (bytes + u32::from(c >> 1 & 1)) * unit;
        Some(Self {
            layer,
            sample_rate,
            channels: if d >> 6 == 3 { 1 } else { 2 },
            length: if kbps == 0 { 0 } else { length as usize },
            samples,
            rate,
            low,
            kbps,
            checked: b & 1 == 0,
            joint: (d >> 6 == 1).then_some(d >> 4 & 3),
        })
    }
}

/// Reads from the highest bit down. Past the end come zeros; `over` tells.
#[derive(Clone)]
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}
impl Bits<'_> {
    /// The next bits, the first one highest: at least 57 of them are there.
    #[inline(always)]
    fn peek(&self) -> u64 {
        let byte = self.pos >> 3;
        let word = match self.data.get(byte..byte + 8) {
            Some(b) => u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            None => (0..8).fold(0, |word, i| {
                word << 8 | u64::from(self.data.get(byte + i).copied().unwrap_or(0))
            }),
        };
        word << (self.pos & 7)
    }
    /// `n` bits, up to 32.
    #[inline(always)]
    fn get(&mut self, n: u32) -> u32 {
        // (Two shifts: none of them is by 64.)
        let v = (self.peek() >> 1 >> (63 - n)) as u32;
        self.pos += n as usize;
        v
    }
    fn over(&self) -> bool {
        self.pos > self.data.len() * 8
    }
}

#[derive(Default)]
pub struct MpegDecoder {
    /// What the frame before was: another kind of stream starts afresh.
    before: Option<(u8, u32)>,
    layer3: layer3::Memory,
    /// What the frame at hand gives the filter bank.
    slots: [Vec<Slot>; CHANNELS],
    synthesis: [Synthesis; CHANNELS],
    muted: bool,
}
impl MpegDecoder {
    /// The frames of a packet. An error: it does not begin with one.
    pub fn decode(&mut self, data: &[u8], pts: f64) -> Res<Vec<AudioFrame>> {
        self.muted = false;
        let (mut frames, mut rest, mut at) = (Vec::new(), data, pts);
        while !rest.is_empty() {
            let h = match Header::read(rest) {
                Some(h) => h,
                None if frames.is_empty() => return Err("no frame begins here"),
                // (What follows a frame may be anything.)
                None => break,
            };
            let kind = (h.layer, h.sample_rate);
            if self
                .before
                .replace(kind)
                .is_some_and(|before| before != kind)
            {
                self.forget();
            }
            let length = if h.length == 0 {
                rest.len()
            } else {
                h.length.min(rest.len())
            };
            let (frame, after) = rest.split_at(length);
            rest = after;
            let channels = usize::from(h.channels);
            let mut samples = vec![0.; h.samples * channels];
            match self.frame(&h, frame, &mut samples) {
                Ok(heard) => self.muted |= !heard,
                Err(what) => {
                    log::warn!("audio: MPEG frame at {at:.3}s muted: {what}");
                    self.muted = true;
                }
            }
            frames.push(AudioFrame {
                pts_secs: at,
                sample_rate: h.sample_rate,
                channels: h.channels,
                samples,
            });
            at += h.samples as f64 / f64::from(h.sample_rate);
        }
        Ok(frames)
    }

    /// One frame into `samples`. Returns whether there was any sound to be had: a frame that leans
    /// on others which were not seen has none.
    fn frame(&mut self, h: &Header, frame: &[u8], samples: &mut [f32]) -> Res<bool> {
        let mut b = Bits {
            data: frame,
            pos: 32,
        };
        if h.checked {
            b.pos += 16;
        }
        for slots in &mut self.slots {
            slots.clear();
            slots.resize(h.samples / 32, [0.; 32]);
        }
        let done = match h.layer {
            3 => self.layer3.frame(h, &mut b, &mut self.slots),
            2 => layer2(h, &mut b, &mut self.slots),
            _ => layer1(h, &mut b, &mut self.slots),
        };
        // (Also after damage, with whatever there is: the filter bank goes on from it.)
        let channels = usize::from(h.channels);
        for (i, out) in samples.chunks_exact_mut(32 * channels).enumerate() {
            for c in 0..channels {
                self.synthesis[c].slot(&self.slots[c][i], &mut out[c..], channels);
            }
        }
        done
    }

    /// Whether the last packet gave silence in place of its sound.
    pub fn concealed(&self) -> bool {
        self.muted
    }
    fn forget(&mut self) {
        self.synthesis = Default::default();
        self.layer3 = Default::default();
    }
    /// After a jump.
    pub fn reset(&mut self) {
        self.before = None;
        self.forget();
    }
}

// ---------------------------------------------------------------------------
// Layers I and II
// ---------------------------------------------------------------------------

/// From which of the 32 bands on both channels have the same samples, each at its own level.
fn shared_from(h: &Header) -> usize {
    match (h.channels, h.joint) {
        (1, _) => 0,
        (_, Some(from)) => usize::from(from) * 4 + 4,
        _ => 32,
    }
}
/// A band's level: 2 and down from it, three steps to a half. (The 64th is none.)
fn level(b: &mut Bits) -> f32 {
    let step = b.get(6);
    if step == 63 {
        return 0.;
    }
    (2. * (-f64::from(step) / 3.).exp2()) as f32
}
/// One of `levels` steps from below zero to above it, as many of them on both sides.
fn step(v: u32, levels: u32) -> f32 {
    (2. * v as f32 - (levels - 1) as f32) / levels as f32
}

fn layer1(h: &Header, b: &mut Bits, slots: &mut [Vec<Slot>; CHANNELS]) -> Res<bool> {
    let (channels, shared) = (usize::from(h.channels), shared_from(h));
    let apart = |band| if band < shared { channels } else { 1 };
    let mut bits = [[0; CHANNELS]; 32];
    for (band, bits) in bits.iter_mut().enumerate() {
        for bits in &mut bits[..apart(band)] {
            *bits = match b.get(4) {
                0 => 0,
                15 => return Err("a band of a reserved size"),
                n => n + 1,
            };
        }
        if band >= shared {
            bits[1] = bits[0];
        }
    }
    let mut levels = [[0.; CHANNELS]; 32];
    for (bits, levels) in bits.iter().zip(&mut levels) {
        for (bits, l) in bits[..channels].iter().zip(levels) {
            *l = if *bits > 0 { level(b) } else { 0. };
        }
    }
    for i in 0..12 {
        for band in 0..32 {
            for c in 0..apart(band) {
                let n = bits[band][c];
                if n == 0 {
                    continue;
                }
                let v = step(b.get(n), (1 << n) - 1);
                for c in if band < shared { c..c + 1 } else { 0..channels } {
                    slots[c][i][band] = v * levels[band][c];
                }
            }
        }
    }
    if b.over() {
        return Err(silent(slots));
    }
    Ok(true)
}

/// Nothing is left of a frame that ended too early: half of one is a bang.
fn silent(slots: &mut [Vec<Slot>; CHANNELS]) -> &'static str {
    slots.iter_mut().flatten().for_each(|s| *s = [0.; 32]);
    "it ends too early"
}

/// How many steps the samples of a band may have, by what the frame picks for it.
type Choice = &'static [u16];
const FINE: Choice = &[
    0, 3, 7, 15, 31, 63, 127, 255, 511, 1023, 2047, 4095, 8191, 16383, 32767, 65535,
];
const MIDDLE: Choice = &[
    0, 3, 5, 7, 9, 15, 31, 63, 127, 255, 511, 1023, 2047, 4095, 8191, 65535,
];
const COARSE: Choice = &[0, 3, 5, 7, 9, 15, 31, 65535];
const COARSEST: Choice = &[0, 3, 5, 65535];
/// (Of the lowest bitrates; the first eight and the first four of them, too.)
const SPARE: Choice = &[
    0, 3, 5, 9, 15, 31, 63, 127, 255, 511, 1023, 2047, 4095, 8191, 16383, 32767,
];
const LOW: Choice = &[
    0, 3, 5, 7, 9, 15, 31, 63, 127, 255, 511, 1023, 2047, 4095, 8191, 16383,
];
/// The choices of each band that is there at all.
fn choices(h: &Header) -> Vec<Choice> {
    let each = |parts: &[(usize, Choice)]| -> Vec<Choice> {
        let part = |(n, choice): &(usize, Choice)| std::iter::repeat_n(*choice, *n);
        parts.iter().flat_map(part).collect()
    };
    if h.low > 0 {
        return each(&[(4, LOW), (7, &SPARE[..8]), (19, &SPARE[..4])]);
    }
    let kbps = h.kbps / u32::from(h.channels);
    let many = |last| each(&[(3, FINE), (8, MIDDLE), (12, COARSE), (last, COARSEST)]);
    match (kbps, h.rate) {
        (1..=48, 2) => each(&[(2, SPARE), (10, &SPARE[..8])]),
        (1..=48, _) => each(&[(2, SPARE), (6, &SPARE[..8])]),
        // (48 kHz stops at 27 bands, whatever its bitrate.)
        (56..=80, _) | (_, 1) => many(4),
        _ => many(7),
    }
}

fn layer2(h: &Header, b: &mut Bits, slots: &mut [Vec<Slot>; CHANNELS]) -> Res<bool> {
    let choices = choices(h);
    let (channels, shared) = (usize::from(h.channels), shared_from(h));
    let apart = |band| if band < shared { channels } else { 1 };
    let mut steps = [[0; CHANNELS]; 32];
    for (band, choice) in choices.iter().enumerate() {
        for c in 0..apart(band) {
            steps[band][c] = u32::from(choice[b.get(choice.len().ilog2()) as usize]);
        }
        if band >= shared {
            steps[band][1] = steps[band][0];
        }
    }
    let used = |band: usize, c: usize| steps[band][c] > 0;
    // Which of its three parts have a level of their own.
    let mut parts = [[0; CHANNELS]; 32];
    for band in 0..choices.len() {
        for c in (0..channels).filter(|c| used(band, *c)) {
            parts[band][c] = b.get(2);
        }
    }
    let mut levels = [[[0.; 3]; CHANNELS]; 32];
    for band in 0..choices.len() {
        for c in (0..channels).filter(|c| used(band, *c)) {
            let first = level(b);
            levels[band][c] = match parts[band][c] {
                0 => [first, level(b), level(b)],
                1 => [first, first, level(b)],
                2 => [first; 3],
                _ => {
                    let rest = level(b);
                    [first, rest, rest]
                }
            };
        }
    }
    for i in 0..12 {
        for band in 0..choices.len() {
            for c in 0..apart(band) {
                let n = steps[band][c];
                // Three samples in a row; those of few steps share a number.
                let three = match n {
                    0 => continue,
                    3 | 5 | 9 => {
                        let v = b.get([5, 7, 10][n as usize / 4]);
                        [v % n, v / n % n, v / n / n % n]
                    }
                    _ => [(); 3].map(|()| b.get(n.ilog2() + 1)),
                };
                let three = three.map(|v| step(v, n));
                for c in if band < shared { c..c + 1 } else { 0..channels } {
                    for (k, v) in three.iter().enumerate() {
                        slots[c][3 * i + k][band] = v * levels[band][c][i / 4];
                    }
                }
            }
        }
    }
    if b.over() {
        return Err(silent(slots));
    }
    Ok(true)
}
