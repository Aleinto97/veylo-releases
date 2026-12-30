//! Film grain that a stream describes instead of coding it (ITU-T H.265, D.3.13; H.264 has the same):
//! noise of the frequencies it names, as strong as it says for each brightness. The standard leaves it
//! to the decoder how close to its formulas it comes; nothing else is made from pictures with grain.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use super::pack::Packed;
use super::reel::Looks;
use crate::bitstream::{sei_payload, BitReader};
use crate::PixelFormat;

/// What a message says of the pictures that follow it.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Grain {
    planes: [Vec<Interval>; 3],
    /// What strengths are divided by, as a power of two.
    down: u32,
    /// The bits of the samples they are meant for, if not those of the film.
    depth: Option<[u32; 2]>,
    /// The brighter a sample, the more of it.
    multiplied: bool,
    /// It is for all pictures that follow, not for the next one alone.
    stays: bool,
}
/// The grain of samples in blocks of one range of brightness.
#[derive(Clone, Debug, PartialEq)]
struct Interval {
    from: u8,
    to: u8,
    strength: i32,
    band: Band,
}
/// The frequencies that are in it, of 16, across and down: none above `high`, and not those below
/// `low` both ways.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Band {
    high: [u8; 2],
    low: [u8; 2],
}

/// What a message about film grain says: `None` if it is none we can follow, and `Some(None)` where
/// there is to be no more grain. `h264`: it is one of H.264, which ends otherwise.
fn told(payload: &[u8], h264: bool) -> Option<Option<Grain>> {
    let mut r = BitReader::new(payload);
    if r.read_flag().ok()? {
        return Some(None);
    }
    // (Another model has never been seen; its grain would be made sample by sample.)
    let model = r.read_bits(2).ok()?;
    let depth = if r.read_flag().ok()? {
        let depth = [8 + r.read_bits(3).ok()?, 8 + r.read_bits(3).ok()?];
        r.skip_bits(1 + 3 * 8).ok()?;
        Some(depth)
    } else {
        None
    };
    let blending = r.read_bits(2).ok()?;
    let down = r.read_bits(4).ok()?;
    if model != 0 || blending > 1 {
        return None;
    }
    let mut there = [false; 3];
    for there in &mut there {
        *there = r.read_flag().ok()?;
    }
    let mut planes: [Vec<Interval>; 3] = Default::default();
    for (_, intervals) in there.iter().zip(&mut planes).filter(|(there, _)| **there) {
        let (many, values) = (r.read_bits(8).ok()? + 1, r.read_bits(3).ok()? + 1);
        for _ in 0..many {
            let (from, to) = (r.read_bits(8).ok()? as u8, r.read_bits(8).ok()? as u8);
            let mut value = [0i32; 8];
            for value in &mut value[..values as usize] {
                *value = r.read_se().ok()?;
            }
            let cut = |v: i32| v.clamp(0, 15) as u8;
            let across = if values > 1 { cut(value[1]) } else { 8 };
            let high = [across, if values > 2 { cut(value[2]) } else { across }];
            intervals.push(Interval {
                from,
                to,
                strength: value[0].clamp(0, 0xffff),
                band: Band {
                    high,
                    low: [cut(value[3]), cut(value[4])],
                },
            });
        }
    }
    // (H.264 says after how many pictures it is said again; 0: it is for one alone.)
    let stays = match h264 {
        true => r.read_ue().ok()? > 0,
        false => r.read_flag().ok()?,
    };
    Some(Some(Grain {
        planes,
        down,
        depth,
        multiplied: blending == 1,
        stays,
    }))
}

/// What holds from here on, by the messages that come with the pictures.
#[derive(Default)]
pub(super) struct GrainNow {
    now: Option<Arc<Grain>>,
    /// It was said since the last picture.
    fresh: bool,
}
impl GrainNow {
    /// `ebsp`: a unit of messages without its header.
    pub fn take_sei(&mut self, ebsp: &[u8], h264: bool) {
        const FILM_GRAIN_CHARACTERISTICS: u32 = 19;
        let payload = sei_payload(ebsp, FILM_GRAIN_CHARACTERISTICS);
        if let Some(grain) = payload.and_then(|payload| told(&payload, h264)) {
            (self.now, self.fresh) = (grain.map(Arc::new), true);
        }
    }
    /// That of the next picture. `begins`: a sequence does with it, to which nothing said before
    /// applies.
    pub fn next(&mut self, begins: bool) -> Option<Arc<Grain>> {
        if begins && !self.fresh {
            self.now = None;
        }
        self.fresh = false;
        let grain = self.now.clone();
        if grain.as_ref().is_some_and(|grain| !grain.stays) {
            self.now = None;
        }
        grain
    }
}

