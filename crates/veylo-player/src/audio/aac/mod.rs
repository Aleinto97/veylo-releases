//! Pure-Rust AAC-LC and HE-AAC decoder (ISO/IEC 14496-3 subparts 4 and 8,
//! 13818-7).
//!
//! Reads raw data blocks (the AudioSpecificConfig from the container) and
//! ADTS frames, told apart per packet: section, scalefactor, pulse, TNS and
//! spectral data, M/S and intensity stereo, perceptual noise substitution,
//! both window shapes and all four window sequences, mono to 7.1 and any
//! program config element. HE-AAC (v1 and v2, however signalled) comes out
//! at twice its core's rate, with spectral band replication ([`sbr`]) and
//! parametric stereo ([`ps`]). Main, SSR, LTP, the error-resilient profiles
//! and 960-sample frames are refused. Coupling channels (practically unused)
//! are parsed and left out.
//!
//! Output is interleaved f32 in the WAV / SMPTE order the
//! [`crate::audio::mix::Remixer`] assumes for a channel count; a layout
//! without an exact count-based equivalent is widened to the nearest one
//! with silent slots (a mono surround feeds both surrounds at -3 dB).
//!
//! The channel elements actually present decide the layout, so a broadcast
//! going from stereo to 5.1 follows. A damaged frame fades out from the
//! previous one and keeps its time.

// Bands, windows and bins of several arrays are walked in lockstep, as the
// standard's pseudo-code does; indexing reads best.
#![allow(clippy::needless_range_loop)]

mod ps;
mod qmf;
mod sbr;
// (Numbers as the standard's own code has them, many to a line.)
#[rustfmt::skip]
#[allow(clippy::excessive_precision)]
mod sbr_tables;
mod tables;
#[cfg(test)]
mod tests;

use std::sync::OnceLock;
use veylo_base::log;

use super::imdct::Imdct;
use crate::{AudioFrame, PlayerError, Result};
use sbr::Sbr;
use tables::{Bands, Book, BANDS};

/// Samples per channel of one raw data block.
const FRAME: usize = 1024;
/// Lines of one short window.
const SHORT: usize = 128;
/// Where the first short window starts in the frame's window.
const SHORT_START: usize = 448;
/// Channels (and channel elements) decoded at most: more than any layout in
/// use, and a bound on what a damaged stream can make us do.
const MAX_CHANNELS: usize = 16;
/// Most scalefactor bands of any window (32 kHz long).
const MAX_SFB: usize = 51;
const MAX_GROUPS: usize = 8;
const TNS_MAX_ORDER: usize = 12;
/// Largest quantised value: a 13-bit escape plus four pulses of 15.
const POW43_LEN: usize = 8192 + 60;

const RATES: [u32; 13] = [
    96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000,
    7_350,
];

const ZERO_HCB: u8 = 0;
const ESC_HCB: u8 = 11;
const RESERVED_HCB: u8 = 12;
const NOISE_HCB: u8 = 13;
const INTENSITY_HCB2: u8 = 14;
const INTENSITY_HCB: u8 = 15;

const ONLY_LONG: u8 = 0;
const LONG_START: u8 = 1;
const EIGHT_SHORT: u8 = 2;
const LONG_STOP: u8 = 3;

/// Why a frame cannot be decoded (logged, then concealed).
type Res<T> = std::result::Result<T, &'static str>;

// ---------------------------------------------------------------------------
// Bit reader
// ---------------------------------------------------------------------------

/// MSB-first reader. Past the end it reads zeros; `over` tells.
#[derive(Clone)]
struct Bits<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// The next bits, left-aligned: at least 57 of them are valid.
    #[inline(always)]
    fn peek(&self) -> u64 {
        let byte = self.pos >> 3;
        let word = match self.buf.get(byte..byte + 8) {
            Some(b) => u64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
            None => (0..8).fold(0, |w, i| {
                (w << 8) | u64::from(self.buf.get(byte + i).copied().unwrap_or(0))
            }),
        };
        word << (self.pos & 7)
    }

    /// `n` bits, 1 to 32.
    #[inline(always)]
    fn get(&mut self, n: u32) -> u32 {
        let v = (self.peek() >> (64 - n)) as u32;
        self.pos += n as usize;
        v
    }

    fn flag(&mut self) -> bool {
        self.get(1) != 0
    }

    fn skip(&mut self, n: usize) {
        self.pos += n;
    }

    fn align(&mut self) {
        self.pos = (self.pos + 7) & !7;
    }

    /// Bits left; 0 at or past the end.
    fn left(&self) -> usize {
        (self.buf.len() * 8).saturating_sub(self.pos)
    }

    /// More was read than there is.
    fn over(&self) -> bool {
        self.pos > self.buf.len() * 8
    }
}

// ---------------------------------------------------------------------------
// Codebooks and constant tables
// ---------------------------------------------------------------------------

/// Codewords up to this length take one table lookup.
const FAST_BITS: u32 = 9;

/// A canonical Huffman codebook ready for decoding.
struct Codebook {
    /// By the next [`FAST_BITS`] bits: `symbol << 4 | length`, 0 = longer.
    fast: Vec<u16>,
    /// Per length: one past its last codeword, left-aligned to 32 bits, and
    /// what to add to a codeword of it to index `symbols`.
    limit: [u64; 20],
    offset: [i32; 20],
    symbols: &'static [u16],
}

impl Codebook {
    fn new(book: &Book) -> Self {
        let mut fast = vec![0u16; 1 << FAST_BITS];
        let mut limit = [0u64; 20];
        let mut offset = [0i32; 20];
        let (mut code, mut index) = (0u32, 0usize);
        for len in 1..=19u32 {
            code <<= 1;
            let count = book.counts.get(len as usize - 1).copied().unwrap_or(0);
            offset[len as usize] = index as i32 - code as i32;
            for _ in 0..count {
                if len <= FAST_BITS {
                    let first = (code as usize) << (FAST_BITS - len);
                    let entry = book.symbols[index] << 4 | len as u16;
                    fast[first..first + (1 << (FAST_BITS - len))].fill(entry);
                }
                code += 1;
                index += 1;
            }
            limit[len as usize] = u64::from(code) << (32 - len);
        }
        Self {
            fast,
            limit,
            offset,
            symbols: book.symbols,
        }
    }

    /// Symbol and length of the codeword `word` (left-aligned) starts with.
    #[inline(always)]
    fn lookup(&self, word: u64) -> (usize, u32) {
        let entry = self.fast[(word >> (64 - FAST_BITS)) as usize];
        if entry != 0 {
            return (usize::from(entry >> 4), u32::from(entry & 15));
        }
        self.lookup_long(word)
    }

    #[cold]
    fn lookup_long(&self, word: u64) -> (usize, u32) {
        let top = word >> 32;
        // The codebooks are complete: some length always matches.
        let len = (FAST_BITS + 1..19)
            .find(|&l| top < self.limit[l as usize])
            .unwrap_or(19);
        let code = (word >> (64 - len)) as i32;
        let index = (code + self.offset[len as usize]).max(0) as usize;
        let last = self.symbols.len() - 1;
        (usize::from(self.symbols[index.min(last)]), len)
    }
}

/// A spectral codebook with its symbols unpacked.
struct Spectral {
    book: Codebook,
    values: Vec<[i8; 4]>,
}

