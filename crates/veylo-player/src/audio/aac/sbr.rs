//! Spectral band replication (ISO/IEC 14496-3, 4.6.18), what makes HE-AAC of
//! an AAC-LC core. The core holds the lower part of the spectrum at half the
//! rate. The upper part is copied up from it in a bank of complex filters
//! and brought to the level, the noise and the single tones that a few
//! hundred bits a second describe.
//!
//! Before its header came, or where its data is damaged, the core plays
//! alone, at the doubled rate all the same: the sound does not change its
//! format, or its place in time, on the way.

use std::sync::OnceLock;

use super::ps::Stereo;
use super::qmf::{Analysis, Cpx, Synthesis, BANDS, LOW};
use super::sbr_tables as tables;
use super::{Bits, Res, FRAME};

/// Time slots of the filter bank in a frame, two for each of the bitstream's.
pub(super) const SLOTS: usize = 32;
/// Slots the core's bands are known for when a frame is put together.
pub(super) const SPAN: usize = SLOTS + 6;
/// Slots kept from the frame before, and where a frame's own output begins.
const KEPT: usize = 8;
const LEAD: usize = 2;
/// Bands made at most, envelopes and noise floors a frame can have.
const HIGH: usize = 48;
const ENVELOPES: usize = 5;
const FLOORS: usize = 2;
const NOISE_BANDS: usize = 5;

/// Samples per channel of one frame.
pub(super) const DOUBLE: usize = 2 * FRAME;

/// A complete prefix code.
pub(super) struct Prefix {
    /// The codewords, left-aligned to 32 bits, from the lowest up.
    starts: Vec<u32>,
    book: &'static [(u8, i8)],
}

impl Prefix {
    pub(super) fn new(book: &'static [(u8, i8)]) -> Self {
        let mut at = 0u64;
        let starts = book
            .iter()
            .map(|&(len, _)| {
                let start = at as u32;
                at += 1 << (32 - len);
                start
            })
            .collect();
        debug_assert_eq!(at, 1 << 32, "a complete code");
        Self { starts, book }
    }

    pub(super) fn read(&self, br: &mut Bits) -> i32 {
        let word = (br.peek() >> 32) as u32;
        let i = self.starts.partition_point(|&s| s <= word) - 1;
        let (len, value) = self.book[i];
        br.skip(usize::from(len));
        i32::from(value)
    }
}

/// The codebooks by direction (frequency, time).
struct Books {
    /// Steps of 1.5 and of 3 dB; levels and balances.
    levels: [[[Prefix; 2]; 2]; 2],
    noise: [[Prefix; 2]; 2],
}

fn books() -> &'static Books {
    static BOOKS: OnceLock<Books> = OnceLock::new();
    BOOKS.get_or_init(|| {
        let two = |freq, time| [Prefix::new(freq), Prefix::new(time)];
        Books {
            levels: [
                [
                    two(&tables::ENV_1_5_FREQ, &tables::ENV_1_5_TIME),
                    two(&tables::BALANCE_1_5_FREQ, &tables::BALANCE_1_5_TIME),
                ],
                [
                    two(&tables::ENV_3_0_FREQ, &tables::ENV_3_0_TIME),
                    two(&tables::BALANCE_3_0_FREQ, &tables::BALANCE_3_0_TIME),
                ],
            ],
            noise: [
                two(&tables::ENV_3_0_FREQ, &tables::NOISE_TIME),
                two(&tables::BALANCE_3_0_FREQ, &tables::NOISE_BALANCE_TIME),
            ],
        }
    })
}

/// `sbr_header()` (Table 4.63).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    /// Levels in steps of 3 dB instead of 1.5.
    coarse: bool,
    limiter_bands: usize,
    limiter_gain: usize,
    interpolate: bool,
    smooth: bool,
    range: Range,
}

/// The part of it that says which bands there are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Range {
    start: usize,
    stop: usize,
    crossover: usize,
    scale: usize,
    alter: bool,
    noise_bands: usize,
}

impl Header {
    fn parse(br: &mut Bits) -> Self {
        let coarse = br.flag();
        let start = br.get(4) as usize;
        let stop = br.get(4) as usize;
        let crossover = br.get(3) as usize;
        br.skip(2);
        let (more, limits) = (br.flag(), br.flag());
        let (scale, alter, noise_bands) = if more {
            (br.get(2) as usize, br.flag(), br.get(2) as usize)
        } else {
            (2, true, 2)
        };
        let (limiter_bands, limiter_gain, interpolate, smooth) = if limits {
            (
                br.get(2) as usize,
                br.get(2) as usize,
                br.flag(),
                !br.flag(),
            )
        } else {
            (2, 2, true, false)
        };
        Self {
            coarse,
            limiter_bands,
            limiter_gain,
            interpolate,
            smooth,
            range: Range {
                start,
                stop,
                crossover,
                scale,
                alter,
                noise_bands,
            },
        }
    }
}

/// Band edges (4.6.18.3), in bands of the filter bank.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Bands {
    /// Where the core's range is taken to end for copying up.
    first: usize,
    /// Fine and coarse bands of the envelopes.
    high: Vec<usize>,
    low: Vec<usize>,
    noise: Vec<usize>,
    /// Where the limiter works by itself.
    limiter: Vec<usize>,
    /// What is copied up: from which band on, and how many.
    patches: Vec<(usize, usize)>,
}

fn nearest(x: f64) -> usize {
    (x + 0.5).floor() as usize
}

/// Widths of `count` bands from `start` to `stop`, each wider than the last
/// by the same factor as nearly as whole numbers allow.
fn widths(start: usize, stop: usize, count: usize) -> Vec<usize> {
    let ratio = stop as f64 / start as f64;
    let edge = |k: usize| nearest(start as f64 * ratio.powf(k as f64 / count as f64));
    let mut w: Vec<usize> = (0..count).map(|k| edge(k + 1) - edge(k)).collect();
    w.sort_unstable();
    w
}

fn edges(start: usize, widths: &[usize]) -> Vec<usize> {
    let mut at = start;
    let mut out = vec![start];
    out.extend(widths.iter().map(|w| {
        at += w;
        at
    }));
    out
}

