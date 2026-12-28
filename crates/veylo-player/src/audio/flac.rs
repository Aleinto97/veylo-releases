//! FLAC decoder (RFC 9639): what the encoder was given, to the last bit.
//!
//! A packet holds one frame, or several one after the other. Every block size, rate and channel
//! arrangement is read, 4 to 32 bits a sample, all predictors and both residual codings. A frame
//! whose checksum is wrong plays as silence: what a damaged one decodes to is loud.
//!
//! Output is interleaved f32 in the order of the stream, which is the WAV order the
//! [`super::mix::Remixer`] assumes for a channel count.

use super::crc::crc16;
use crate::{AudioFrame, PlayerError, Result};

/// Why a frame cannot be decoded (logged, then played as silence).
type Res<T> = std::result::Result<T, &'static str>;

const MAX_ORDER: usize = 32;

/// What a frame may leave to the beginning of the stream (its STREAMINFO block).
#[derive(Clone, Copy, Debug, PartialEq)]
struct StreamInfo {
    rate: u32,
    bits: u32,
}
impl StreamInfo {
    fn read(block: &[u8]) -> Option<Self> {
        let b = block.first_chunk::<34>()?;
        let word = u32::from_be_bytes([b[10], b[11], b[12], b[13]]);
        Some(Self {
            rate: word >> 12,
            bits: (word >> 4 & 31) + 1,
        })
    }
}

// ---------------------------------------------------------------------------
// Bits
// ---------------------------------------------------------------------------

/// Reads from the highest bit down. Past the end come zeros; `over` tells.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}
impl<'a> Bits<'a> {
    /// The next bits, the first one highest: at least [`Bits::SURE`] of them are there.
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
    const SURE: u32 = 57;
    /// `n` bits, up to 32.
    #[inline(always)]
    fn get(&mut self, n: u32) -> u32 {
        // (Two shifts: none of them is by 64.)
        let v = (self.peek() >> 1 >> (63 - n)) as u32;
        self.pos += n as usize;
        v
    }
    /// `n` bits of a number with a sign, up to 33.
    #[inline(always)]
    fn signed(&mut self, n: u32) -> i64 {
        if n == 0 {
            return 0;
        }
        let v = self.peek() as i64 >> (64 - n);
        self.pos += n as usize;
        v
    }
    /// How many zeros there are before the next one, which goes with them.
    fn zeros(&mut self) -> Res<u32> {
        let mut zeros = 0;
        loop {
            let run = self.peek().leading_zeros();
            if run < Self::SURE {
                self.pos += run as usize + 1;
                return Ok(zeros + run);
            }
            zeros += Self::SURE;
            self.pos += Self::SURE as usize;
            if self.over() {
                return Err("it ends within a sample");
            }
        }
    }
    /// Numbers in Rice's code: how often each holds `2^k`, in zeros up to a one, and the rest.
    fn rice<S: Sample>(&mut self, out: &mut [S], k: u32) -> Res<()> {
        let unfold = |v: u64| S::of((v >> 1) as i64 ^ -((v & 1) as i64));
        // What comes next, of which so many bits are there. (After them come zeros, so that what
        // seems to end is looked at again.)
        let (mut next, mut there) = (self.peek(), Self::SURE);
        for s in out {
            let mut length = next.leading_zeros() + 1 + k;
            if length > there {
                self.pos += (Self::SURE - there) as usize;
                (next, there) = (self.peek(), Self::SURE);
                length = next.leading_zeros() + 1 + k;
                if length > there {
                    let high = u64::from(self.zeros()?);
                    *s = unfold(high << k | u64::from(self.get(k)));
                    next = self.peek();
                    continue;
                }
            }
            // (The one goes along with the rest, and stands for `2^k` too many.)
            let high = u64::from(length - 1 - k).wrapping_sub(1) << k;
            *s = unfold(high.wrapping_add(next >> (64 - length)));
            next <<= length;
            there -= length;
        }
        self.pos += (Self::SURE - there) as usize;
        Ok(())
    }
    fn over(&self) -> bool {
        self.pos > self.data.len() * 8
    }
}