struct Tables {
    spectral: Vec<Spectral>,
    scalefactor: Codebook,
    /// `x^(4/3)`.
    pow43: Vec<f32>,
    /// Rising window halves, long and short, by `window_shape` (sine, KBD).
    long: [Vec<f32>; 2],
    short: [Vec<f32>; 2],
    /// TNS reflection coefficients by resolution (3, 4 bits) and value + 8.
    tns: [[f32; 16]; 2],
}

fn sine_window(n: usize) -> Vec<f32> {
    let step = std::f64::consts::PI / (2 * n) as f64;
    (0..n)
        .map(|i| ((i as f64 + 0.5) * step).sin() as f32)
        .collect()
}

/// Kaiser-Bessel derived window (4.6.11.3.2): the root of the running sum of
/// the Kaiser kernel over its total.
fn kbd_window(n: usize, alpha: f64) -> Vec<f32> {
    let bessel = |x: f64| {
        let (mut sum, mut term, mut k) = (1.0, 1.0, 1.0);
        while term > 1e-14 * sum {
            term *= (x / (2.0 * k)) * (x / (2.0 * k));
            sum += term;
            k += 1.0;
        }
        sum
    };
    let half = n as f64 / 2.0;
    let kernel: Vec<f64> = (0..=n)
        .map(|i| {
            let r = (i as f64 - half) / half;
            bessel(std::f64::consts::PI * alpha * (1.0 - r * r).max(0.0).sqrt())
        })
        .collect();
    let total: f64 = kernel.iter().sum();
    let mut sum = 0.0;
    kernel[..n]
        .iter()
        .map(|w| {
            sum += w;
            (sum / total).sqrt() as f32
        })
        .collect()
}

/// How a codebook packs its values: values per codeword, base, lowest value.
/// A base of 0 up means unsigned: sign bits follow the codeword.
fn packing(codebook: usize) -> (usize, usize, i8) {
    match codebook {
        1 | 2 => (4, 3, -1),
        3 | 4 => (4, 3, 0),
        5 | 6 => (2, 9, -4),
        7 | 8 => (2, 8, 0),
        9 | 10 => (2, 13, 0),
        _ => (2, 17, 0),
    }
}

fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let spectral = tables::SPECTRAL
            .iter()
            .enumerate()
            .map(|(i, book)| {
                let (n, base, low) = packing(i + 1);
                let values = (0..book.symbols.len())
                    .map(|symbol| {
                        let mut v = [0i8; 4];
                        let mut rest = symbol;
                        for x in v[..n].iter_mut().rev() {
                            *x = (rest % base) as i8 + low;
                            rest /= base;
                        }
                        v
                    })
                    .collect();
                Spectral {
                    book: Codebook::new(book),
                    values,
                }
            })
            .collect();
        let tns = [3u32, 4].map(|bits| {
            std::array::from_fn(|i| {
                let v = i as f64 - 8.0;
                let half = f64::from(1u32 << (bits - 1));
                let step = if v >= 0.0 { half - 0.5 } else { half + 0.5 };
                (v * std::f64::consts::FRAC_PI_2 / step).sin() as f32
            })
        });
        Tables {
            spectral,
            scalefactor: Codebook::new(&tables::SCALEFACTOR),
            pow43: (0..POW43_LEN)
                .map(|i| (i as f64).powf(4.0 / 3.0) as f32)
                .collect(),
            long: [sine_window(FRAME), kbd_window(FRAME, 4.0)],
            short: [sine_window(SHORT), kbd_window(SHORT, 6.0)],
            tns,
        }
    })
}

// ---------------------------------------------------------------------------
// Stream configuration
// ---------------------------------------------------------------------------

/// Program config element: which element sits where.
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct ProgramConfig {
    /// (is a channel pair, instance tag), from the centre outwards.
    front: Vec<(bool, u8)>,
    side: Vec<(bool, u8)>,
    back: Vec<(bool, u8)>,
    lfe: Vec<u8>,
}

impl ProgramConfig {
    /// `program_config_element()` after its id (4.4.1.1).
    fn parse(br: &mut Bits) -> Res<Self> {
        br.skip(4 + 2 + 4); // tag, object type, sampling frequency index
        let front = br.get(4);
        let side = br.get(4);
        let back = br.get(4);
        let lfe = br.get(2);
        let assoc = br.get(3) as usize;
        let coupling = br.get(4) as usize;
        for mixdown_bits in [4, 4, 3] {
            if br.flag() {
                br.skip(mixdown_bits);
            }
        }
        let mut list =
            |n: u32| -> Vec<(bool, u8)> { (0..n).map(|_| (br.flag(), br.get(4) as u8)).collect() };
        let (front, side, back) = (list(front), list(side), list(back));
        let lfe = (0..lfe).map(|_| br.get(4) as u8).collect();
        br.skip(assoc * 4 + coupling * 5);
        br.align();
        let comment = br.get(8) as usize;
        br.skip(comment * 8);
        if br.over() {
            return Err("truncated program config");
        }
        Ok(Self {
            front,
            side,
            back,
            lfe,
        })
    }
}

/// What the container (AudioSpecificConfig) or the last ADTS header says.
#[derive(Clone, Debug)]
struct Config {
    sample_rate: u32,
    /// Index into [`BANDS`].
    rate_index: usize,
    /// `channelConfiguration`; 0 = a program config element.
    channel_config: u8,
    program: Option<ProgramConfig>,
    /// HE-AAC, or expressly not; `None`: the stream may still turn out to be.
    replicated: Option<bool>,
    /// HE-AAC v2: stereo out of one channel.
    parametric: bool,
}

/// The sampling frequency index whose tables an arbitrary rate uses
/// (4.5.1.1, Table 4.82).
fn rate_index_for(rate: u32) -> usize {
    const LOWEST: [u32; 11] = [
        92_017, 75_132, 55_426, 46_009, 37_566, 27_713, 23_004, 18_783, 13_856, 11_502, 9_391,
    ];
    LOWEST.iter().position(|&l| rate >= l).unwrap_or(11)
}

impl Config {
    fn new(sample_rate: u32, channel_config: u8) -> Self {
        Self {
            sample_rate,
            rate_index: rate_index_for(sample_rate),
            channel_config,
            program: None,
            replicated: None,
            parametric: false,
        }
    }

    /// `AudioSpecificConfig()` (1.6.2.1).
    fn parse(asc: &[u8]) -> Res<Self> {
        fn object_type(br: &mut Bits) -> u32 {
            match br.get(5) {
                31 => 32 + br.get(6),
                t => t,
            }
        }
        fn frequency(br: &mut Bits) -> Res<u32> {
            match br.get(4) {
                15 => Ok(br.get(24)),
                i => RATES.get(i as usize).copied().ok_or("reserved sample rate"),
            }
        }
        let mut br = Bits::new(asc);
        let mut kind = object_type(&mut br);
        let rate = frequency(&mut br)?;
        let channel_config = br.get(4) as u8;
        // Explicit HE-AAC (5: SBR, 29: SBR and PS): the output rate and the
        // core's own type follow; the rate read above is the core's.
        let (replicated, parametric) = (kind == 5 || kind == 29, kind == 29);
        if replicated {
            frequency(&mut br)?;
            kind = object_type(&mut br);
        }
        if kind != 2 {
            return Err("not AAC-LC");
        }
        if br.flag() {
            return Err("960-sample frames");
        }
        if br.flag() {
            br.skip(14); // coreCoderDelay
        }
        br.skip(1); // extensionFlag
        if rate == 0 || rate > 96_000 {
            return Err("bad sample rate");
        }
        if br.over() {
            return Err("truncated configuration");
        }
        let mut config = Self::new(rate, channel_config);
        if channel_config == 0 && br.left() > 0 {
            // Missing or damaged, the stream may still carry its own.
            config.program = ProgramConfig::parse(&mut br).ok();
        }
        (config.replicated, config.parametric) = (replicated.then_some(true), parametric);
        // Or in a way that decoders of AAC-LC take for padding.
        while !replicated && br.left() >= 16 {
            if br.clone().get(11) != 0x2B7 {
                br.skip(1);
                continue;
            }
            br.skip(11);
            if object_type(&mut br) == 5 {
                let on = br.flag();
                config.replicated = Some(on);
                if on && frequency(&mut br).is_ok() && br.left() >= 12 {
                    config.parametric = br.get(11) == 0x548 && br.flag();
                }
            }
            break;
        }
        Ok(config)
    }
}