impl Bands {
    /// Those of a header at the output's `rate`.
    fn new(range: &Range, limiter_bands: usize, rate: u32) -> Res<Self> {
        let hz = f64::from(rate);
        let (start_hz, stop_hz) = match rate {
            0..=31_999 => (3000.0, 6000.0),
            32_000..=63_999 => (4000.0, 8000.0),
            _ => (5000.0, 10_000.0),
        };
        // (4.6.18.3.2.1)
        let offsets: [i32; 16] = match rate {
            0..=16_000 => [-8, -7, -6, -5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7],
            16_001..=22_050 => [-5, -4, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13],
            22_051..=24_000 => [-5, -3, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16],
            24_001..=32_000 => [-6, -4, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16],
            32_001..=64_000 => [-4, -2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16, 20],
            _ => [-2, -1, 0, 1, 2, 3, 4, 5, 6, 7, 9, 11, 13, 16, 20, 24],
        };
        let k0 = nearest(start_hz * 128.0 / hz) as i32 + offsets[range.start];
        let k0 = usize::try_from(k0).unwrap_or(0);
        if k0 == 0 {
            return Err("bad start of the replicated bands");
        }
        let stop = nearest(stop_hz * 128.0 / hz);
        let k2 = match range.stop {
            14 => 2 * k0,
            15 => 3 * k0,
            n => stop + widths(stop, BANDS, 13)[..n].iter().sum::<usize>(),
        }
        .min(BANDS);
        let most = match rate {
            0..=32_000 => 48,
            32_001..=47_999 => 35,
            _ => 32,
        };
        if k2 <= k0 || k2 - k0 > most {
            return Err("bad range of the replicated bands");
        }
        let master = Self::master(k0, k2, range)?;
        if range.crossover + 1 >= master.len() {
            return Err("crossover past the replicated bands");
        }
        let high = master[range.crossover..].to_vec();
        let kx = high[0];
        if kx > LOW {
            return Err("replicated bands begin past the core's");
        }
        // Every other one, the first by itself where their number is odd.
        let odd = (high.len() - 1) % 2;
        let low: Vec<usize> = high[..1]
            .iter()
            .chain(high[2 - odd..].iter().step_by(2))
            .copied()
            .collect();
        let octaves = (k2 as f64 / kx as f64).log2();
        let floors = nearest(range.noise_bands as f64 * octaves).max(1);
        if floors > NOISE_BANDS {
            return Err("too many noise bands");
        }
        let mut at = 0;
        let mut noise = vec![low[0]];
        for k in 0..floors {
            at += (low.len() - 1 - at) / (floors - k);
            noise.push(low[at]);
        }
        let patches = Self::patches(&master, k0, kx, nearest(2.048e6 / hz))?;
        let limiter = Self::limiter(&low, &patches, limiter_bands);
        Ok(Self {
            first: k0,
            high,
            low,
            noise,
            limiter,
            patches,
        })
    }

    /// 4.6.18.3.2.
    fn master(k0: usize, k2: usize, range: &Range) -> Res<Vec<usize>> {
        let span = k2 - k0;
        if range.scale == 0 {
            // Bands of one or two, the first or last one a little off.
            let width = 1 + usize::from(range.alter);
            let count = if range.alter {
                2 * ((span + 2) / 4)
            } else {
                2 * (span / 2)
            };
            if count == 0 {
                return Err("no replicated bands");
            }
            let mut w = vec![width; count];
            let covered = count * width;
            if covered > span {
                for w in &mut w[..covered - span] {
                    *w -= 1;
                }
            } else {
                for w in w.iter_mut().rev().take(span - covered) {
                    *w += 1;
                }
            }
            w.retain(|&w| w > 0);
            return Ok(edges(k0, &w));
        }
        let per_octave = [12.0, 10.0, 8.0][range.scale - 1];
        // Over more than an octave and a bit in two parts, the upper coarser.
        let split = 49 * k2 > 110 * k0;
        let k1 = if split { 2 * k0 } else { k2 };
        let count = |from: usize, to: usize, warp: f64| {
            2 * nearest(per_octave * (to as f64 / from as f64).log2() / (2.0 * warp))
        };
        let n = count(k0, k1, 1.0);
        if n == 0 {
            return Err("no replicated bands");
        }
        let lower = widths(k0, k1, n);
        if lower[0] == 0 {
            return Err("empty replicated band");
        }
        let mut all = edges(k0, &lower);
        if split {
            let n = count(k1, k2, if range.alter { 1.3 } else { 1.0 });
            if n == 0 {
                return Err("no replicated bands");
            }
            let mut upper = widths(k1, k2, n);
            let widest = lower[lower.len() - 1];
            if upper[0] < widest {
                let change = (widest - upper[0]).min((upper[n - 1] - upper[0]) / 2);
                upper[0] += change;
                upper[n - 1] -= change;
                upper.sort_unstable();
            }
            if upper[0] == 0 {
                return Err("empty replicated band");
            }
            all.extend(&edges(k1, &upper)[1..]);
        }
        Ok(all)
    }

    /// What is copied where (4.6.18.6.3): from the top of the core's range as
    /// often as it takes.
    fn patches(master: &[usize], k0: usize, kx: usize, goal: usize) -> Res<Vec<(usize, usize)>> {
        let last = master.len() - 1;
        let end = master[last];
        let mut patches: Vec<(usize, usize)> = Vec::new();
        let (mut msb, mut usb) = (k0, kx);
        let mut k = if goal < end {
            master.iter().position(|&f| f >= goal).unwrap_or(last)
        } else {
            last
        };
        // (Every turn adds a patch or is followed by one that does.)
        for _ in 0..2 * BANDS {
            let mut j = k + 1;
            let (sb, odd) = loop {
                j -= 1;
                let sb = master[j];
                let odd = (sb + k0) % 2;
                if sb + odd < k0 + msb || j == 0 {
                    break (sb, odd);
                }
            };
            let count = sb.saturating_sub(usb);
            if count > 0 {
                if k0 < odd + count {
                    return Err("not enough of the core to copy up");
                }
                patches.push((k0 - odd - count, count));
                (usb, msb) = (sb, sb);
            } else {
                msb = kx;
            }
            if master[k] < sb + 3 {
                k = last;
            }
            if sb == end {
                if patches.len() > 1 && patches[patches.len() - 1].1 < 3 {
                    patches.pop();
                }
                // The standard's number is five.
                return if patches.is_empty() || patches.len() > 6 {
                    Err("bad copies of the core's bands")
                } else {
                    Ok(patches)
                };
            }
        }
        Err("no end of copies of the core's bands")
    }

    /// 4.6.18.3.2.3: about so many bands an octave, and an edge between any
    /// two copies.
    fn limiter(low: &[usize], patches: &[(usize, usize)], per_octave: usize) -> Vec<usize> {
        let (kx, end) = (low[0], low[low.len() - 1]);
        if per_octave == 0 {
            return vec![kx, end];
        }
        let widest = [1.2, 2.0, 3.0][per_octave - 1];
        let borders = edges(kx, &patches.iter().map(|p| p.1).collect::<Vec<_>>());
        let mut table: Vec<usize> = low.to_vec();
        table.extend(&borders[1..borders.len() - 1]);
        table.sort_unstable();
        let mut k = 1;
        while k < table.len() {
            let octaves = (table[k] as f64 / table[k - 1] as f64).log2();
            if octaves * widest >= 0.49 {
                k += 1;
            } else if table[k] == table[k - 1] || !borders.contains(&table[k]) {
                table.remove(k);
            } else if !borders.contains(&table[k - 1]) {
                table.remove(k - 1);
            } else {
                k += 1;
            }
        }
        table
    }