/// Noise of one band, 64 x 64 of it, in parts of 64; without a band its standard deviation is one.
type Noise = [[i16; 64]; 64];
/// Every band that was asked for so far.
static NOISES: Mutex<Option<HashMap<Band, Arc<Noise>>>> = Mutex::new(None);

/// A number without a pattern to it, from another one.
fn scrambled(v: u32) -> u32 {
    let v = (v ^ v >> 16).wrapping_mul(0x045d_9f3b);
    let v = (v ^ v >> 16).wrapping_mul(0x045d_9f3b);
    v ^ v >> 16
}
fn noise(band: Band) -> Arc<Noise> {
    let mut noises = NOISES.lock().unwrap_or_else(PoisonError::into_inner);
    let noises = noises.get_or_insert_default();
    if noises.len() > 64 {
        // (A film has a handful.)
        noises.clear();
    }
    Arc::clone(noises.entry(band).or_insert_with(|| made(band)))
}
/// Normal random numbers for the frequencies of the band, turned back to samples: four times as many
/// frequencies as the model has, for pieces of any place that show no pattern.
fn made(band: Band) -> Arc<Noise> {
    const N: usize = 64;
    let wave: Vec<[f32; N]> = (0..N)
        .map(|k| {
            let size = if k == 0 {
                1.0
            } else {
                std::f32::consts::SQRT_2
            } / (N as f32).sqrt();
            std::array::from_fn(|i| {
                let turn = (k * (2 * i + 1)) as f32 * std::f32::consts::PI / (2 * N) as f32;
                size * turn.cos()
            })
        })
        .collect();
    let [high, low] = [
        band.high.map(|v| (usize::from(v) + 1) * N / 16),
        band.low.map(|v| usize::from(v) * N / 16),
    ];
    let mut seed = 1;
    let mut random = || {
        seed += 1;
        (scrambled(seed) as f32 + 1.0) / (u32::MAX as f32 + 2.0)
    };
    // First down the columns, then across the lines.
    let mut half = vec![[0f32; N]; N];
    for y in 0..N {
        for x in 0..N {
            let (one, two) = (random(), random());
            if x >= high[0] || y >= high[1] || x < low[0] && y < low[1] {
                continue;
            }
            let normal = (-2.0 * one.ln()).sqrt() * (2.0 * std::f32::consts::PI * two).cos();
            for (line, wave) in half.iter_mut().zip(wave[y]) {
                line[x] += normal * wave;
            }
        }
    }
    let mut out = Arc::new([[0i16; N]; N]);
    if let Some(out) = Arc::get_mut(&mut out) {
        for (out, line) in out.iter_mut().zip(&half) {
            for (i, out) in out.iter_mut().enumerate() {
                let v: f32 = line.iter().zip(&wave).map(|(v, wave)| v * wave[i]).sum();
                *out = (v * 64.0).round() as i16;
            }
        }
    }
    out
}

/// A plane of a packed picture.
struct Plane<'a> {
    bytes: &'a mut [u8],
    stride: usize,
    /// From one sample to the next, and which of a pair they are.
    step: usize,
    first: usize,
    wide: usize,
    high: usize,
    /// Two bytes to a sample, with its value times `2^up`.
    deep: bool,
    up: u32,
}
impl Plane<'_> {
    #[inline(always)]
    fn at(&self, x: usize, y: usize) -> usize {
        y * self.stride + (x * self.step + self.first) * if self.deep { 2 } else { 1 }
    }
    #[inline(always)]
    fn get(&self, x: usize, y: usize) -> i32 {
        let at = self.at(x, y);
        match self.deep {
            true => i32::from(u16::from_le_bytes([self.bytes[at], self.bytes[at + 1]]) >> self.up),
            false => i32::from(self.bytes[at]),
        }
    }
    #[inline(always)]
    fn set(&mut self, x: usize, y: usize, v: i32) {
        let at = self.at(x, y);
        match self.deep {
            true => self.bytes[at..at + 2].copy_from_slice(&((v as u16) << self.up).to_le_bytes()),
            false => self.bytes[at] = v as u8,
        }
    }
}