/// `adts_fixed_header()` and `adts_variable_header()`.
struct AdtsHeader {
    header_len: usize,
    frame_len: usize,
    rate_index: usize,
    channel_config: u8,
    object_type: u8,
    blocks: usize,
    crc: bool,
}

impl AdtsHeader {
    /// The header at the start of `b`, if this is a whole ADTS frame. A raw
    /// data block never looks like one: it would begin with its end marker.
    fn parse(b: &[u8]) -> Option<Self> {
        let h = b.get(..7)?;
        if h[0] != 0xFF || h[1] & 0xF6 != 0xF0 {
            return None;
        }
        let crc = h[1] & 1 == 0;
        let blocks = usize::from(h[6] & 3) + 1;
        // With a CRC, several blocks also get a table of their positions.
        let header_len = 7 + if crc { 2 * blocks } else { 0 };
        let frame_len =
            usize::from(h[3] & 3) << 11 | usize::from(h[4]) << 3 | usize::from(h[5] >> 5);
        let rate_index = usize::from(h[2] >> 2 & 15);
        (rate_index < RATES.len() && frame_len > header_len && frame_len <= b.len()).then_some(
            Self {
                header_len,
                frame_len,
                rate_index,
                channel_config: (h[2] & 1) << 2 | h[3] >> 6,
                object_type: (h[2] >> 6) + 1,
                blocks,
                crc,
            },
        )
    }
}

// ---------------------------------------------------------------------------
// Channel layout
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Element {
    Single,
    Pair,
    Lfe,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Centre,
    Left,
    Right,
    Front,
    /// Between the centre and the front pair.
    Wide,
    Side,
    Back,
    BackCentre,
    Lfe,
    Unused,
}

/// The elements of a frame in order, with their instance tags.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Elements {
    list: [(Element, u8); MAX_CHANNELS],
    len: usize,
}

impl Elements {
    const NONE: Self = Self {
        list: [(Element::Single, 0); MAX_CHANNELS],
        len: 0,
    };

    fn as_slice(&self) -> &[(Element, u8)] {
        &self.list[..self.len]
    }

    /// The elements of a `channelConfiguration` (Table 1.19).
    fn of_config(config: u8) -> Self {
        use Element::{Lfe, Pair, Single};
        let list: &[Element] = match config {
            1 => &[Single],
            2 => &[Pair],
            3 => &[Single, Pair],
            4 => &[Single, Pair, Single],
            5 => &[Single, Pair, Pair],
            6 => &[Single, Pair, Pair, Lfe],
            7 | 12 => &[Single, Pair, Pair, Pair, Lfe],
            11 => &[Single, Pair, Pair, Single, Lfe],
            _ => &[],
        };
        let mut e = Self::NONE;
        for (slot, kind) in e.list.iter_mut().zip(list) {
            slot.0 = *kind;
        }
        e.len = list.len();
        e
    }

    /// The same speakers (instance tags do not matter).
    fn same_kinds(&self, other: &Self) -> bool {
        self.len == other.len
            && self
                .as_slice()
                .iter()
                .zip(other.as_slice())
                .all(|(a, b)| a.0 == b.0)
    }
}

/// Speakers by element order, as every `channelConfiguration` lists them:
/// centre, front pair, surrounds, centre surround, LFE. Configuration 7 is
/// formally "front wide", but the files using it are ordinary 7.1.
fn roles_by_order(elements: &[(Element, u8)]) -> Vec<Role> {
    let pairs = elements.iter().any(|e| e.0 == Element::Pair);
    let singles = elements.iter().filter(|e| e.0 == Element::Single).count();
    // Two separate channels alone (dual mono) are a stereo pair.
    let single_roles: &[Role] = if !pairs && singles == 2 {
        &[Role::Left, Role::Right]
    } else {
        &[Role::Centre, Role::BackCentre]
    };
    let pair_roles = [Role::Front, Role::Side, Role::Back];
    let (mut single, mut pair, mut lfe) = (0, 0, 0);
    elements
        .iter()
        .map(|(kind, _)| {
            let (roles, n): (&[Role], &mut usize) = match kind {
                Element::Single => (single_roles, &mut single),
                Element::Pair => (&pair_roles, &mut pair),
                Element::Lfe => (&[Role::Lfe], &mut lfe),
            };
            *n += 1;
            roles.get(*n - 1).copied().unwrap_or(Role::Unused)
        })
        .collect()
}

/// Speakers from a program config element; `None` when it does not describe
/// these elements.
fn roles_by_program(elements: &[(Element, u8)], program: &ProgramConfig) -> Option<Vec<Role>> {
    let pairs = |list: &[(bool, u8)]| list.iter().filter(|e| e.0).count();
    let (front_pairs, side_pairs) = (pairs(&program.front), pairs(&program.side));
    let front_singles = program.front.len() - front_pairs;
    // How many elements of the same kind come before `at` in its list.
    let nth = |list: &[(bool, u8)], at: usize| {
        let kind = list[at].0;
        list[..at].iter().filter(|e| e.0 == kind).count()
    };
    elements
        .iter()
        .map(|&(kind, tag)| {
            if kind == Element::Lfe {
                let at = program.lfe.iter().position(|&t| t == tag)?;
                return Some(if at == 0 { Role::Lfe } else { Role::Unused });
            }
            let wanted = (kind == Element::Pair, tag);
            let find = |list: &[(bool, u8)]| list.iter().position(|&e| e == wanted);
            let role = if let Some(at) = find(&program.front) {
                match (wanted.0, nth(&program.front, at)) {
                    (true, n) if n + 1 == front_pairs => Role::Front,
                    (true, _) => Role::Wide,
                    (false, 0) if front_pairs == 0 && front_singles == 2 => Role::Left,
                    (false, 1) if front_pairs == 0 && front_singles == 2 => Role::Right,
                    (false, 0) => Role::Centre,
                    _ => Role::Unused,
                }
            } else if let Some(at) = find(&program.side) {
                match (wanted.0, nth(&program.side, at)) {
                    (true, 0) => Role::Side,
                    _ => Role::Unused,
                }
            } else {
                let at = find(&program.back)?;
                match (wanted.0, nth(&program.back, at) + side_pairs) {
                    // Two surround pairs both called "back": sides first.
                    (true, 0) if pairs(&program.back) > 1 => Role::Side,
                    (true, 0 | 1) => Role::Back,
                    (false, _) if nth(&program.back, at) == 0 => Role::BackCentre,
                    _ => Role::Unused,
                }
            };
            Some(role)
        })
        .collect()
}