    /// The first band made, and how many there are.
    fn made(&self) -> (usize, usize) {
        let end = self.high[self.high.len() - 1];
        (self.high[0], end - self.high[0])
    }

    fn envelope(&self, fine: bool) -> &[usize] {
        if fine {
            &self.high
        } else {
            &self.low
        }
    }
}

/// How a frame is cut in time (`sbr_grid()`, 4.6.18.3.3): edges in the
/// bitstream's slots, two of the filter bank's each.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Grid {
    count: usize,
    edges: [usize; ENVELOPES + 1],
    fine: [bool; ENVELOPES],
    floors: usize,
    floor_edges: [usize; FLOORS + 1],
    /// The envelope a sudden sound begins with.
    sudden: Option<usize>,
    /// Levels in steps of 3 dB.
    coarse: bool,
}

impl Grid {
    const WHOLE: usize = 16;

    fn parse(br: &mut Bits, coarse: bool) -> Res<Self> {
        let mut g = Self {
            count: 0,
            edges: [0; ENVELOPES + 1],
            fine: [false; ENVELOPES],
            floors: 1,
            floor_edges: [0; FLOORS + 1],
            sudden: None,
            coarse,
        };
        let class = br.get(2);
        let mut pointer = 0;
        if class == 0 {
            // Even parts.
            g.count = 1 << br.get(2);
            if g.count > 4 {
                return Err("too many envelopes");
            }
            for (l, e) in g.edges[..=g.count].iter_mut().enumerate() {
                *e = l * Self::WHOLE / g.count;
            }
            if g.count == 1 {
                g.coarse = false;
            }
            g.fine = [br.flag(); ENVELOPES];
        } else {
            // An edge given at either end, or at both, and steps from there.
            let (from_start, from_end) = (class & 2 != 0, class & 1 != 0);
            let start = if from_start { br.get(2) as usize } else { 0 };
            let end = Self::WHOLE + if from_end { br.get(2) as usize } else { 0 };
            let lead = if from_start { br.get(2) as usize } else { 0 };
            let trail = if from_end { br.get(2) as usize } else { 0 };
            g.count = lead + trail + 1;
            if g.count > ENVELOPES {
                return Err("too many envelopes");
            }
            (g.edges[0], g.edges[g.count]) = (start, end);
            for l in 1..=lead {
                g.edges[l] = g.edges[l - 1] + 2 * br.get(2) as usize + 2;
            }
            for l in (g.count - trail..g.count).rev() {
                g.edges[l] = g.edges[l + 1]
                    .checked_sub(2 * br.get(2) as usize + 2)
                    .ok_or("envelopes out of order")?;
            }
            // As many bits as `count + 1` values take.
            pointer = br.get(usize::BITS - g.count.leading_zeros()) as usize;
            if pointer > g.count + 1 {
                return Err("bad place of a sudden sound");
            }
            for l in 0..g.count {
                // The last one first where the frame is built from its end.
                let l = if class == 1 { g.count - 1 - l } else { l };
                g.fine[l] = br.flag();
            }
        }
        if g.edges[..=g.count].windows(2).any(|e| e[0] >= e[1]) {
            return Err("envelopes out of order");
        }
        let middle = match class {
            0 => g.count / 2,
            2 if pointer == 0 => 1,
            2 if pointer == 1 => g.count - 1,
            2 => pointer - 1,
            _ => g.count - pointer.saturating_sub(1).max(1).min(g.count),
        };
        g.sudden = match class {
            1 | 3 if pointer > 0 => Some(g.count + 1 - pointer),
            2 if pointer > 1 => Some(pointer - 1),
            _ => None,
        };
        g.floor_edges[0] = g.edges[0];
        if g.count > 1 {
            g.floors = 2;
            g.floor_edges[1] = g.edges[middle];
        }
        g.floor_edges[g.floors] = g.edges[g.count];
        Ok(g)
    }
}

/// What the next frame's differences in time are counted from.
#[derive(Clone)]
struct History {
    /// Nothing is known after a seek or damage.
    known: bool,
    fine: bool,
    levels: [i16; HIGH],
    noise: [i16; NOISE_BANDS],
}

/// One channel's part of a frame.
struct Side {
    grid: Grid,
    /// Energies of the bands, and of the noise against them.
    levels: [[f32; HIGH]; ENVELOPES],
    noise: [[f32; NOISE_BANDS]; FLOORS],
    /// How much of a tone's character is taken out of the copies, 0 to 3.
    whitening: [u8; NOISE_BANDS],
    /// Bands that hold a tone of their own.
    tones: [bool; HIGH],
}

/// One channel of an element.
struct Channel {
    into: Analysis,
    /// The core's bands: [`KEPT`] slots of the frame before and this one's.
    low: Box<[[Cpx; KEPT + SLOTS]; LOW]>,
    /// The bands made for slots after the last frame's end, how many such
    /// slots, and up to which band the core was used there.
    ahead: Box<[[Cpx; BANDS]; SPAN - SLOTS]>,
    ahead_slots: usize,
    ahead_core: usize,
    history: History,
    whitening: [u8; NOISE_BANDS],
    chirp: [f32; NOISE_BANDS],
    /// Bands that held a tone when the last frame ended.
    tones: [bool; HIGH],
    /// A sudden sound began just where the last frame ended.
    sudden: bool,
    /// Gains of the last slots, of the copies and of the noise.
    gains: [[f32; HIGH]; 5],
    noises: [[f32; HIGH]; 5],
    /// Where the noise and the tones go on.
    noise_at: usize,
    tone_at: usize,
}

impl Channel {
    fn new() -> Self {
        Self {
            into: Analysis::new(),
            low: Box::new([[Cpx::ZERO; KEPT + SLOTS]; LOW]),
            ahead: Box::new([[Cpx::ZERO; BANDS]; SPAN - SLOTS]),
            ahead_slots: 0,
            ahead_core: LOW,
            history: History {
                known: false,
                fine: false,
                levels: [0; HIGH],
                noise: [0; NOISE_BANDS],
            },
            whitening: [0; NOISE_BANDS],
            chirp: [0.0; NOISE_BANDS],
            tones: [false; HIGH],
            sudden: false,
            gains: [[0.0; HIGH]; 5],
            noises: [[0.0; HIGH]; 5],
            noise_at: 0,
            tone_at: 0,
        }
    }