impl Grain {
    /// Puts it on a packed picture. `seed`: another one for every picture.
    pub fn onto(&self, packed: &mut Packed, looks: &Looks, seed: u32) {
        let [_, _, wide, high] = looks.crop;
        let deep = packed.format == PixelFormat::P010;
        for (c, intervals) in self.planes.iter().enumerate() {
            if intervals.is_empty() {
                continue;
            }
            let chroma = usize::from(c > 0);
            let (bytes, stride) = match c {
                0 => (&mut packed.y_plane, packed.y_stride),
                _ => (&mut packed.uv_plane, packed.uv_stride),
            };
            let depth = looks.depth[chroma].min(16);
            let plane = Plane {
                bytes,
                stride: stride as usize,
                step: 1 + chroma,
                first: c.saturating_sub(1),
                wide: if c == 0 { wide } else { wide.div_ceil(2) },
                high: if c == 0 { high } else { high.div_ceil(2) },
                deep,
                up: 16 - depth,
            };
            self.onto_plane(
                intervals,
                plane,
                (depth, chroma),
                scrambled(seed) ^ c as u32,
            );
        }
    }
    fn onto_plane(
        &self,
        intervals: &[Interval],
        mut plane: Plane,
        (depth, chroma): (u32, usize),
        seed: u32,
    ) {
        let noises: Vec<Arc<Noise>> = intervals
            .iter()
            .map(|interval| {
                let mut band = interval.band;
                if chroma == 1 {
                    // (Of half the samples: what was slow is twice as fast.)
                    band.high = band.high.map(|v| (v * 2 + 1).min(15));
                    band.low = band.low.map(|v| (v * 2).min(15));
                }
                noise(band)
            })
            .collect();
        // Strengths are for samples of another depth, maybe.
        let own = self.depth.map_or(depth, |depths| depths[chroma]);
        let (up, down) = (
            depth.saturating_sub(own),
            6 + self.down + own.saturating_sub(depth),
        );
        let half = 1 << (down - 1);
        let top = (1 << depth) - 1;
        let mut stripe = vec![[0i32; 8]; plane.wide];
        for y in (0..plane.high).step_by(8) {
            let lines = (plane.high - y).min(8);
            let mut before = u32::MAX;
            for x in (0..plane.wide).step_by(8) {
                let columns = (plane.wide - x).min(8);
                let block = || (0..lines).flat_map(|j| (0..columns).map(move |i| (i, j)));
                let sum: i32 = block().map(|(i, j)| plane.get(x + i, y + j)).sum();
                let mean = (sum / (lines * columns) as i32) >> (depth - 8);
                stripe[x..x + columns].fill([0; 8]);
                let mut own = 0;
                for (n, (interval, noise)) in intervals.iter().zip(&noises).enumerate() {
                    if !(i32::from(interval.from)..=i32::from(interval.to)).contains(&mean) {
                        continue;
                    }
                    own |= 1 << (n & 31);
                    // Pieces of 16 x 16, each from somewhere else. (Not from the ends, where all
                    // waves are at their highest.)
                    let cell = (x / 16 + y / 16 * 4099) as u32;
                    let place = scrambled(seed.wrapping_add(cell).wrapping_add((n as u32) << 24));
                    let (from_x, from_y) = (place % 11 * 4 + 4, place / 11 % 11 * 4 + 4);
                    let (from_x, from_y) = (from_x as usize + x % 16, from_y as usize + y % 16);
                    for (i, column) in stripe[x..x + columns].iter_mut().enumerate() {
                        for (j, out) in column[..lines].iter_mut().enumerate() {
                            let v = i32::from(noise[from_y + j][from_x + i]);
                            *out += (v * (interval.strength << up) + half) >> down;
                        }
                    }
                }
                // Where two pieces meet they flow into each other.
                if x > 0 && (x % 16 == 0 || own != before) && columns > 1 {
                    for j in 0..lines {
                        let [a, b, c, d] = [x - 2, x - 1, x, x + 1].map(|x| stripe[x][j]);
                        stripe[x - 1][j] = (a + 2 * b + c + 2) >> 2;
                        stripe[x][j] = (b + 2 * c + d + 2) >> 2;
                    }
                }
                before = own;
            }
            for j in 0..lines {
                for (x, column) in stripe.iter().enumerate() {
                    if column[j] == 0 {
                        continue;
                    }
                    let v = plane.get(x, y + j);
                    let more = match self.multiplied {
                        true => v * column[j] / top,
                        false => column[j],
                    };
                    plane.set(x, y + j, (v + more).clamp(0, top));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bitstream::PictureColor;

    /// The bits of a message: one interval of luma from 40 to 200, and one of both chroma planes.
    fn message(stays: &str) -> Vec<u8> {
        let ue = |v: u32| {
            format!(
                "{:0>1$b}",
                v + 1,
                2 * (32 - (v + 1).leading_zeros()) as usize - 1
            )
        };
        let se = |v: i32| {
            ue(if v > 0 {
                2 * v as u32 - 1
            } else {
                (-2 * v) as u32
            })
        };
        let mut bits = String::from("0");
        bits += "00"; // the model of frequencies
        bits += "0"; // the film's own colours
        bits += "00"; // added
        bits += &format!("{:04b}", 5);
        bits += "111";
        for (from, to, strength, high) in [(40, 200, 200, 9), (0, 255, 90, 5), (0, 255, 90, 5)] {
            bits += &format!("{:08b}{:03b}{from:08b}{to:08b}", 0, 2);
            bits += &(se(strength) + &se(high) + &se(high));
        }
        bits += stays;
        while !bits.len().is_multiple_of(8) {
            bits.push('0');
        }
        let byte = |i: usize| u8::from_str_radix(&bits[i * 8..i * 8 + 8], 2).unwrap();
        (0..bits.len() / 8).map(byte).collect()
    }
    fn flat(luma: u16, deep: bool, (wide, high): (usize, usize)) -> (Packed, Looks) {
        let depth = if deep { 10 } else { 8 };
        let plane = |v: u16, many: usize| -> Vec<u8> {
            match deep {
                true => (0..many).flat_map(|_| (v << 6).to_le_bytes()).collect(),
                false => vec![v as u8; many],
            }
        };
        let stride = (wide * if deep { 2 } else { 1 }) as u32;
        let packed = Packed {
            format: if deep {
                PixelFormat::P010
            } else {
                PixelFormat::Nv12
            },
            y_plane: plane(luma, wide * high),
            y_stride: stride,
            uv_plane: plane(1 << (depth - 1), wide * high / 2),
            uv_stride: stride,
        };
        let looks = Looks {
            color: PictureColor::default(),
            crop: [0, 0, wide, high],
            depth: [depth; 2],
            grain: None,
            noise: None,
            levels: None,
        };
        (packed, looks)
    }

    #[test]
    fn a_message_says_what_grain_there_is() {
        let grain = told(&message("1"), false).unwrap().unwrap();
        assert!(grain.stays && grain.down == 5);
        let luma = &grain.planes[0][0];
        assert_eq!((luma.from, luma.to, luma.strength), (40, 200, 200));
        assert_eq!((luma.band.high, luma.band.low), ([9; 2], [0; 2]));
        assert_eq!(grain.planes[2][0].strength, 90);
        // H.264 ends with a number: 0 for this picture alone, 1 for all that follow.
        assert!(!told(&message("1"), true).unwrap().unwrap().stays);
        assert!(told(&message("010"), true).unwrap().unwrap().stays);
        assert_eq!(told(&[0x80], false), Some(None));
        assert_eq!(told(&message("1")[..9], false), None);
        assert_eq!(told(&[0b0010_0000; 8], false), None, "another model");
    }

    #[test]
    fn grain_is_as_strong_as_it_says_where_it_says() {
        let grain = told(&message("1"), false).unwrap().unwrap();
        for deep in [false, true] {
            let up = if deep { 2 } else { 0 };
            let size = (322, 178);
            let (mut packed, looks) = flat(120 << up, deep, size);
            grain.onto(&mut packed, &looks, 7);
            let samples = |bytes: &[u8]| -> Vec<f64> {
                match deep {
                    true => {
                        let pairs = bytes.as_chunks::<2>().0.iter();
                        pairs
                            .map(|v| f64::from(u16::from_le_bytes(*v) >> 6))
                            .collect()
                    }
                    false => bytes.iter().map(|v| f64::from(*v)).collect(),
                }
            };
            let spread = |v: &[f64]| {
                let mean = v.iter().sum::<f64>() / v.len() as f64;
                let around = v.iter().map(|v| (v - mean).powi(2)).sum::<f64>();
                (mean, (around / v.len() as f64).sqrt())
            };
            // 200 / 32, of which ten sixteenths of the frequencies are left, both ways.
            let (mean, wide) = spread(&samples(&packed.y_plane));
            let want = 200.0 / 32.0 * 10.0 / 16.0;
            assert!((mean - f64::from(120 << up)).abs() < 0.3, "{mean}");
            assert!((wide / want - 1.0).abs() < 0.12, "{wide} for {want}");
            let (_, chroma) = spread(&samples(&packed.uv_plane));
            let want = 90.0 / 32.0 * 12.0 / 16.0;
            assert!((chroma / want - 1.0).abs() < 0.15, "{chroma} for {want}");
            // The same picture has the same grain, another one another.
            let (mut again, _) = flat(120 << up, deep, size);
            grain.onto(&mut again, &looks, 7);
            assert_eq!(again, packed);
            let (mut other, _) = flat(120 << up, deep, size);
            grain.onto(&mut other, &looks, 8);
            assert!(other != packed);
            // None where it is darker or brighter than it is for.
            let (mut dark, _) = flat(30 << up, deep, size);
            grain.onto(&mut dark, &looks, 7);
            assert_eq!(dark.y_plane, flat(30 << up, deep, size).0.y_plane);
        }
    }
}