/// Where the decoded channels go in the output.
#[derive(Clone, Debug, Default, PartialEq)]
struct Layout {
    channels: usize,
    /// (decoded channel, output slot, gain).
    routes: Vec<(usize, usize, f32)>,
}

impl Layout {
    fn new(elements: &[(Element, u8)], program: Option<&ProgramConfig>) -> Self {
        const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
        let roles = program
            .and_then(|p| roles_by_program(elements, p))
            .unwrap_or_else(|| roles_by_order(elements));
        let has = |r: Role| roles.contains(&r);
        let surround = has(Role::Side) || has(Role::Back);
        let front = has(Role::Front) || has(Role::Left) || has(Role::Wide);
        // The count-based layouts of `mix::layout`, by output slot.
        let (fl, fr, fc) = (0, 1, 2);
        let mut lfe = 3;
        let (mut side, mut back, mut back_centre) = ((4, 5), (4, 5), None);
        let channels = if has(Role::Side) && has(Role::Back) {
            side = (6, 7);
            8
        } else if surround && has(Role::BackCentre) {
            side = (5, 6);
            back = side;
            back_centre = Some(4);
            7
        } else if has(Role::Lfe) {
            6
        } else if surround || has(Role::BackCentre) {
            lfe = usize::MAX; // there is none
            if has(Role::Centre) || !surround {
                (side, back) = ((3, 4), (3, 4));
                5
            } else {
                (side, back) = ((2, 3), (2, 3));
                4
            }
        } else if front {
            if has(Role::Centre) || has(Role::Wide) {
                3
            } else {
                2
            }
        } else {
            1
        };
        let mut routes = Vec::new();
        let mut source = 0;
        for (role, element) in roles.iter().zip(elements) {
            let (l, r) = (source, source + 1);
            source += if element.0 == Element::Pair { 2 } else { 1 };
            match role {
                Role::Centre if channels == 1 => routes.push((l, 0, 1.0)),
                Role::Centre => routes.push((l, fc, 1.0)),
                Role::Left => routes.push((l, fl, 1.0)),
                Role::Right => routes.push((l, fr, 1.0)),
                Role::Front => routes.extend([(l, fl, 1.0), (r, fr, 1.0)]),
                Role::Wide => {
                    routes.extend([(l, fl, K), (r, fr, K)]);
                    if channels != 4 {
                        routes.extend([(l, fc, K), (r, fc, K)]);
                    }
                }
                Role::Side => routes.extend([(l, side.0, 1.0), (r, side.1, 1.0)]),
                Role::Back => routes.extend([(l, back.0, 1.0), (r, back.1, 1.0)]),
                Role::BackCentre => match back_centre {
                    Some(slot) => routes.push((l, slot, 1.0)),
                    None => routes.extend([(l, back.0, K), (l, back.1, K)]),
                },
                Role::Lfe => routes.push((l, lfe, 1.0)),
                Role::Unused => {}
            }
        }
        Self { channels, routes }
    }
}

// ---------------------------------------------------------------------------
// Individual channel stream
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct TnsFilter {
    /// Bands it covers, counted down from the previous filter.
    length: u8,
    order: u8,
    backwards: bool,
    /// Reflection coefficients.
    coef: [f32; TNS_MAX_ORDER],
}

/// `ics_info()`: windows and their grouping.
#[derive(Clone, Copy)]
struct WindowInfo {
    sequence: u8,
    /// Shape of the falling half (and of every short window but the first
    /// one's rise).
    shape: usize,
    max_sfb: usize,
    groups: usize,
    /// Windows per group.
    group_len: [usize; MAX_GROUPS],
}

impl WindowInfo {
    const LONG: Self = Self {
        sequence: ONLY_LONG,
        shape: 0,
        max_sfb: 0,
        groups: 1,
        group_len: [1; MAX_GROUPS],
    };

    fn is_short(&self) -> bool {
        self.sequence == EIGHT_SHORT
    }

    /// Band edges within one window.
    fn edges(&self, bands: &'static Bands) -> &'static [u16] {
        if self.is_short() {
            bands.short
        } else {
            bands.long
        }
    }

    fn parse(br: &mut Bits, bands: &'static Bands) -> Res<Self> {
        let mut info = Self::LONG;
        br.skip(1); // reserved
        info.sequence = br.get(2) as u8;
        info.shape = br.get(1) as usize;
        if info.is_short() {
            info.max_sfb = br.get(4) as usize;
            let grouping = br.get(7);
            info.groups = 0;
            for w in 0..8 {
                // Bit 6 - (w - 1): window w joins the group before it.
                if w > 0 && grouping >> (7 - w) & 1 != 0 {
                    info.group_len[info.groups - 1] += 1;
                } else {
                    info.groups += 1;
                }
            }
        } else {
            info.max_sfb = br.get(6) as usize;
            if br.flag() {
                return Err("prediction in AAC-LC");
            }
        }
        if info.max_sfb >= info.edges(bands).len() {
            return Err("too many scalefactor bands");
        }
        Ok(info)
    }
}

/// One channel: the frame being decoded and what the next one needs.
struct Channel {
    info: WindowInfo,
    /// Codebook and scalefactor (or intensity position, or noise energy) by
    /// group and band.
    codebook: [[u8; MAX_SFB]; MAX_GROUPS],
    scale: [[i16; MAX_SFB]; MAX_GROUPS],
    tns: [[TnsFilter; 3]; 8],
    tns_filters: [u8; 8],
    /// Quantised and dequantised lines; short window `w` starts at 128 `w`.
    quant: [i16; FRAME],
    lines: [f32; FRAME],
    /// Windowed tail of the previous frame, and the shape it ended with.
    overlap: [f32; FRAME],
    shape: usize,
    out: [f32; FRAME],
}

impl Channel {
    fn new() -> Box<Self> {
        Box::new(Self {
            info: WindowInfo::LONG,
            codebook: [[0; MAX_SFB]; MAX_GROUPS],
            scale: [[0; MAX_SFB]; MAX_GROUPS],
            tns: [[TnsFilter::default(); 3]; 8],
            tns_filters: [0; 8],
            quant: [0; FRAME],
            lines: [0.0; FRAME],
            overlap: [0.0; FRAME],
            shape: 0,
            out: [0.0; FRAME],
        })
    }

    /// `individual_channel_stream()`; `common` is a channel pair's shared
    /// window info.
    fn parse(
        &mut self,
        br: &mut Bits,
        t: &Tables,
        bands: &'static Bands,
        common: Option<&WindowInfo>,
    ) -> Res<()> {
        let global_gain = br.get(8) as i32;
        self.info = match common {
            Some(info) => *info,
            None => WindowInfo::parse(br, bands)?,
        };
        self.parse_sections(br)?;
        self.parse_scalefactors(br, t, global_gain)?;
        let mut pulses = [(0usize, 0i16); 4];
        let mut pulse_count = 0;
        if br.flag() {
            if self.info.is_short() {
                return Err("pulses in short windows");
            }
            pulse_count = br.get(2) as usize + 1;
            let start = br.get(6) as usize;
            if start + 1 >= bands.long.len() {
                return Err("bad pulse position");
            }
            let mut at = usize::from(bands.long[start]);
            for p in &mut pulses[..pulse_count] {
                at += br.get(5) as usize;
                *p = (at, br.get(4) as i16);
            }
            if at >= FRAME {
                return Err("bad pulse position");
            }
        }
        self.tns_filters = [0; 8];
        if br.flag() {
            self.parse_tns(br, t)?;
        }
        if br.flag() {
            return Err("gain control in AAC-LC");
        }
        self.parse_spectrum(br, t, bands)?;
        for &(at, amplitude) in &pulses[..pulse_count] {
            let sfb = bands.long.partition_point(|&e| usize::from(e) <= at) - 1;
            if sfb < self.info.max_sfb && (1..=ESC_HCB).contains(&self.codebook[0][sfb]) {
                let q = &mut self.quant[at];
                *q += if *q > 0 { amplitude } else { -amplitude };
            }
        }
        Ok(())
    }