    fn reset(&mut self) {
        self.into.reset();
        *self.low = [[Cpx::ZERO; KEPT + SLOTS]; LOW];
        self.ahead_slots = 0;
        self.history.known = false;
        self.tones = [false; HIGH];
        self.sudden = false;
    }
}

/// Doubles the rate of one element: of one channel, which can become two, or
/// of a pair.
pub(super) struct Sbr {
    header: Option<Header>,
    bands: Option<Bands>,
    /// The bands are others than in the last frame that was made with them.
    changed: bool,
    channels: Vec<Channel>,
    /// What this frame says, if it says something that can be read.
    sides: Vec<Side>,
    stereo: Option<Box<Stereo>>,
    /// This frame described the stereo.
    described: bool,
    /// A frame in the bands, for the one or two channels that come out.
    x: [Vec<[Cpx; BANDS]>; 2],
    /// The bands made, by slot.
    made: Vec<[Cpx; HIGH]>,
    /// The ways out, and the sound that came out last.
    banks: [Synthesis; 2],
    pub(super) out: [Vec<f32>; 2],
}

impl Sbr {
    pub(super) fn new(pair: bool) -> Self {
        Self {
            header: None,
            bands: None,
            changed: true,
            channels: (0..1 + usize::from(pair)).map(|_| Channel::new()).collect(),
            sides: Vec::new(),
            stereo: None,
            described: false,
            x: std::array::from_fn(|_| vec![[Cpx::ZERO; BANDS]; SPAN]),
            made: vec![[Cpx::ZERO; HIGH]; SPAN],
            banks: std::array::from_fn(|_| Synthesis::new()),
            out: std::array::from_fn(|_| vec![0.0; DOUBLE]),
        }
    }

    /// A seek. The header stays: the next one may be half a second off.
    pub(super) fn reset(&mut self) {
        for c in &mut self.channels {
            c.reset();
        }
        for bank in &mut self.banks {
            bank.reset();
        }
        self.sides.clear();
        self.described = false;
        self.changed = true;
        if let Some(stereo) = &mut self.stereo {
            stereo.reset();
        }
    }

    /// The one channel came with a description of two, or is known to.
    pub(super) fn is_stereo(&self) -> bool {
        self.stereo.is_some()
    }

    /// The container announced such a description.
    pub(super) fn expect_stereo(&mut self) {
        if self.channels.len() == 1 && self.stereo.is_none() {
            self.stereo = Some(Box::new(Stereo::new()));
        }
    }

    /// `sbr_extension_data()` (Table 4.62) of a frame, for the output's
    /// `rate`. What it says is for the next [`Self::run`].
    pub(super) fn parse(&mut self, br: &mut Bits, checked: bool, rate: u32) -> Res<()> {
        self.sides.clear();
        self.described = false;
        if checked {
            br.skip(10);
        }
        if br.flag() {
            let header = Header::parse(br);
            if br.over() {
                return Err("truncated SBR header");
            }
            let same =
                |a: &Header| a.range == header.range && a.limiter_bands == header.limiter_bands;
            if !self.header.as_ref().is_some_and(same) || self.bands.is_none() {
                let bands = Bands::new(&header.range, header.limiter_bands, rate);
                let new = bands.as_ref().ok();
                // (Another number of limiter bands alone starts nothing over.)
                if !self.header.is_some_and(|h| h.range == header.range) || new.is_none() {
                    self.changed = true;
                    for c in &mut self.channels {
                        c.history.known = false;
                    }
                }
                self.bands = new.cloned();
                self.header = Some(header);
                bands?;
            }
            self.header = Some(header);
        }
        let (Some(header), Some(bands)) = (self.header, self.bands.as_ref()) else {
            return Err("SBR without its header");
        };
        let histories: Vec<History> = self.channels.iter().map(|c| c.history.clone()).collect();
        let mut frame = Reading {
            header,
            bands,
            histories,
            sides: Vec::new(),
        };
        let result = frame.data(br, &mut self.stereo, &mut self.described);
        let (histories, sides) = (frame.histories, frame.sides);
        match result {
            Ok(()) => {
                for (c, history) in self.channels.iter_mut().zip(histories) {
                    c.history = history;
                }
                self.sides = sides;
                Ok(())
            }
            Err(why) => {
                self.lost();
                Err(why)
            }
        }
    }

    /// A frame came damaged: differences in time have nothing to stand on
    /// until levels are said by themselves again.
    pub(super) fn lost(&mut self) {
        self.sides.clear();
        self.described = false;
        for c in &mut self.channels {
            c.history.known = false;
        }
    }

    /// One frame of the core's channels into [`DOUBLE`] samples of each in
    /// `out`.
    pub(super) fn run<'a>(&mut self, core: impl Iterator<Item = &'a [f32]>) {
        let sides = std::mem::take(&mut self.sides);
        let (header, bands) = (self.header, self.bands.as_ref());
        // Bands of the core that count: all of them while nothing is made.
        let kx = bands.map_or(LOW, |b| b.made().0);
        for (i, (c, core)) in self.channels.iter_mut().zip(core).enumerate() {
            for band in c.low.iter_mut() {
                band.copy_within(SLOTS.., 0);
            }
            for (slot, samples) in core.chunks_exact(LOW).enumerate() {
                let w = c.into.run(samples);
                for (band, w) in c.low.iter_mut().zip(w) {
                    band[KEPT + slot] = w;
                }
            }
            let made = match (sides.get(i), &header, bands) {
                (Some(side), Some(header), Some(bands)) => {
                    c.make(side, header, bands, self.changed, &mut self.made);
                    Some((&side.grid, bands))
                }
                _ => {
                    c.tones = [false; HIGH];
                    c.sudden = false;
                    None
                }
            };
            c.put_together(kx, made, &self.made, &mut self.x[i]);
        }
        if !sides.is_empty() {
            self.changed = false;
        }
        let mut wide = self.channels.len();
        if let ([_], Some(stereo)) = (self.channels.as_slice(), &mut self.stereo) {
            if !std::mem::take(&mut self.described) {
                stereo.go_on();
            }
            let (left, right) = self.x.split_at_mut(1);
            stereo.run(&mut left[0], &mut right[0]);
            wide = 2;
        }
        for ((bank, x), out) in self
            .banks
            .iter_mut()
            .zip(&self.x)
            .zip(&mut self.out)
            .take(wide)
        {
            for (bands, out) in x.iter().zip(out.chunks_exact_mut(BANDS)) {
                bank.run(bands, out);
            }
        }
    }
}