/// The checksum of a header (x^8 + x^2 + x + 1).
fn crc8(data: &[u8]) -> u8 {
    let bit = |c: u8, _| (c << 1) ^ ((c >> 7) * 7);
    data.iter().fold(0, |c, b| (0..8).fold(c ^ b, bit))
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stereo {
    /// Every channel as it is.
    Apart,
    /// The left one, and how much more it is than the right one.
    LeftSide,
    SideRight,
    /// What both have in common, and how much more the left one is.
    MidSide,
}
#[derive(Clone, Copy, Debug)]
struct Header {
    /// Samples of each channel.
    block: usize,
    rate: u32,
    channels: usize,
    stereo: Stereo,
    bits: u32,
}

fn header(b: &mut Bits, info: StreamInfo) -> Res<Header> {
    if b.get(15) != 0x7ffc {
        return Err("no frame begins here");
    }
    let _blocks_vary = b.get(1);
    let (block, rate, layout, depth) = (b.get(4), b.get(4), b.get(4), b.get(3));
    if b.get(1) != 0 {
        return Err("a reserved bit is set");
    }
    // Which sample or frame it is, in as many bytes as its first one says.
    let first = b.get(8) as u8;
    let more = match first.leading_ones() {
        0 => 0,
        n @ 2..=7 => n - 1,
        _ => return Err("its number is damaged"),
    };
    for _ in 0..more {
        if b.get(8) >> 6 != 2 {
            return Err("its number is damaged");
        }
    }
    let block = match block {
        1 => 192,
        n @ 2..=5 => 144 << n,
        6 => b.get(8) + 1,
        7 => b.get(16) + 1,
        n @ 8..=15 => 1 << n,
        _ => return Err("a reserved block size"),
    };
    let rate = match rate {
        0 => info.rate,
        n @ 1..=11 => [
            88_200, 176_400, 192_000, 8_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 96_000,
        ][n as usize - 1],
        12 => b.get(8) * 1000,
        13 => b.get(16),
        14 => b.get(16) * 10,
        _ => return Err("a rate that is none"),
    };
    let (channels, stereo) = match layout {
        n @ 0..=7 => (n as usize + 1, Stereo::Apart),
        8 => (2, Stereo::LeftSide),
        9 => (2, Stereo::SideRight),
        10 => (2, Stereo::MidSide),
        _ => return Err("a reserved arrangement of channels"),
    };
    let bits = match depth {
        0 => info.bits,
        1 => 8,
        2 => 12,
        4 => 16,
        5 => 20,
        6 => 24,
        7 => 32,
        _ => return Err("a reserved sample size"),
    };
    let end = b.pos / 8;
    let check = b.get(8);
    if b.over() || u32::from(crc8(&b.data[..end])) != check {
        return Err("the checksum of its header is wrong");
    }
    if rate == 0 {
        return Err("a rate that is none");
    }
    Ok(Header {
        block: block as usize,
        rate,
        channels,
        stereo,
        bits,
    })
}

/// A sample while it is worked on: 32 bits do for nearly every stream; the difference of two
/// channels of 31 or 32 bits needs more.
trait Sample: Copy {
    fn of(v: i64) -> Self;
    fn wide(self) -> i64;
}
impl Sample for i32 {
    #[inline(always)]
    fn of(v: i64) -> Self {
        v as i32
    }
    #[inline(always)]
    fn wide(self) -> i64 {
        i64::from(self)
    }
}
impl Sample for i64 {
    #[inline(always)]
    fn of(v: i64) -> Self {
        v
    }
    #[inline(always)]
    fn wide(self) -> i64 {
        self
    }
}

/// One channel of a frame, `bits` a sample.
fn channel<S: Sample>(b: &mut Bits, out: &mut [S], bits: u32) -> Res<()> {
    if b.get(1) != 0 {
        return Err("a channel begins with a set bit");
    }
    let kind = b.get(6);
    // Low bits that are zero in every sample are left out.
    let wasted = if b.get(1) != 0 { b.zeros()? + 1 } else { 0 };
    let bits = bits
        .checked_sub(wasted)
        .filter(|left| *left > 0)
        .ok_or("more bits are left out than there are")?;
    match kind {
        0 => {
            let same = S::of(b.signed(bits));
            out.fill(same);
        }
        1 => {
            for s in out.iter_mut() {
                *s = S::of(b.signed(bits));
            }
        }
        8..=12 => {
            let order = kind as usize - 8;
            warm_up(b, out, order, bits)?;
            residual(b, out, order)?;
            fixed(out, order);
        }
        32..=63 => {
            let order = kind as usize - 31;
            warm_up(b, out, order, bits)?;
            let precision = b.get(4) + 1;
            if precision == 16 {
                return Err("a predictor of reserved precision");
            }
            let shift = b.signed(5);
            if shift < 0 {
                return Err("a predictor that is shifted the wrong way");
            }
            let mut weights = [0i32; MAX_ORDER];
            // (The last sample's weight comes first: turned around, they lie as the samples do.)
            for w in weights[..order].iter_mut().rev() {
                *w = b.signed(precision) as i32;
            }
            residual(b, out, order)?;
            predict(out, &weights[..order], shift as u32);
        }
        _ => return Err("a channel of a reserved kind"),
    }
    if b.over() {
        return Err("it ends too early");
    }
    if wasted > 0 {
        for s in out.iter_mut() {
            *s = S::of(s.wide() << wasted);
        }
    }
    Ok(())
}
fn warm_up<S: Sample>(b: &mut Bits, out: &mut [S], order: usize, bits: u32) -> Res<()> {
    let first = out
        .get_mut(..order)
        .ok_or("a predictor longer than its block")?;
    for s in first {
        *s = S::of(b.signed(bits));
    }
    Ok(())
}
/// How far each sample is from what was predicted, in stretches of a Rice code each.
fn residual<S: Sample>(b: &mut Bits, out: &mut [S], order: usize) -> Res<()> {
    let width = match b.get(2) {
        0 => 4,
        1 => 5,
        _ => return Err("a residual of a reserved kind"),
    };
    let parts = b.get(4);
    let each = out.len() >> parts;
    if each << parts != out.len() || each < order {
        return Err("stretches that do not fit the block");
    }
    let mut from = order;
    for part in 1..=1usize << parts {
        let stretch = &mut out[from..part * each];
        from = part * each;
        let k = b.get(width);
        if k == (1 << width) - 1 {
            let bits = b.get(5);
            for s in stretch {
                *s = S::of(b.signed(bits));
            }
        } else {
            b.rice(stretch, k)?;
        }
        if b.over() {
            return Err("it ends too early");
        }
    }
    Ok(())
}
/// The predictors everybody knows: a straight line through the last samples, a parabola and so on.
fn fixed<S: Sample>(out: &mut [S], order: usize) {
    // (Sums of damaged samples may be too large for any number: they wrap.)
    let mut run = |f: fn(&[S]) -> i64| {
        for i in order..out.len() {
            let from = f(&out[i - order..i]);
            out[i] = S::of(out[i].wide().wrapping_add(from));
        }
    };
    match order {
        1 => run(|s| s[0].wide()),
        2 => run(|s| 2 * s[1].wide() - s[0].wide()),
        3 => run(|s| 3 * (s[2].wide() - s[1].wide()) + s[0].wide()),
        4 => run(|s| 4 * (s[3].wide() + s[1].wide()) - 6 * s[2].wide() - s[0].wide()),
        _ => {}
    }
}
fn predict<S: Sample>(out: &mut [S], weights: &[i32], shift: u32) {
    /// (A number of weights known beforehand: the compiler unrolls the sum.)
    fn run<S: Sample, const N: usize>(out: &mut [S], weights: &[i32], shift: u32) {
        let Some(weights) = weights.first_chunk::<N>() else {
            return;
        };
        let sum = |from: &[S], weights: &[i32]| {
            let each = from.iter().zip(weights);
            each.fold(0i64, |sum, (s, w)| {
                sum.wrapping_add(s.wide().wrapping_mul(i64::from(*w)))
            })
        };
        let mut i = N;
        // Two at a time: what the second one needs of the first is added when that is there.
        while i + 1 < out.len() {
            let Some(part) = out[i - N..].first_chunk_mut::<N>() else {
                return;
            };
            let (one, two) = (
                sum(&part[..], &weights[..]),
                sum(&part[1..], &weights[..N - 1]),
            );
            let first = out[i].wide().wrapping_add(one >> shift);
            out[i] = S::of(first);
            let two = two.wrapping_add(out[i].wide().wrapping_mul(i64::from(weights[N - 1])));
            out[i + 1] = S::of(out[i + 1].wide().wrapping_add(two >> shift));
            i += 2;
        }
        if i < out.len() {
            let last = sum(&out[i - N..i], &weights[..]);
            out[i] = S::of(out[i].wide().wrapping_add(last >> shift));
        }
    }
    macro_rules! by_order {
        ($($n:literal)*) => {
            match weights.len() {
                $($n => run::<S, $n>(out, weights, shift),)*
                _ => {}
            }
        };
    }
    by_order!(1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32);
}
/// Left and right out of what the encoder made of them.
fn part<S: Sample>(stereo: Stereo, a: &mut [S], b: &mut [S]) {
    let both = a.iter_mut().zip(b);
    match stereo {
        Stereo::Apart => {}
        Stereo::LeftSide => both.for_each(|(l, s)| *s = S::of(l.wide() - s.wide())),
        Stereo::SideRight => both.for_each(|(s, r)| *s = S::of(s.wide() + r.wide())),
        Stereo::MidSide => both.for_each(|(m, s)| {
            // The mean lost its lowest bit, which the difference still has.
            let (sum, apart) = (m.wide() << 1 | s.wide() & 1, s.wide());
            (*m, *s) = (S::of((sum + apart) >> 1), S::of((sum - apart) >> 1));
        }),
    }
}

/// The frame at the beginning of `data`: interleaved sound, and how many bytes it took.
fn frame<S: Sample>(
    data: &[u8],
    b: &mut Bits,
    h: &Header,
    work: &mut Vec<S>,
) -> Res<(Vec<f32>, usize)> {
    work.clear();
    work.resize(h.block * h.channels, S::of(0));
    for (i, out) in work.chunks_exact_mut(h.block).enumerate() {
        let apart = matches!(
            (h.stereo, i),
            (Stereo::LeftSide | Stereo::MidSide, 1) | (Stereo::SideRight, 0)
        );
        channel(b, out, h.bits + u32::from(apart))?;
    }
    let end = b.pos.div_ceil(8);
    let check = data.get(end..end + 2).ok_or("it ends too early")?;
    if crc16(0, &data[..end]) != u16::from_be_bytes([check[0], check[1]]) {
        return Err("its checksum is wrong");
    }
    if h.stereo != Stereo::Apart {
        let (one, two) = work.split_at_mut(h.block);
        part(h.stereo, one, two);
    }
    // (Only a stream that lies has a sample louder than its bits allow.)
    let scale = 1. / (1i64 << (h.bits - 1)) as f32;
    let level = |s: S| (s.wide() as f32 * scale).clamp(-1., 1.);
    let mut samples = vec![0f32; h.block * h.channels];
    for (c, from) in work.chunks_exact(h.block).enumerate() {
        let to = samples[c..].iter_mut().step_by(h.channels);
        to.zip(from).for_each(|(to, s)| *to = level(*s));
    }
    Ok((samples, end + 2))
}

pub struct FlacDecoder {
    info: StreamInfo,
    work: Vec<i32>,
    /// For what does not fit 32 bits.
    wide: Vec<i64>,
    muted: bool,
}
impl FlacDecoder {
    /// `extra`: the STREAMINFO block, without which it is no FLAC stream.
    pub fn new(extra: &[u8]) -> Result<Self> {
        let info = StreamInfo::read(extra)
            .ok_or_else(|| PlayerError::Audio("FLAC without its STREAMINFO block".into()))?;
        Ok(Self {
            info,
            work: Vec::new(),
            wide: Vec::new(),
            muted: false,
        })
    }
    /// The frames of a packet. An error: not one of them could be read.
    pub fn decode(&mut self, data: &[u8], pts: f64) -> Res<Vec<AudioFrame>> {
        self.muted = false;
        let (mut frames, mut rest, mut at) = (Vec::new(), data, pts);
        while !rest.is_empty() {
            let mut b = Bits { data: rest, pos: 0 };
            let h = match header(&mut b, self.info) {
                Ok(h) => h,
                // (What follows a frame may be the padding of its container.)
                Err(what) if frames.is_empty() => return Err(what),
                Err(_) => break,
            };
            let read = if h.bits >= 31 && h.stereo != Stereo::Apart {
                frame(rest, &mut b, &h, &mut self.wide)
            } else {
                frame(rest, &mut b, &h, &mut self.work)
            };
            let samples = match read {
                Ok((samples, used)) => {
                    rest = &rest[used..];
                    samples
                }
                Err(what) => {
                    log::warn!("audio: FLAC frame at {at:.3}s muted: {what}");
                    self.muted = true;
                    rest = &[];
                    vec![0.; h.block * h.channels]
                }
            };
            frames.push(AudioFrame {
                pts_secs: at,
                sample_rate: h.rate,
                channels: h.channels as u16,
                samples,
            });
            at += h.block as f64 / f64::from(h.rate);
        }
        Ok(frames)
    }
    /// The last packet gave silence in place of its sound.
    pub fn concealed(&self) -> bool {
        self.muted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bits, the way an encoder writes them.
    #[derive(Default)]
    struct Out {
        bytes: Vec<u8>,
        bits: usize,
    }
    impl Out {
        fn put(&mut self, v: i64, n: u32) {
            for i in (0..n).rev() {
                if self.bits.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                *self.bytes.last_mut().unwrap() |= ((v >> i & 1) as u8) << (7 - self.bits % 8);
                self.bits += 1;
            }
        }
        fn rice(&mut self, v: i64, k: u32) {
            let folded = v << 1 ^ v >> 63;
            (0..folded >> k).for_each(|_| self.put(0, 1));
            self.put(1, 1);
            self.put(folded, k);
        }
    }

    /// How a channel is written.
    #[derive(Clone, Copy, Debug)]
    enum Kind {
        Same,
        Plain,
        /// The order, and what is left out at the bottom.
        Fixed(usize, u32),
        /// Weights of so many bits, the shift, and into how many stretches: `2^n`.
        Weighed(&'static [i32], u32, u32, u32),
    }
    fn write(out: &mut Out, kind: Kind, samples: &[i64], bits: u32) {
        let (code, wasted) = match kind {
            Kind::Same => (0, 0),
            Kind::Plain => (1, 0),
            Kind::Fixed(order, wasted) => (8 + order, wasted),
            Kind::Weighed(weights, ..) => (31 + weights.len(), 0),
        };
        out.put(code as i64, 7);
        out.put(i64::from(wasted > 0), 1);
        if wasted > 0 {
            out.put(1, wasted);
        }
        let (bits, s) = (bits - wasted, samples.iter().map(|s| s >> wasted));
        let s: Vec<i64> = s.collect();
        let (weights, parts): (Vec<i64>, _) = match kind {
            Kind::Same => return out.put(s[0], bits),
            Kind::Plain => return s.iter().for_each(|s| out.put(*s, bits)),
            Kind::Fixed(order, _) => (
                [&[][..], &[1], &[2, -1], &[3, -3, 1], &[4, -6, 4, -1]][order].to_vec(),
                0,
            ),
            Kind::Weighed(w, _, _, parts) => (w.iter().map(|w| i64::from(*w)).collect(), parts),
        };
        let order = weights.len();
        s[..order].iter().for_each(|s| out.put(*s, bits));
        let mut shift = 0;
        if let Kind::Weighed(_, precision, by, _) = kind {
            out.put(i64::from(precision) - 1, 4);
            out.put(i64::from(by), 5);
            weights.iter().for_each(|w| out.put(*w, precision));
            shift = by;
        }
        let left: Vec<i64> = (order..s.len())
            .map(|i| {
                let sum: i64 = weights
                    .iter()
                    .enumerate()
                    .map(|(n, w)| w * s[i - 1 - n])
                    .sum();
                s[i] - (sum >> shift)
            })
            .collect();
        // Every other stretch as plain numbers, the rest in the code that suits it.
        let wide = left.iter().any(|v| v.abs() > 1 << 14);
        out.put(i64::from(wide), 2);
        out.put(i64::from(parts), 4);
        let each = s.len() >> parts;
        for part in 0..1 << parts {
            let stretch = &left[(part * each).saturating_sub(order)..(part + 1) * each - order];
            let most = stretch.iter().map(|v| v.unsigned_abs()).max().unwrap_or(0);
            let n = 65 - most.leading_zeros();
            let width = 4 + u32::from(wide);
            if part % 2 == 1 && n < 32 {
                out.put(-1, width);
                out.put(i64::from(n), 5);
                stretch.iter().for_each(|v| out.put(*v, n));
            } else {
                let k = n.saturating_sub(4).min((1 << width) - 2);
                out.put(i64::from(k), width);
                stretch.iter().for_each(|v| out.rice(*v, k));
            }
        }
    }
    /// A frame of `channels`, told in the header or left to the beginning of the stream.
    fn encode(channels: &[Vec<i64>], kind: Kind, stereo: Stereo, bits: u32, told: bool) -> Vec<u8> {
        let mut out = Out::default();
        out.put(0x7ffc << 1, 16);
        out.put(7, 4);
        out.put(if told { 13 } else { 0 }, 4);
        let layout = match stereo {
            Stereo::Apart => channels.len() as i64 - 1,
            Stereo::LeftSide => 8,
            Stereo::SideRight => 9,
            Stereo::MidSide => 10,
        };
        out.put(layout, 4);
        let depth = [8, 12, 0, 16, 20, 24, 32].iter().position(|b| *b == bits);
        out.put(depth.filter(|_| told).map_or(0, |i| i as i64 + 1), 3);
        // (The number of a frame far into a long film.)
        out.put(0, 1);
        out.put(0xf0_90_80_80, 32);
        out.put(channels[0].len() as i64 - 1, 16);
        if told {
            out.put(44_100, 16);
        }
        out.put(i64::from(crc8(&out.bytes)), 8);
        for (i, own) in channels.iter().enumerate() {
            let side = || channels[0].iter().zip(&channels[1]).map(|(l, r)| l - r);
            let mid = || {
                channels[0]
                    .iter()
                    .zip(&channels[1])
                    .map(|(l, r)| (l + r) >> 1)
            };
            let (samples, more) = match (stereo, i) {
                (Stereo::LeftSide | Stereo::MidSide, 1) | (Stereo::SideRight, 0) => {
                    (side().collect(), 1)
                }
                (Stereo::MidSide, 0) => (mid().collect(), 0),
                _ => (own.clone(), 0),
            };
            write(&mut out, kind, &samples, bits + more);
        }
        out.put(0, (8 - out.bits as u32 % 8) % 8);
        let check = crc16(0, &out.bytes);
        out.put(i64::from(check), 16);
        out.bytes
    }
    fn info(rate: u32, bits: u32) -> Vec<u8> {
        let mut block = vec![0; 34];
        block[10..14].copy_from_slice(&(rate << 12 | 1 << 9 | (bits - 1) << 4).to_be_bytes());
        block
    }
    /// A wave that swings through all the levels there are, on top of a little noise.
    fn wave(bits: u32, turns: f64, n: usize) -> Vec<i64> {
        let top = (1i64 << (bits - 1)) - 1;
        let mut noise = 1u32;
        let mut one = |i: usize| {
            noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let at = (i as f64 / n as f64 * turns * std::f64::consts::TAU).sin();
            ((at * top as f64) as i64 + i64::from(noise >> 30)).clamp(-top - 1, top)
        };
        (0..n).map(&mut one).collect()
    }
    fn played(channels: &[Vec<i64>], bits: u32) -> Vec<f32> {
        let full = (1i64 << (bits - 1)) as f64;
        let one = |i| channels.iter().map(move |c| (c[i] as f64 / full) as f32);
        (0..channels[0].len()).flat_map(one).collect()
    }

    #[test]
    fn the_checksum_of_a_header_is_the_one_of_the_standard() {
        assert_eq!(crc8(b"123456789"), 0xf4);
    }

    #[test]
    fn every_kind_of_frame_comes_out_as_it_went_in() {
        const LONG: &[i32] = &[
            900, 300, -200, 100, -90, 80, -70, 60, -50, 40, -30, 20, -10, 9, -8, 7, -6, 5, -4, 3,
            -2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, -30,
        ];
        let kinds = [
            Kind::Plain,
            Kind::Fixed(0, 0),
            Kind::Fixed(1, 0),
            Kind::Fixed(2, 0),
            Kind::Fixed(3, 0),
            Kind::Fixed(4, 0),
            Kind::Weighed(&[1], 2, 0, 3),
            Kind::Weighed(&[8190, -4096], 15, 12, 4),
            Kind::Weighed(LONG, 11, 10, 2),
        ];
        for bits in [4, 8, 12, 16, 20, 24, 29, 31, 32] {
            let mut dec = FlacDecoder::new(&info(48_000, bits)).unwrap();
            let channels = [wave(bits, 3., 800), wave(bits, 7.3, 800)];
            for kind in kinds {
                for stereo in [
                    Stereo::Apart,
                    Stereo::LeftSide,
                    Stereo::SideRight,
                    Stereo::MidSide,
                ] {
                    let told = [8, 16, 24, 32].contains(&bits);
                    let data = encode(&channels, kind, stereo, bits, told);
                    let what = format!("{bits} bits, {kind:?}, {stereo:?}");
                    let frames = dec
                        .decode(&data, 2.5)
                        .unwrap_or_else(|e| panic!("{what}: {e}"));
                    assert!(!dec.concealed() && frames.len() == 1, "{what}");
                    let f = &frames[0];
                    let rate = if told { 44_100 } else { 48_000 };
                    let format = (f.pts_secs, f.sample_rate, f.channels);
                    assert_eq!(format, (2.5, rate, 2), "{what}");
                    assert!(f.samples == played(&channels, bits), "{what}");
                }
            }
        }
    }

    #[test]
    fn silence_and_low_bits_that_are_all_zero_take_no_room() {
        let mut dec = FlacDecoder::new(&info(48_000, 24)).unwrap();
        let quiet = vec![vec![-7; 4096]; 8];
        let data = encode(&quiet, Kind::Same, Stereo::Apart, 24, true);
        assert!(data.len() < 60);
        let frames = dec.decode(&data, 0.).unwrap();
        assert_eq!(frames[0].channels, 8);
        assert!(frames[0].samples == played(&quiet, 24));

        // 16 bits in a stream of 24.
        let wide: Vec<_> = wave(16, 2., 600).iter().map(|s| s << 8).collect();
        let data = encode(
            std::slice::from_ref(&wide),
            Kind::Fixed(2, 8),
            Stereo::Apart,
            24,
            true,
        );
        let frames = dec.decode(&data, 0.).unwrap();
        assert!(frames[0].samples == played(&[wide], 24));
    }

    #[test]
    fn a_packet_may_hold_several_frames() {
        let mut dec = FlacDecoder::new(&info(48_000, 16)).unwrap();
        let (one, two) = ([wave(16, 1., 480)], [wave(16, 5., 960)]);
        let mut data = encode(&one, Kind::Fixed(2, 0), Stereo::Apart, 16, false);
        data.extend(encode(&two, Kind::Plain, Stereo::Apart, 16, false));
        // (And what is there to fill the packet.)
        data.extend([0; 40]);
        let frames = dec.decode(&data, 1.).unwrap();
        let times: Vec<_> = frames.iter().map(|f| f.pts_secs).collect();
        assert_eq!(times, [1., 1.01]);
        assert!(frames[0].samples == played(&one, 16) && frames[1].samples == played(&two, 16));
    }

    #[test]
    fn a_damaged_frame_is_silent_and_keeps_its_time() {
        let mut dec = FlacDecoder::new(&info(48_000, 16)).unwrap();
        let sound = [wave(16, 3., 960), wave(16, 4., 960)];
        let whole = encode(&sound, Kind::Fixed(2, 0), Stereo::MidSide, 16, true);
        let mut bad = whole.clone();
        bad[whole.len() / 2] ^= 4;
        for data in [&bad[..], &whole[..whole.len() - 1], &whole[..40]] {
            let frames = dec.decode(data, 0.).unwrap();
            assert!(dec.concealed());
            assert_eq!(frames[0].samples, vec![0.; 1920]);
        }
        // Its header: nobody knows how long it was.
        bad = whole.clone();
        bad[7] ^= 1;
        assert!(dec.decode(&bad, 0.).is_err());
        assert!(dec.decode(b"no such thing", 0.).is_err());
        assert_eq!(dec.decode(&whole, 0.).unwrap().len(), 1);
        assert!(!dec.concealed());
    }

    /// The checksums keep most damage out: here they are put right again.
    #[test]
    fn whatever_a_frame_says_it_only_costs_its_sound() {
        for (bits, kind, stereo) in [
            (
                16,
                Kind::Weighed(&[8190, -4096], 15, 12, 4),
                Stereo::MidSide,
            ),
            (32, Kind::Fixed(4, 0), Stereo::LeftSide),
        ] {
            let sound = [wave(bits, 3., 256), wave(bits, 4., 256)];
            let whole = encode(&sound, kind, stereo, bits, true);
            let mut dec = FlacDecoder::new(&info(48_000, bits)).unwrap();
            crate::robust::hammer("flac", &whole, |mut data| {
                if let Some(head) = data.first_chunk_mut::<13>() {
                    head[12] = crc8(&head[..12]);
                }
                if let Some(end) = data.len().checked_sub(2) {
                    let check = crc16(0, &data[..end]);
                    data[end..].copy_from_slice(&check.to_be_bytes());
                }
                let frames = dec.decode(&data, 0.).unwrap_or_default();
                let fine = |f: &AudioFrame| f.samples.iter().all(|s| s.abs() <= 1.);
                assert!(frames.iter().all(fine));
                !frames.is_empty() && !dec.concealed()
            });
        }
    }
}