    fn parse_sections(&mut self, br: &mut Bits) -> Res<()> {
        let bits = if self.info.is_short() { 3 } else { 5 };
        let escape = (1 << bits) - 1;
        let max = self.info.max_sfb;
        for group in &mut self.codebook[..self.info.groups] {
            let mut sfb = 0;
            while sfb < max {
                let codebook = br.get(4) as u8;
                if codebook == RESERVED_HCB {
                    return Err("reserved codebook");
                }
                let mut end = sfb;
                loop {
                    let n = br.get(bits) as usize;
                    end += n;
                    if br.over() {
                        return Err("truncated section data");
                    }
                    if n != escape {
                        break;
                    }
                }
                if end > max {
                    return Err("sections past the last band");
                }
                group[sfb..end].fill(codebook);
                sfb = end;
            }
        }
        Ok(())
    }

    fn parse_scalefactors(&mut self, br: &mut Bits, t: &Tables, global_gain: i32) -> Res<()> {
        let (mut scale, mut noise, mut position) = (global_gain, global_gain - 90, 0);
        let mut first_noise = true;
        for g in 0..self.info.groups {
            for sfb in 0..self.info.max_sfb {
                let codebook = self.codebook[g][sfb];
                self.scale[g][sfb] = match codebook {
                    ZERO_HCB => 0,
                    NOISE_HCB if std::mem::take(&mut first_noise) => {
                        noise += br.get(9) as i32 - 256;
                        noise.clamp(-100, 155) as i16
                    }
                    NOISE_HCB => {
                        noise += scalefactor_delta(br, t);
                        noise.clamp(-100, 155) as i16
                    }
                    INTENSITY_HCB | INTENSITY_HCB2 => {
                        position += scalefactor_delta(br, t);
                        position.clamp(-155, 100) as i16
                    }
                    _ => {
                        scale += scalefactor_delta(br, t);
                        if !(0..=255).contains(&scale) {
                            return Err("scalefactor out of range");
                        }
                        scale as i16
                    }
                };
            }
        }
        Ok(())
    }

    fn parse_tns(&mut self, br: &mut Bits, t: &Tables) -> Res<()> {
        let short = self.info.is_short();
        let (count_bits, length_bits, order_bits) = if short { (1, 4, 3) } else { (2, 6, 5) };
        for w in 0..if short { 8 } else { 1 } {
            let count = br.get(count_bits) as usize;
            self.tns_filters[w] = count as u8;
            if count == 0 {
                continue;
            }
            let resolution = br.get(1);
            for f in &mut self.tns[w][..count] {
                f.length = br.get(length_bits) as u8;
                f.order = br.get(order_bits) as u8;
                if usize::from(f.order) > TNS_MAX_ORDER {
                    return Err("TNS order too high");
                }
                if f.order == 0 {
                    continue;
                }
                f.backwards = br.flag();
                let bits = resolution + 3 - br.get(1);
                for c in &mut f.coef[..usize::from(f.order)] {
                    let v = br.get(bits) as i32;
                    let v = if v >> (bits - 1) != 0 {
                        v - (1 << bits)
                    } else {
                        v
                    };
                    *c = t.tns[resolution as usize][(v + 8) as usize];
                }
            }
        }
        Ok(())
    }

    fn parse_spectrum(&mut self, br: &mut Bits, t: &Tables, bands: &'static Bands) -> Res<()> {
        self.quant.fill(0);
        let edges = self.info.edges(bands);
        let mut first = 0;
        for g in 0..self.info.groups {
            let windows = self.info.group_len[g];
            for sfb in 0..self.info.max_sfb {
                let codebook = usize::from(self.codebook[g][sfb]);
                if !(1..=usize::from(ESC_HCB)).contains(&codebook) {
                    continue;
                }
                let (lo, hi) = (usize::from(edges[sfb]), usize::from(edges[sfb + 1]));
                for w in first..first + windows {
                    let band = &mut self.quant[w * SHORT + lo..w * SHORT + hi];
                    read_band(br, &t.spectral[codebook - 1], codebook, band)?;
                }
                if br.over() {
                    return Err("truncated spectral data");
                }
            }
            first += windows;
        }
        Ok(())
    }

    /// Inverse quantisation, scaling and noise substitution.
    fn dequantise(&mut self, t: &Tables, bands: &'static Bands, random: &mut u32) {
        self.lines.fill(0.0);
        let edges = self.info.edges(bands);
        // The IMDCT's 2 / N (and its sign) and the 16-bit full scale go in
        // here, so the transform's output needs no scaling pass.
        let n = if self.info.is_short() { 256.0 } else { 2048.0 };
        let unit = -2.0 / n / 32768.0f32;
        let mut first = 0;
        for g in 0..self.info.groups {
            let windows = self.info.group_len[g];
            for sfb in 0..self.info.max_sfb {
                let codebook = self.codebook[g][sfb];
                let scale = f32::from(self.scale[g][sfb]);
                let (lo, hi) = (usize::from(edges[sfb]), usize::from(edges[sfb + 1]));
                match codebook {
                    1..=ESC_HCB => {
                        let gain = unit * ((scale - 100.0) * 0.25).exp2();
                        for w in first..first + windows {
                            let range = w * SHORT + lo..w * SHORT + hi;
                            for (x, &q) in
                                self.lines[range.clone()].iter_mut().zip(&self.quant[range])
                            {
                                let v = t.pow43[usize::from(q.unsigned_abs())] * gain;
                                *x = if q < 0 { -v } else { v };
                            }
                        }
                    }
                    NOISE_HCB => {
                        let gain = unit * (scale * 0.25).exp2();
                        for w in first..first + windows {
                            let band = &mut self.lines[w * SHORT + lo..w * SHORT + hi];
                            let mut energy = 0.0f32;
                            for x in band.iter_mut() {
                                *random =
                                    random.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                                *x = *random as i32 as f32;
                                energy += *x * *x;
                            }
                            if energy > 0.0 {
                                let gain = gain / energy.sqrt();
                                band.iter_mut().for_each(|x| *x *= gain);
                            }
                        }
                    }
                    _ => {}
                }
            }
            first += windows;
        }
    }