/// `sbr_data()` (Tables 4.64 to 4.75) while it is read.
struct Reading<'a> {
    header: Header,
    bands: &'a Bands,
    histories: Vec<History>,
    sides: Vec<Side>,
}

/// Values as they are coded.
type Levels = [[i16; HIGH]; ENVELOPES];
type Floors = [[i16; NOISE_BANDS]; FLOORS];

impl Reading<'_> {
    fn data(
        &mut self,
        br: &mut Bits,
        stereo: &mut Option<Box<Stereo>>,
        described: &mut bool,
    ) -> Res<()> {
        let channels = self.histories.len();
        if br.flag() {
            br.skip(4 * channels);
        }
        // Of a coupled pair: the level of both, and the balance between them.
        let coupled = channels == 2 && br.flag();
        let mut grids = vec![Grid::parse(br, self.header.coarse)?];
        if channels == 2 {
            grids.push(if coupled {
                grids[0].clone()
            } else {
                Grid::parse(br, self.header.coarse)?
            });
        }
        // Which values are differences from the ones before in time.
        let mut times = Vec::new();
        for grid in &grids {
            let mut time = ([false; ENVELOPES], [false; FLOORS]);
            for t in &mut time.0[..grid.count] {
                *t = br.flag();
            }
            for t in &mut time.1[..grid.floors] {
                *t = br.flag();
            }
            times.push(time);
        }
        let floors = self.bands.noise.len() - 1;
        let mut whitening = vec![[0u8; NOISE_BANDS]; channels];
        for ch in 0..channels {
            if ch == 1 && coupled {
                whitening[1] = whitening[0];
                break;
            }
            for w in &mut whitening[ch][..floors] {
                *w = br.get(2) as u8;
            }
        }
        let mut levels: Vec<Levels> = vec![[[0; HIGH]; ENVELOPES]; channels];
        let mut noise: Vec<Floors> = vec![[[0; NOISE_BANDS]; FLOORS]; channels];
        for ch in 0..channels {
            let balance = coupled && ch == 1;
            levels[ch] = self.levels(br, ch, balance, &grids[ch], &times[ch].0)?;
            if coupled {
                noise[ch] = self.noise(br, ch, balance, &grids[ch], &times[ch].1)?;
            }
        }
        if !coupled {
            for ch in 0..channels {
                noise[ch] = self.noise(br, ch, false, &grids[ch], &times[ch].1)?;
            }
        }
        let mut tones = vec![[false; HIGH]; channels];
        for tones in &mut tones {
            if br.flag() {
                for t in &mut tones[..self.bands.high.len() - 1] {
                    *t = br.flag();
                }
            }
        }
        if br.flag() {
            let mut bytes = br.get(4) as usize;
            if bytes == 15 {
                bytes += br.get(8) as usize;
            }
            let end = br.pos + 8 * bytes;
            while br.pos + 7 < end {
                const PARAMETRIC_STEREO: u32 = 2;
                if br.get(2) != PARAMETRIC_STEREO || channels != 1 {
                    break;
                }
                let first = stereo.is_none();
                let ps = stereo.get_or_insert_with(|| Box::new(Stereo::new()));
                let said = ps.parse(br).is_ok() && br.pos <= end;
                *described |= said;
                if !said {
                    if first {
                        *stereo = None;
                    }
                    break;
                }
            }
            br.pos = end;
        }
        if br.over() {
            return Err("truncated SBR data");
        }
        for history in &mut self.histories {
            history.known = true;
        }
        self.sides = values(coupled, &grids, &levels, &noise)
            .into_iter()
            .zip(grids)
            .zip(whitening)
            .zip(tones)
            .map(|((((levels, noise), grid), whitening), tones)| Side {
                grid,
                levels,
                noise,
                whitening,
                tones,
            })
            .collect();
        Ok(())
    }

    /// `sbr_envelope()`.
    fn levels(
        &mut self,
        br: &mut Bits,
        ch: usize,
        balance: bool,
        grid: &Grid,
        times: &[bool; ENVELOPES],
    ) -> Res<Levels> {
        let history = &mut self.histories[ch];
        let book = &books().levels[usize::from(grid.coarse)][usize::from(balance)];
        let step = 1 + i32::from(balance);
        let bits = 7 - u32::from(balance) - u32::from(grid.coarse);
        let odd = (self.bands.high.len() - 1) % 2;
        let mut known = history.known;
        let mut out = [[0; HIGH]; ENVELOPES];
        for (l, out) in out[..grid.count].iter_mut().enumerate() {
            let fine = grid.fine[l];
            let n = self.bands.envelope(fine).len() - 1;
            if times[l] && !known {
                return Err("SBR levels counted from a lost frame");
            }
            let mut below = 0;
            for j in 0..n {
                // The same band, or the one that holds it or begins with it.
                let from = match (fine, history.fine) {
                    (true, false) => (j + odd) / 2,
                    (false, true) => (2 * j).saturating_sub(odd),
                    _ => j,
                };
                let value = if times[l] {
                    i32::from(history.levels[from]) + step * book[1].read(br)
                } else if j == 0 {
                    step * br.get(bits) as i32
                } else {
                    below + step * book[0].read(br)
                };
                if !(0..=127).contains(&value) {
                    return Err("SBR level out of range");
                }
                out[j] = value as i16;
                below = value;
            }
            (history.levels, history.fine) = (*out, fine);
            known = true;
        }
        Ok(out)
    }

    /// `sbr_noise()`.
    fn noise(
        &mut self,
        br: &mut Bits,
        ch: usize,
        balance: bool,
        grid: &Grid,
        times: &[bool; FLOORS],
    ) -> Res<Floors> {
        let history = &mut self.histories[ch];
        let book = &books().noise[usize::from(balance)];
        let step = 1 + i32::from(balance);
        let n = self.bands.noise.len() - 1;
        let mut known = history.known;
        let mut out = [[0; NOISE_BANDS]; FLOORS];
        for (l, out) in out[..grid.floors].iter_mut().enumerate() {
            if times[l] && !known {
                return Err("SBR noise counted from a lost frame");
            }
            let mut below = 0;
            for j in 0..n {
                let value = if times[l] {
                    i32::from(history.noise[j]) + step * book[1].read(br)
                } else if j == 0 {
                    step * br.get(5) as i32
                } else {
                    below + step * book[0].read(br)
                };
                if !(0..=30).contains(&value) {
                    return Err("SBR noise out of range");
                }
                out[j] = value as i16;
                below = value;
            }
            history.noise = *out;
            known = true;
        }
        Ok(out)
    }
}

/// Energies of the bands, and of the noise against them.
type Energies = ([[f32; HIGH]; ENVELOPES], [[f32; NOISE_BANDS]; FLOORS]);