    /// Temporal noise shaping: the all-pole filters over the spectrum
    /// (4.6.9.3).
    fn apply_tns(&mut self, bands: &'static Bands) {
        let edges = self.info.edges(bands);
        let limit = self.info.max_sfb.min(if self.info.is_short() {
            bands.tns_short
        } else {
            bands.tns_long
        });
        for w in 0..8 {
            let mut bottom = edges.len() - 1;
            for f in &self.tns[w][..usize::from(self.tns_filters[w])] {
                let top = bottom;
                bottom = top.saturating_sub(usize::from(f.length));
                let order = usize::from(f.order);
                let lo = usize::from(edges[bottom.min(limit)]);
                let hi = usize::from(edges[top.min(limit)]);
                if order == 0 || lo >= hi {
                    continue;
                }
                // Reflection to direct-form coefficients.
                let mut lpc = [0.0f32; TNS_MAX_ORDER];
                for m in 0..order {
                    let k = f.coef[m];
                    for i in 0..m.div_ceil(2) {
                        let (a, b) = (lpc[i], lpc[m - 1 - i]);
                        lpc[i] = a + k * b;
                        lpc[m - 1 - i] = b + k * a;
                    }
                    lpc[m] = k;
                }
                let x = &mut self.lines[w * SHORT + lo..w * SHORT + hi];
                let mut state = [0.0f32; TNS_MAX_ORDER];
                let mut step = |x: &mut f32| {
                    let mut y = *x;
                    for i in 0..order {
                        y -= lpc[i] * state[i];
                    }
                    state.copy_within(0..TNS_MAX_ORDER - 1, 1);
                    state[0] = y;
                    *x = y;
                };
                if f.backwards {
                    x.iter_mut().rev().for_each(&mut step);
                } else {
                    x.iter_mut().for_each(&mut step);
                }
            }
        }
    }

    /// IMDCT, windowing and overlap-add of `lines` into `out`.
    fn synthesise(&mut self, t: &Tables, long: &mut Imdct, short: &mut Imdct) {
        const HALF: usize = FRAME / 2;
        let (rise, fall) = (self.shape, self.info.shape);
        self.shape = fall;
        let (out, overlap) = (&mut self.out, &mut self.overlap);
        if self.info.is_short() {
            // The eight windows overlap-added, from SHORT_START on.
            let mut sum = [0.0f32; 9 * SHORT];
            let mut mid = [0.0f32; SHORT];
            let half = SHORT / 2;
            for w in 0..8 {
                short.half(&self.lines[w * SHORT..(w + 1) * SHORT], &mut mid);
                let up = &t.short[if w == 0 { rise } else { fall }];
                let down = &t.short[fall];
                let s = &mut sum[w * SHORT..(w + 2) * SHORT];
                for i in 0..half {
                    s[half - 1 - i] -= mid[i] * up[half - 1 - i];
                    s[half + i] += mid[i] * up[half + i];
                    s[SHORT + i] += mid[half + i] * down[SHORT - 1 - i];
                    s[2 * SHORT - 1 - i] += mid[half + i] * down[i];
                }
            }
            out.copy_from_slice(overlap);
            let (now, next) = sum.split_at(FRAME - SHORT_START);
            for (o, s) in out[SHORT_START..].iter_mut().zip(now) {
                *o += s;
            }
            overlap.fill(0.0);
            overlap[..next.len()].copy_from_slice(next);
            return;
        }
        // The middle half of the transform holds everything: its first half
        // mirrors negated to the left, its second half to the right.
        let mut mid = [0.0f32; FRAME];
        long.half(&self.lines, &mut mid);
        let (left, right) = mid.split_at(HALF);
        if self.info.sequence == LONG_STOP {
            // Flat zero, a short rise, flat one.
            let up = &t.short[rise];
            let half = SHORT / 2;
            out.copy_from_slice(overlap);
            for i in 0..half {
                out[HALF - 1 - i] -= left[i] * up[half - 1 - i];
                out[HALF + i] += left[i] * up[half + i];
            }
            for i in half..HALF {
                out[HALF + i] += left[i];
            }
        } else {
            let up = &t.long[rise];
            for i in 0..HALF {
                out[HALF - 1 - i] = overlap[HALF - 1 - i] - left[i] * up[HALF - 1 - i];
                out[HALF + i] = overlap[HALF + i] + left[i] * up[HALF + i];
            }
        }
        if self.info.sequence == LONG_START {
            // Flat one, a short fall, flat zero.
            let down = &t.short[fall];
            let half = SHORT / 2;
            overlap[..HALF].copy_from_slice(right);
            overlap[HALF..].fill(0.0);
            for i in 0..half {
                let at = HALF - half + i;
                overlap[HALF + half - 1 - i] = right[at] * down[i];
                overlap[at] = right[at] * down[SHORT - 1 - i];
            }
        } else {
            let down = &t.long[fall];
            for i in 0..HALF {
                overlap[i] = right[i] * down[FRAME - 1 - i];
                overlap[FRAME - 1 - i] = right[i] * down[i];
            }
        }
    }
}

fn scalefactor_delta(br: &mut Bits, t: &Tables) -> i32 {
    let (symbol, len) = t.scalefactor.lookup(br.peek());
    br.skip(len as usize);
    symbol as i32 - 60
}

/// The quantised lines of one band of one window.
fn read_band(br: &mut Bits, s: &Spectral, codebook: usize, band: &mut [i16]) -> Res<()> {
    let (per_word, _, low) = packing(codebook);
    let escapes = codebook == usize::from(ESC_HCB);
    for out in band.chunks_exact_mut(per_word) {
        let word = br.peek();
        let (symbol, mut len) = s.book.lookup(word);
        let values = &s.values[symbol];
        for (o, &v) in out.iter_mut().zip(values) {
            *o = i16::from(v);
            if low == 0 && v != 0 {
                // At most 16 codeword and 4 sign bits: all in `word`.
                if word << len >> 63 != 0 {
                    *o = -*o;
                }
                len += 1;
            }
        }
        br.skip(len as usize);
        if escapes {
            for o in out.iter_mut().filter(|o| o.unsigned_abs() == 16) {
                let extra = br.peek().leading_ones();
                if extra > 8 {
                    return Err("escape value too large");
                }
                br.skip(extra as usize + 1);
                let bits = extra + 4;
                let v = (1 << bits | br.get(bits)) as i16;
                *o = if *o < 0 { -v } else { v };
            }
        }
    }
    Ok(())
}

/// M/S and intensity stereo of a channel pair (4.6.8.1, 4.6.8.2).
fn joint_stereo(
    left: &mut Channel,
    right: &mut Channel,
    ms_used: &[[bool; MAX_SFB]; MAX_GROUPS],
    common: bool,
    bands: &'static Bands,
) {
    let edges = right.info.edges(bands);
    let mut first = 0;
    for g in 0..right.info.groups {
        let windows = right.info.group_len[g];
        for sfb in 0..right.info.max_sfb {
            let ms = common && ms_used[g][sfb];
            let codebook = right.codebook[g][sfb];
            let left_codebook = left.codebook[g][sfb];
            let (lo, hi) = (usize::from(edges[sfb]), usize::from(edges[sfb + 1]));
            // Intensity: the left channel scaled. Noise in both channels
            // with M/S set: the same noise at the right channel's level.
            let copied = match codebook {
                INTENSITY_HCB | INTENSITY_HCB2 => {
                    let gain = (-0.25 * f32::from(right.scale[g][sfb])).exp2();
                    let opposite = (codebook == INTENSITY_HCB2) != ms;
                    Some(if opposite { -gain } else { gain })
                }
                NOISE_HCB if ms && left_codebook == NOISE_HCB => {
                    let step = right.scale[g][sfb] - left.scale[g][sfb];
                    Some((0.25 * f32::from(step)).exp2())
                }
                _ => None,
            };
            let mid_side = ms && codebook < NOISE_HCB && left_codebook < NOISE_HCB;
            if copied.is_none() && !mid_side {
                continue;
            }
            for w in first..first + windows {
                let range = w * SHORT + lo..w * SHORT + hi;
                let l = &mut left.lines[range.clone()];
                let r = &mut right.lines[range];
                if let Some(gain) = copied {
                    for (l, r) in l.iter().zip(r) {
                        *r = *l * gain;
                    }
                } else {
                    for (l, r) in l.iter_mut().zip(r) {
                        (*l, *r) = (*l + *r, *l - *r);
                    }
                }
            }
        }
        first += windows;
    }
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

/// AAC-LC decoder for one track.
pub struct AacDecoder {
    config: Config,
    /// The program config element in force (the container's or the stream's).
    program: Option<ProgramConfig>,
    /// Elements the current layout stands for, and that layout.
    elements: Elements,
    layout: Layout,
    /// Other elements than `elements` in the last frame: a second such frame
    /// in a row is a new layout, one alone is damage.
    changed: Option<Elements>,
    channels: Vec<Box<Channel>>,
    /// Coupling channels are read into this and dropped.
    coupling: Box<Channel>,
    /// The output has twice the core's rate.
    doubled: bool,
    /// The frame at hand has data for the upper bands.
    found: bool,
    /// What doubles it, per element (and whether that is a pair).
    sbr: Vec<(bool, Sbr)>,
    long: Imdct,
    short: Imdct,
    random: u32,
    warned: bool,
    /// Blocks of the last packet that decoded.
    decoded: usize,
}

impl std::fmt::Debug for AacDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AacDecoder")
            .field("config", &self.config)
            .field("channels", &self.layout.channels)
            .finish()
    }
}