/// The energy of a tone at full scale is 2^40; damaged data can say 2^133.
const LOUDEST: f32 = 42.0;

/// What was coded, by channel (4.6.18.3.5).
fn values(coupled: bool, grids: &[Grid], levels: &[Levels], noise: &[Floors]) -> Vec<Energies> {
    // A step of 3 dB doubles the energy.
    let step = |ch: usize| if grids[ch].coarse { 1.0 } else { 0.5 };
    let mut out: Vec<Energies> = levels
        .iter()
        .zip(noise)
        .enumerate()
        .map(|(ch, (levels, noise))| {
            (
                levels.map(|l| l.map(|e| (f32::from(e) * step(ch) + 6.0).min(LOUDEST).exp2())),
                noise.map(|n| n.map(|q| (6.0 - f32::from(q)).exp2())),
            )
        })
        .collect();
    if let ([left, right], true) = (out.as_mut_slice(), coupled) {
        let share = |both: f32, balance: f32| {
            let right = balance.exp2();
            let left = 2.0 * both / (1.0 + right);
            (left, left * right)
        };
        let even = if grids[0].coarse { 12.0 } else { 24.0 };
        for (l, coded) in levels[1].iter().enumerate() {
            for (j, &e) in coded.iter().enumerate() {
                let balance = (even - f32::from(e)) * step(0);
                (left.0[l][j], right.0[l][j]) = share(left.0[l][j], balance);
            }
        }
        for (l, coded) in noise[1].iter().enumerate() {
            for (j, &q) in coded.iter().enumerate() {
                (left.1[l][j], right.1[l][j]) = share(left.1[l][j], 12.0 - f32::from(q));
            }
        }
    }
    out
}

impl Channel {
    /// The frame's replicated bands into `made`, by slot, over the time its
    /// grid covers (4.6.18.6, 4.6.18.7).
    fn make(
        &mut self,
        side: &Side,
        header: &Header,
        bands: &Bands,
        changed: bool,
        made: &mut [[Cpx; HIGH]],
    ) {
        let grid = &side.grid;
        let (kx, count) = bands.made();
        if changed {
            self.tones = [false; HIGH];
            self.noise_at = 0;
        }
        self.copy_up(side, bands, made);
        let mut held = [false; HIGH];
        for l in 0..grid.count {
            let slots = 2 * grid.edges[l]..2 * grid.edges[l + 1];
            let sudden = grid.sudden == Some(l) || (l == 0 && self.sudden);
            // Tones sit in the middle of their bands, from the sudden sound
            // on where they are new.
            held = [false; HIGH];
            for (band, &on) in bands.high.windows(2).zip(&side.tones) {
                let m = (band[0] + band[1]) / 2 - kx;
                held[m] = on && (grid.sudden.is_none_or(|s| l >= s) || self.tones[m]);
            }
            let wanted = Wanted::new(side, bands, l, &held);
            let gains = wanted.gains(bands, header, &made[slots.clone()], sudden);
            if changed && l == 0 {
                self.gains = [gains.copies; 5];
                self.noises = [gains.noise; 5];
            }
            for made in &mut made[slots] {
                self.gains.rotate_right(1);
                self.noises.rotate_right(1);
                (self.gains[0], self.noises[0]) = (gains.copies, gains.noise);
                let (mut copies, mut noise) = (gains.copies, gains.noise);
                if header.smooth && !sudden {
                    const OVER: [f32; 5] = [
                        0.333_333_34,
                        0.301_502_82,
                        0.218_169_5,
                        0.115_163_83,
                        0.031_830_5,
                    ];
                    let over = |past: &[[f32; HIGH]; 5]| -> [f32; HIGH] {
                        std::array::from_fn(|m| OVER.iter().zip(past).map(|(w, g)| w * g[m]).sum())
                    };
                    (copies, noise) = (over(&self.gains), over(&self.noises));
                }
                for (m, x) in made[..count].iter_mut().enumerate() {
                    *x = *x * copies[m];
                    let tone = gains.tones[m];
                    if tone != 0.0 {
                        // A quarter turn a slot, every other band backwards.
                        let up = if (m + kx) % 2 == 0 { tone } else { -tone };
                        *x += match self.tone_at {
                            0 => Cpx::new(tone, 0.0),
                            1 => Cpx::new(0.0, up),
                            2 => Cpx::new(-tone, 0.0),
                            _ => Cpx::new(0.0, -up),
                        };
                    } else if !sudden {
                        let i = 2 * ((self.noise_at + m + 1) % 512);
                        *x += Cpx::new(tables::NOISE[i], tables::NOISE[i + 1]) * noise[m];
                    }
                }
                self.noise_at = (self.noise_at + count) % 512;
                self.tone_at = (self.tone_at + 1) % 4;
            }
        }
        self.tones = held;
        self.sudden = grid.sudden == Some(grid.count);
    }

    /// Copies the core's bands up, their tones taken out as far as the
    /// original had fewer (4.6.18.6).
    fn copy_up(&mut self, side: &Side, bands: &Bands, made: &mut [[Cpx; HIGH]]) {
        const TAKEN: [f32; 4] = [0.0, 0.75, 0.9, 0.98];
        for ((chirp, before), &now) in self
            .chirp
            .iter_mut()
            .zip(&mut self.whitening)
            .zip(&side.whitening)
        {
            let new = if now + *before == 1 {
                0.6
            } else {
                TAKEN[usize::from(now)]
            };
            let (weight, rest) = if new < *chirp {
                (0.75, 0.25)
            } else {
                (0.906_25, 0.093_75)
            };
            *chirp = weight * new + rest * *chirp;
            if *chirp < 0.015_625 {
                *chirp = 0.0;
            }
            *before = now;
        }
        let grid = &side.grid;
        let slots = 2 * grid.edges[0]..2 * grid.edges[grid.count];
        for made in &mut made[slots.clone()] {
            *made = [Cpx::ZERO; HIGH];
        }
        let kx = bands.made().0;
        let mut m = 0;
        for &(start, count) in &bands.patches {
            for p in start..start + count {
                let noise_band = bands.noise[1..].partition_point(|&edge| edge <= kx + m);
                let chirp = self.chirp[noise_band.min(NOISE_BANDS - 1)];
                let low = &self.low[p];
                let (one, two) = predictor(low);
                let (one, two) = (one * chirp, two * (chirp * chirp));
                for slot in slots.clone() {
                    let at = slot + LEAD;
                    made[slot][m] = low[at] + low[at - 1] * one + low[at - 2] * two;
                }
                m += 1;
            }
        }
    }

    /// The bands of a frame (4.6.18.5): the core's up to `kx` and above them
    /// what was made, first what the last frame made past its end.
    fn put_together(
        &mut self,
        kx: usize,
        grid: Option<(&Grid, &Bands)>,
        made: &[[Cpx; HIGH]],
        x: &mut [[Cpx; BANDS]],
    ) {
        let (slots, count) = grid.map_or((0..0, 0), |(g, b)| {
            (2 * g.edges[0]..2 * g.edges[g.count], b.made().1)
        });
        for (slot, x) in x.iter_mut().enumerate() {
            let old = slot < self.ahead_slots;
            let core = if old { self.ahead_core } else { kx };
            *x = [Cpx::ZERO; BANDS];
            for (x, low) in x[..core].iter_mut().zip(self.low.iter()) {
                *x = low[slot + LEAD];
            }
            if old {
                x[core..].copy_from_slice(&self.ahead[slot][core..]);
            } else if slot < SLOTS && slots.contains(&slot) {
                x[kx..kx + count].copy_from_slice(&made[slot][..count]);
            }
        }
        self.ahead_core = kx;
        self.ahead_slots = slots.end.saturating_sub(SLOTS);
        for (ahead, made) in self
            .ahead
            .iter_mut()
            .zip(&made[SLOTS..slots.end.max(SLOTS)])
        {
            *ahead = [Cpx::ZERO; BANDS];
            ahead[kx..kx + count].copy_from_slice(&made[..count]);
        }
    }
}

/// The two coefficients that foretell a band's next sample (4.6.18.6.2).
fn predictor(x: &[Cpx; KEPT + SLOTS]) -> (Cpx, Cpx) {
    // In double precision: for a pure tone the two samples before say the
    // same, and what is left of the difference is all there is to go by.
    type C = (f64, f64);
    let times = |a: C, b: C| (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0);
    let conj = |a: C| (a.0, -a.1);
    let plus = |a: C, b: C| (a.0 + b.0, a.1 + b.1);
    let power = |a: C| a.0 * a.0 + a.1 * a.1;
    let (mut c01, mut c02, mut c12) = ((0.0, 0.0), (0.0, 0.0), (0.0, 0.0));
    let (mut c11, mut c22) = (0.0, 0.0);
    let x = x.map(|x| (f64::from(x.re), f64::from(x.im)));
    for t in x.windows(3) {
        c01 = plus(c01, times(t[2], conj(t[1])));
        c02 = plus(c02, times(t[2], conj(t[0])));
        c12 = plus(c12, times(t[1], conj(t[0])));
        c11 += power(t[1]);
        c22 += power(t[0]);
    }
    let d = c22 * c11 - power(c12) / (1.0 + 1e-6);
    let two = if d == 0.0 {
        (0.0, 0.0)
    } else {
        let (a, b) = (times(c01, c12), times(c02, (c11, 0.0)));
        ((a.0 - b.0) / d, (a.1 - b.1) / d)
    };
    let one = if c11 == 0.0 {
        (0.0, 0.0)
    } else {
        let a = plus(c01, times(two, conj(c12)));
        (-a.0 / c11, -a.1 / c11)
    };
    // (Written so that what is not a number is left out as well.)
    if power(one) < 16.0 && power(two) < 16.0 {
        let narrow = |a: C| Cpx::new(a.0 as f32, a.1 as f32);
        (narrow(one), narrow(two))
    } else {
        (Cpx::ZERO, Cpx::ZERO)
    }
}

/// What one envelope of a frame asks for, by band.
struct Wanted {
    level: [f32; HIGH],
    noise: [f32; HIGH],
    tone: [bool; HIGH],
    /// There is a tone somewhere in the envelope's band around it.
    near_tone: [bool; HIGH],
    /// The envelope's bands.
    edges: Vec<usize>,
}

struct Gains {
    copies: [f32; HIGH],
    noise: [f32; HIGH],
    tones: [f32; HIGH],
}

impl Wanted {
    fn new(side: &Side, bands: &Bands, l: usize, tone: &[bool; HIGH]) -> Self {
        let grid = &side.grid;
        let floor = usize::from(grid.floors > 1 && grid.edges[l] >= grid.floor_edges[1]);
        let kx = bands.made().0;
        let table = bands.envelope(grid.fine[l]);
        let mut wanted = Self {
            level: [0.0; HIGH],
            noise: [0.0; HIGH],
            tone: *tone,
            near_tone: [false; HIGH],
            edges: table.iter().map(|e| e - kx).collect(),
        };
        for (band, &level) in wanted.edges.windows(2).zip(&side.levels[l]) {
            let range = band[0]..band[1];
            let near = tone[range.clone()].contains(&true);
            wanted.level[range.clone()].fill(level);
            wanted.near_tone[range].fill(near);
        }
        for (band, &noise) in bands.noise.windows(2).zip(&side.noise[floor]) {
            wanted.noise[band[0] - kx..band[1] - kx].fill(noise);
        }
        wanted
    }