impl AacDecoder {
    /// `asc` is the AudioSpecificConfig; without one the container's rate
    /// and channel count stand in (and ADTS headers, if any, override them).
    pub fn new(asc: &[u8], sample_rate: u32, channels: u16) -> Result<Self> {
        let config = if asc.is_empty() {
            let rate = match sample_rate {
                1..=96_000 => sample_rate,
                _ => 48_000,
            };
            let channel_config = match channels {
                1..=6 => channels as u8,
                8 => 7,
                _ => 0,
            };
            Config::new(rate, channel_config)
        } else {
            Config::parse(asc).map_err(|e| PlayerError::UnsupportedCodec(format!("Aac: {e}")))?
        };
        Ok(Self {
            program: config.program.clone(),
            doubled: config.replicated == Some(true),
            found: false,
            sbr: Vec::new(),
            config,
            elements: Elements::NONE,
            layout: Layout::default(),
            changed: None,
            channels: Vec::new(),
            coupling: Channel::new(),
            long: Imdct::new(2 * FRAME),
            short: Imdct::new(2 * SHORT),
            random: 0x1234_5678,
            warned: false,
            decoded: 0,
        })
    }

    /// Drop the overlap (call after a seek).
    pub fn reset(&mut self) {
        self.changed = None;
        for c in &mut self.channels {
            c.overlap.fill(0.0);
            c.shape = 0;
        }
        for (_, sbr) in &mut self.sbr {
            sbr.reset();
        }
    }

    /// Nothing in the last packet could be decoded.
    pub fn concealed(&self) -> bool {
        self.decoded == 0
    }

    /// Decode one packet: one raw data block, or whole ADTS frames.
    pub fn decode(&mut self, data: &[u8], pts_secs: f64) -> Result<Vec<AudioFrame>> {
        self.decoded = 0;
        let mut frames = Vec::with_capacity(1);
        let mut rest = data;
        while let Some(h) = AdtsHeader::parse(rest) {
            if h.object_type != 2 {
                return Err(PlayerError::UnsupportedCodec("Aac: not AAC-LC".into()));
            }
            if self.config.rate_index != h.rate_index {
                // Another programme, HE-AAC or not.
                self.doubled = false;
                self.sbr.clear();
            }
            self.config.sample_rate = RATES[h.rate_index];
            self.config.rate_index = h.rate_index;
            self.config.channel_config = h.channel_config;
            let mut br = Bits::new(&rest[h.header_len..h.frame_len]);
            for _ in 0..h.blocks {
                self.decode_block(&mut br, pts_secs, &mut frames);
                if h.crc && h.blocks > 1 {
                    br.skip(16);
                }
            }
            rest = &rest[h.frame_len..];
        }
        if frames.is_empty() {
            self.decode_block(&mut Bits::new(data), pts_secs, &mut frames);
        }
        Ok(frames)
    }

    fn decode_block(&mut self, br: &mut Bits, pts_secs: f64, frames: &mut Vec<AudioFrame>) {
        let pts_secs =
            pts_secs + (frames.len() * FRAME) as f64 / f64::from(self.config.sample_rate);
        let t = tables();
        let mut block = Bits::new(&br.buf[(br.pos / 8).min(br.buf.len())..]);
        let start = br.pos;
        self.found = false;
        let parsed = self.parse_block(&mut block, t);
        br.pos = start + block.pos;
        let decoded = parsed.and_then(|elements| self.adopt(elements));
        self.decoded += usize::from(decoded.is_ok());
        // (Not on the word of a frame that is damaged.)
        self.doubled |= self.found && decoded.is_ok();
        if let Err(why) = decoded {
            if !std::mem::replace(&mut self.warned, true) {
                log::warn!("audio: AAC frame at {pts_secs:.3}s concealed: {why}");
            } else {
                log::debug!("audio: AAC frame at {pts_secs:.3}s concealed: {why}");
            }
            if self.layout.channels == 0 {
                // Nothing decoded yet: silence in the announced layout.
                let elements = Elements::of_config(self.config.channel_config);
                if elements.len == 0 {
                    return;
                }
                self.set_layout(elements);
            }
            // No spectrum: what the previous frame left fades out.
            for (_, sbr) in &mut self.sbr {
                sbr.lost();
            }
            for c in &mut self.channels {
                c.info = WindowInfo {
                    shape: c.shape,
                    ..WindowInfo::LONG
                };
                c.lines.fill(0.0);
            }
        }
        for c in &mut self.channels {
            c.synthesise(t, &mut self.long, &mut self.short);
        }
        // Each channel's sound, in the order they are coded in.
        let (mut planes, mut rate): (Vec<&[f32]>, u32) = (Vec::new(), self.config.sample_rate);
        let mut routes = self.layout.routes.as_slice();
        let mut n = self.layout.channels;
        if self.doubled {
            rate *= 2;
            let mut core = self.channels.iter().map(|c| &c.out[..]);
            for (i, element) in self.elements.as_slice().iter().enumerate() {
                let pair = element.0 == Element::Pair;
                let sbr = replicator(&mut self.sbr, i, pair);
                if self.config.parametric && self.elements.len == 1 {
                    sbr.expect_stereo();
                }
                sbr.run(core.by_ref().take(1 + usize::from(pair)));
            }
            for (pair, sbr) in &self.sbr {
                planes.extend(sbr.out[..1 + usize::from(*pair)].iter().map(Vec::as_slice));
            }
            if let ([(false, sbr)], 1) = (self.sbr.as_slice(), n) {
                if sbr.is_stereo() {
                    planes.push(&sbr.out[1]);
                    routes = &[(0, 0, 1.0), (1, 1, 1.0)];
                    n = 2;
                }
            }
        } else {
            planes.extend(self.channels.iter().map(|c| &c.out[..]));
        }
        let mut samples = vec![0.0f32; planes.first().map_or(0, |p| p.len()) * n];
        for &(source, slot, gain) in routes {
            for (frame, &x) in samples.chunks_exact_mut(n).zip(planes[source]) {
                frame[slot] += x * gain;
            }
        }
        frames.push(AudioFrame {
            pts_secs,
            sample_rate: rate,
            channels: n as u16,
            samples,
        });
    }