    /// The gains that bring `copies`, the slots of this envelope, there
    /// (4.6.18.7.3 to 4.6.18.7.5).
    fn gains(&self, bands: &Bands, header: &Header, copies: &[[Cpx; HIGH]], sudden: bool) -> Gains {
        const LIMITS: [f32; 4] = [0.707_95, 1.0, 1.412_54, 1e10];
        let (kx, count) = bands.made();
        let mut there = [0.0f32; HIGH];
        for slot in copies {
            for (sum, x) in there.iter_mut().zip(slot) {
                *sum += x.power();
            }
        }
        let slots = copies.len().max(1) as f32;
        for e in &mut there {
            *e /= slots;
        }
        if !header.interpolate {
            for band in self.edges.windows(2) {
                let band = &mut there[band[0]..band[1]];
                let mean = band.iter().sum::<f32>() / band.len() as f32;
                band.fill(mean);
            }
        }
        let mut g = Gains {
            copies: [0.0; HIGH],
            noise: [0.0; HIGH],
            tones: [0.0; HIGH],
        };
        for m in 0..count {
            let (level, noise) = (self.level[m], self.noise[m]);
            let part = level / (1.0 + noise);
            g.noise[m] = (part * noise).sqrt();
            if self.tone[m] {
                g.tones[m] = part.sqrt();
            }
            let gain = if self.near_tone[m] {
                part * noise
            } else if sudden {
                level
            } else {
                part
            };
            g.copies[m] = (gain / (1.0 + there[m])).sqrt();
        }
        // No gain far above the ones around it, what that takes away spread
        // over all of them.
        for band in bands.limiter.windows(2) {
            let range = band[0] - kx..band[1] - kx;
            let wanted: f32 = self.level[range.clone()].iter().sum();
            let sum: f32 = there[range.clone()].iter().sum();
            let most = LIMITS[header.limiter_gain] * ((1e-12 + wanted) / (1e-12 + sum)).sqrt();
            let most = most.min(1e5);
            let mut got = 0.0;
            for m in range.clone() {
                if g.copies[m] > most {
                    g.noise[m] *= most / g.copies[m];
                    g.copies[m] = most;
                }
                got += there[m] * g.copies[m] * g.copies[m];
                if g.tones[m] != 0.0 {
                    got += g.tones[m] * g.tones[m];
                } else if !sudden {
                    got += g.noise[m] * g.noise[m];
                }
            }
            let boost = ((1e-12 + wanted) / (1e-12 + got)).sqrt().min(1.584_893_2);
            for m in range {
                g.copies[m] *= boost;
                g.noise[m] *= boost;
                g.tones[m] *= boost;
            }
        }
        g
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(fields: &[(u32, u32)]) -> Vec<u8> {
        let bits: Vec<u8> = fields
            .iter()
            .flat_map(|&(v, n)| (0..n).rev().map(move |i| (v >> i & 1) as u8))
            .collect();
        let byte = |b: &[u8]| (0..8).fold(0, |v, i| v << 1 | b.get(i).copied().unwrap_or(0));
        bits.chunks(8).map(byte).chain([0; 8]).collect()
    }

    fn range(start: usize, stop: usize, noise_bands: usize) -> Range {
        Range {
            start,
            stop,
            crossover: 0,
            scale: 2,
            alter: true,
            noise_bands,
        }
    }

    #[test]
    fn codebooks_are_complete() {
        // (Building them checks it.)
        books();
        let book = Prefix::new(&tables::ENV_3_0_TIME);
        for (len, value) in tables::ENV_3_0_TIME {
            let i = tables::ENV_3_0_TIME
                .iter()
                .position(|&e| e == (len, value))
                .unwrap();
            let mut data = book.starts[i].to_be_bytes().to_vec();
            data.extend([0xFF; 8]);
            let mut br = Bits::new(&data);
            assert_eq!(book.read(&mut br), i32::from(value));
            assert_eq!(br.pos, usize::from(len));
        }
    }

    /// Two headers of real streams; the sound made with these bands equals
    /// other decoders'.
    #[test]
    fn a_header_says_which_bands_there_are() {
        let b = Bands::new(&range(12, 9, 3), 2, 44_100).unwrap();
        assert_eq!(b.first, 23);
        assert_eq!(b.high, [23, 24, 26, 28, 30, 32, 35, 38, 41, 44, 47]);
        assert_eq!(b.low, [23, 26, 30, 35, 41, 47]);
        assert_eq!(b.noise, [23, 26, 35, 47]);
        assert_eq!(b.limiter, [23, 30, 44, 47]);
        assert_eq!(b.patches, [(1, 21), (20, 3)]);
        let b = Bands::new(&range(7, 8, 2), 2, 48_000).unwrap();
        assert_eq!(b.low, [15, 17, 19, 22, 26, 30, 35, 41]);
        assert_eq!(b.patches, [(1, 13), (2, 13)]);
    }

    #[test]
    fn every_header_gives_bands_that_fit_or_none() {
        let mut usable = 0;
        for rate in [
            16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 88_200, 96_000,
        ] {
            for bits in 0..1u32 << 16 {
                let range = Range {
                    start: (bits & 15) as usize,
                    stop: (bits >> 4 & 15) as usize,
                    crossover: (bits >> 8 & 7) as usize,
                    scale: (bits >> 11 & 3) as usize,
                    alter: bits >> 13 & 1 != 0,
                    noise_bands: (bits >> 14 & 3) as usize,
                };
                let Ok(b) = Bands::new(&range, 1 + (bits % 3) as usize, rate) else {
                    continue;
                };
                usable += 1;
                let (kx, count) = b.made();
                assert!(kx <= LOW && count <= HIGH && kx + count <= BANDS);
                assert!(b.high.windows(2).all(|e| e[0] < e[1]), "{b:?}");
                assert!(b.low.windows(2).all(|e| e[0] < e[1]), "{b:?}");
                assert_eq!(b.low.last(), b.high.last());
                assert_eq!((b.noise[0], b.noise.last()), (kx, b.high.last()));
                assert!(b.noise.len() <= NOISE_BANDS + 1);
                // Copies come from the core's bands and fill the made ones,
                // but for a sliver at the top.
                let copied: usize = b.patches.iter().map(|p| p.1).sum();
                assert!(copied <= count && copied + 3 > count, "{b:?}");
                assert!(b
                    .patches
                    .iter()
                    .all(|p| p.0 + p.1 <= b.first && b.first <= kx));
                assert!(b.limiter.windows(2).all(|e| e[0] < e[1]), "{b:?}");
                assert_eq!(b.limiter[0], kx);
                assert!(b.limiter.last() <= b.high.last());
            }
        }
        assert!(usable > 10_000, "{usable}");
    }

    #[test]
    fn frames_are_cut_in_time() {
        // Even parts; one alone has the finer steps.
        let g = Grid::parse(&mut Bits::new(&bits(&[(0, 2), (2, 2), (1, 1)])), true).unwrap();
        assert_eq!((g.count, &g.edges[..5]), (4, &[0, 4, 8, 12, 16][..]));
        assert_eq!((g.floors, g.floor_edges), (2, [0, 8, 16]));
        assert!(g.fine[0] && g.fine[3] && g.coarse && g.sudden.is_none());
        let g = Grid::parse(&mut Bits::new(&bits(&[(0, 2), (0, 2), (0, 1)])), true).unwrap();
        assert_eq!((g.count, g.floors, g.coarse), (1, 1, false));
        // From an edge past the end backwards, a sudden sound at the second
        // to last envelope's start.
        let fixvar = [
            (1, 2),
            (2, 2),
            (2, 2),
            (0, 2),
            (1, 2),
            (2, 2),
            (1, 1),
            (0, 1),
            (0, 1),
        ];
        let g = Grid::parse(&mut Bits::new(&bits(&fixvar)), true).unwrap();
        assert_eq!((g.count, &g.edges[..4]), (3, &[0, 12, 16, 18][..]));
        assert_eq!(g.sudden, Some(2));
        assert_eq!(g.floor_edges, [0, 16, 18]);
        assert_eq!(g.fine[..3], [false, false, true]);
        // Out of order.
        let varfix = [
            (2, 2),
            (0, 2),
            (3, 2),
            (3, 2),
            (3, 2),
            (3, 2),
            (0, 3),
            (0, 4),
        ];
        assert!(Grid::parse(&mut Bits::new(&bits(&varfix)), true).is_err());
    }
}