    /// `raw_data_block()`: parse every element, leaving each channel's
    /// spectrum ready for [`Channel::synthesise`].
    fn parse_block(&mut self, br: &mut Bits, t: &'static Tables) -> Res<Elements> {
        let bands = &BANDS[self.config.rate_index];
        let mut elements = Elements::NONE;
        let mut used = 0;
        // A stream cut short of its end marker still counts.
        while br.left() >= 3 {
            let element = match br.get(3) {
                0 => Element::Single,
                1 => Element::Pair,
                2 => {
                    self.skip_coupling(br, t, bands)?;
                    continue;
                }
                3 => Element::Lfe,
                4 => {
                    // Data stream element.
                    br.skip(4);
                    let align = br.flag();
                    let mut count = br.get(8) as usize;
                    if count == 255 {
                        count += br.get(8) as usize;
                    }
                    if align {
                        br.align();
                    }
                    br.skip(count * 8);
                    if br.over() {
                        return Err("truncated data element");
                    }
                    continue;
                }
                5 => {
                    let program = ProgramConfig::parse(br)?;
                    if self.program.as_ref() != Some(&program) {
                        self.program = Some(program);
                        // Resolve the layout again.
                        self.elements = Elements::NONE;
                    }
                    continue;
                }
                6 => {
                    // Fill element: padding, dynamic range, SBR.
                    let mut count = br.get(4) as usize;
                    if count == 15 {
                        count += br.get(8) as usize;
                        count -= 1;
                    }
                    let end = br.pos + count * 8;
                    if end > br.buf.len() * 8 {
                        return Err("truncated fill element");
                    }
                    if let Some(&(kind, _)) = elements.as_slice().last() {
                        if kind != Element::Lfe && count > 0 {
                            self.extension(br.clone(), end, elements.len - 1, kind);
                        }
                    }
                    br.pos = end;
                    continue;
                }
                _ => {
                    br.align();
                    break;
                }
            };
            let tag = br.get(4) as u8;
            let width = if element == Element::Pair { 2 } else { 1 };
            if used + width > MAX_CHANNELS {
                return Err("too many channels");
            }
            while self.channels.len() < used + width {
                self.channels.push(Channel::new());
            }
            let (first, rest) = self.channels[used..].split_at_mut(1);
            let first = &mut first[0];
            if element == Element::Pair {
                let second = &mut rest[0];
                let mut ms_used = [[false; MAX_SFB]; MAX_GROUPS];
                let common = br.flag();
                let info = if common {
                    let info = WindowInfo::parse(br, bands)?;
                    match br.get(2) {
                        0 => {}
                        1 => {
                            for group in &mut ms_used[..info.groups] {
                                for used in &mut group[..info.max_sfb] {
                                    *used = br.flag();
                                }
                            }
                        }
                        2 => ms_used = [[true; MAX_SFB]; MAX_GROUPS],
                        _ => return Err("reserved M/S mode"),
                    }
                    Some(info)
                } else {
                    None
                };
                first.parse(br, t, bands, info.as_ref())?;
                second.parse(br, t, bands, info.as_ref())?;
                first.dequantise(t, bands, &mut self.random);
                second.dequantise(t, bands, &mut self.random);
                joint_stereo(first, second, &ms_used, common, bands);
                second.apply_tns(bands);
            } else {
                first.parse(br, t, bands, None)?;
                first.dequantise(t, bands, &mut self.random);
            }
            first.apply_tns(bands);
            elements.list[elements.len] = (element, tag);
            elements.len += 1;
            used += width;
        }
        if br.over() {
            return Err("truncated frame");
        }
        if used == 0 {
            return Err("no channels");
        }
        Ok(elements)
    }

    /// `extension_payload()` of the fill element after element number `at`:
    /// spectral band replication, if that is what it is.
    fn extension(&mut self, mut br: Bits, end: usize, at: usize, kind: Element) {
        const SBR: u32 = 13;
        const SBR_CHECKED: u32 = 14;
        let what = br.get(4);
        let rate = 2 * self.config.sample_rate;
        if !matches!(what, SBR | SBR_CHECKED)
            || self.config.replicated == Some(false)
            || rate > 96_000
        {
            return;
        }
        self.found = true;
        br.buf = &br.buf[..end.div_ceil(8)];
        let sbr = replicator(&mut self.sbr, at, kind == Element::Pair);
        if let Err(why) = sbr.parse(&mut br, what == SBR_CHECKED, rate) {
            log::debug!("audio: HE-AAC frame without its upper bands: {why}");
        }
    }

    /// `coupling_channel_element()`, read only to find its end.
    fn skip_coupling(&mut self, br: &mut Bits, t: &Tables, bands: &'static Bands) -> Res<()> {
        br.skip(4);
        let independent = br.flag();
        let targets = br.get(3) + 1;
        let mut lists = 0;
        for _ in 0..targets {
            lists += 1;
            let pair = br.flag();
            br.skip(4);
            if pair && br.get(2) == 3 {
                lists += 1;
            }
        }
        br.skip(1 + 1 + 2); // domain, gain sign, gain scale
        self.coupling.parse(br, t, bands, None)?;
        for _ in 1..lists {
            if independent || br.flag() {
                scalefactor_delta(br, t);
                continue;
            }
            let info = &self.coupling.info;
            for group in &self.coupling.codebook[..info.groups] {
                for &codebook in &group[..info.max_sfb] {
                    if codebook != ZERO_HCB {
                        scalefactor_delta(br, t);
                    }
                }
            }
        }
        if br.over() {
            return Err("truncated coupling channel");
        }
        Ok(())
    }

    /// Take a well-formed frame's elements as the layout.
    fn adopt(&mut self, elements: Elements) -> Res<()> {
        if elements.same_kinds(&self.elements) {
            self.changed = None;
            return Ok(());
        }
        // A frame that happens to parse with other channels than all the
        // others is damaged; two in a row are a change of programme.
        if self.elements.len > 0 && !self.changed.is_some_and(|c| c.same_kinds(&elements)) {
            self.changed = Some(elements);
            return Err("channels differ from the frame before");
        }
        self.changed = None;
        self.set_layout(elements);
        Ok(())
    }

    fn set_layout(&mut self, elements: Elements) {
        let list = elements.as_slice();
        let program = self
            .program
            .as_ref()
            .filter(|_| self.config.channel_config == 0);
        self.layout = Layout::new(list, program);
        self.elements = elements;
        let width: usize = list
            .iter()
            .map(|e| if e.0 == Element::Pair { 2 } else { 1 })
            .sum();
        self.channels.resize_with(width, Channel::new);
        // Another programme's tail does not belong under this one.
        for c in &mut self.channels {
            c.overlap.fill(0.0);
        }
        self.sbr.truncate(list.len());
        log::debug!("audio: AAC {:?} -> {} channels", list, self.layout.channels);
    }
}

/// What doubles the rate of element number `at`.
fn replicator(all: &mut Vec<(bool, Sbr)>, at: usize, pair: bool) -> &mut Sbr {
    while all.len() <= at {
        all.push((pair, Sbr::new(pair)));
    }
    let (kind, sbr) = &mut all[at];
    if *kind != pair {
        (*kind, *sbr) = (pair, Sbr::new(pair));
    }
    sbr
}
