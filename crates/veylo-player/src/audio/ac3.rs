//! Pure-Rust AC-3 (Dolby Digital) and E-AC-3 (Dolby Digital Plus) decoder.
//!
//! Implements ATSC A/52:2018 and its Annex E (ETSI TS 102 366): syncframe
//! scanning, the AC-3 and E-AC-3 bit stream information, exponent and
//! parametric bit allocation decoding, grouped / symmetric / asymmetric
//! mantissas with dither, coupling, rematrixing, spectral extension,
//! the adaptive hybrid transform (VQ and gain-adaptive quantisation),
//! dynamic range control and the 512 / 2x256 point IMDCT with the
//! Kaiser-Bessel derived window and per-channel overlap-add.
//!
//! The first independent substream is decoded, along with an E-AC-3
//! dependent substream (`strmtyp == 1`, `substreamid == 0`) when it adds
//! rear surrounds (`chanmap` `Lrs/Rrs`) to a 5.1 core for 7.1 output; on a
//! disc that core is plain AC-3.
//! Other dependent extensions (height/wide/object metadata such as Atmos
//! JOC) and additional independent programs are skipped, so a 5.1 core
//! plus unsupported extensions plays as clean 5.1. Enhanced coupling
//! (very rare in practice) is detected and its frame muted.
//!
//! What cannot be decoded keeps its time: the sound before it fades out.
//!
//! Output is interleaved f32 in the WAV / SMPTE order the
//! [`crate::audio::mix::Remixer`] assumes for a channel count:
//! 1 = C; 2 = FL FR; 3 = FL FR FC; 4 = FL FR BL BR; 5 = FL FR FC BL BR;
//! 6 = FL FR FC LFE BL BR; 8 = FL FR FC LFE BL BR SL SR. Layouts that
//! have no exact count-based equivalent (LFE without a centre, a single
//! surround) are widened to the nearest layout with silent slots (a mono
//! surround feeds BL and BR at -3 dB).

// Bitstream and DSP loops walk several per-channel / per-bin arrays in
// lockstep, exactly as the standard's pseudo-code does; indexing reads best.
#![allow(clippy::needless_range_loop)]

use crate::{AudioFrame, Result};

#[path = "ac3_tables.rs"]
mod ac3_tables;
use ac3_tables::*;

const SAMPLE_RATES: [u32; 3] = [48_000, 44_100, 32_000];
const ACMOD_CHANNELS: [usize; 8] = [2, 1, 2, 3, 3, 4, 4, 5];
const EAC3_BLOCKS: [usize; 4] = [1, 2, 3, 6];

const SLOW_DECAY: [i32; 4] = [0x0f, 0x11, 0x13, 0x15];
const FAST_DECAY: [i32; 4] = [0x3f, 0x53, 0x67, 0x7b];
const SLOW_GAIN: [i32; 4] = [0x540, 0x4d8, 0x478, 0x410];
const DB_PER_BIT: [i32; 4] = [0x000, 0x700, 0x900, 0xb00];
const FLOOR: [i32; 8] = [0x2f0, 0x2b0, 0x270, 0x230, 0x1f0, 0x170, 0x0f0, -0x800];
const FAST_GAIN: [i32; 8] = [0x080, 0x100, 0x180, 0x200, 0x280, 0x300, 0x380, 0x400];

const REMATRIX_BANDS: [usize; 5] = [13, 25, 37, 61, 253];
/// TS 102 366 Table E2.16.
const DEFAULT_CPL_BAND_STRUCT: [u8; 18] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 0, 1, 1, 1, 1, 1];
/// TS 102 366 Table E2.15.
const DEFAULT_SPX_BAND_STRUCT: [u8; 17] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 0, 1, 0, 1, 0, 1];
/// Asymmetric mantissa sizes for bap 6..=15 (A/52 Table 7.18).
const QUANT_BITS: [u32; 16] = [0, 0, 0, 0, 0, 0, 5, 6, 7, 8, 9, 10, 11, 12, 14, 16];

const CPL: usize = 0;
/// Coupling pseudo-channel + 5 full-bandwidth channels + LFE.
const MAX_CH: usize = 7;
const N_BANDS: usize = 50;

/// E-AC-3 dependent substream `chanmap` bit assignments (ETSI TS 102 366 Table E.5).
const CHANMAP_LS: u16 = 0x1000;
const CHANMAP_RS: u16 = 0x0800;
const CHANMAP_LRS_RRS: u16 = 0x0200;

const EXP_REUSE: u8 = 0;
const EXP_D45: u8 = 3;
const DBA_REUSE: u8 = 0;
const DBA_NEW: u8 = 1;
const DBA_NONE: u8 = 2;

/// Fixed-point mantissa unit: 1.0 == 2^23 (as A/52 integer decoders use).
const MANT_ONE: f32 = 8_388_608.0;
/// Overall output gain of the synthesis, as a power of two: coefficients are
/// in units of 2^-23 full scale; the half-length IMDCT below has no
/// normalisation, and A/52's synthesis (`pcm = 2 * (x + delay)` with its
/// -2 * IFFT kernel) works out to 2 / 2^23 = 2^-22. Being an exact power of
/// two it is folded into every coefficient's scale ([`exp_scale`]) instead
/// of being applied to the output samples: scaling by 2^k commutes with
/// every float operation after it (the IMDCT, the window, the downmix), so
/// the PCM is bit-identical and a whole pass over the output disappears.
const OUTPUT_GAIN_LOG2: u32 = 22;

type Res<T> = std::result::Result<T, DecodeError>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DecodeError {
    /// The frame is damaged or violates the syntax.
    Invalid(&'static str),
    /// Valid, but uses a tool this decoder does not synthesise.
    Unsupported(&'static str),
}

// ---------------------------------------------------------------------------
// Bit reader
// ---------------------------------------------------------------------------

struct Bits<'a> {
    buf: &'a [u8],
    pos: usize,
    end: usize,
    overread: bool,
}

impl<'a> Bits<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self {
            buf,
            pos: 0,
            end: buf.len() * 8,
            overread: false,
        }
    }

    fn get(&mut self, n: u32) -> u32 {
        debug_assert!(n <= 32);
        if n == 0 {
            return 0;
        }
        if self.pos + n as usize > self.end {
            self.overread = true;
            self.pos = self.end;
            return 0;
        }
        let byte = self.pos >> 3;
        let shift = (self.pos & 7) as u32;
        let w = if byte + 8 <= self.buf.len() {
            u64::from_be_bytes(self.buf[byte..byte + 8].try_into().unwrap_or([0; 8]))
        } else {
            let mut w = 0u64;
            for i in 0..8 {
                w = (w << 8) | u64::from(*self.buf.get(byte + i).unwrap_or(&0));
            }
            w
        };
        self.pos += n as usize;
        ((w << shift) >> (64 - n)) as u32
    }

    fn get1(&mut self) -> bool {
        self.get(1) != 0
    }

    fn sget(&mut self, n: u32) -> i32 {
        let v = self.get(n);
        ((v << (32 - n)) as i32) >> (32 - n)
    }

    fn skip(&mut self, n: usize) {
        if self.pos + n > self.end {
            self.overread = true;
            self.pos = self.end;
        } else {
            self.pos += n;
        }
    }
}

/// Bits of one block's start position in `blkstrtinfo` (E2.3.2.27):
/// 4 + ceil(log2(words per frame)).
fn block_start_bits(frame_words: usize) -> usize {
    4 + frame_words.max(1).next_power_of_two().trailing_zeros() as usize
}

// ---------------------------------------------------------------------------
// CRC-16 (x^16 + x^15 + x^2 + 1), as used by crc1 / crc2.
// ---------------------------------------------------------------------------

/// Byte-at-a-time table for [`crc16`] (MSB first, polynomial 0x8005).
const CRC16_TABLE: [u16; 256] = {
    let mut table = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            crc = if crc & 0x8000 != 0 {
                (crc << 1) ^ 0x8005
            } else {
                crc << 1
            };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn crc16(data: &[u8]) -> u16 {
    data.iter().fold(0u16, |crc, &b| {
        (crc << 8) ^ CRC16_TABLE[usize::from((crc >> 8) as u8 ^ b)]
    })
}

// ---------------------------------------------------------------------------
// Syncframe header (syncinfo + bsi)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
struct FrameHeader {
    eac3: bool,
    bsid: u8,
    /// E-AC-3 `strmtyp`: 0 independent, 1 dependent, 2 AC-3 convert.
    /// Plain AC-3 is reported as 2 (it never carries the converter fields).
    strmtyp: u8,
    substreamid: u8,
    frame_size: usize,
    /// Rate index into the bit allocation tables (fscod, or fscod2).
    sr_code: usize,
    sr_shift: u32,
    sample_rate: u32,
    num_blocks: usize,
    acmod: u8,
    lfe_on: bool,
}

impl FrameHeader {
    /// Not an extension of the frame before it, nor another programme.
    fn plays_by_itself(&self) -> bool {
        self.strmtyp != 1 && self.substreamid == 0
    }

    fn channels(&self) -> usize {
        ACMOD_CHANNELS[self.acmod as usize] + usize::from(self.lfe_on)
    }

    /// What the state between two frames belongs to.
    fn layout(&self) -> (u8, bool, u32) {
        (self.acmod, self.lfe_on, self.sample_rate)
    }
}

/// Peek the frame size and type without parsing the whole bsi.
fn peek_header(b: &[u8]) -> Option<FrameHeader> {
    if b.len() < 7 || b[0] != 0x0B || b[1] != 0x77 {
        return None;
    }
    let bsid = b[5] >> 3;
    let mut h = FrameHeader {
        bsid,
        ..Default::default()
    };
    if bsid <= 10 {
        let fscod = (b[4] >> 6) as usize;
        let frmsizecod = (b[4] & 0x3f) as usize;
        if fscod == 3 || frmsizecod > 37 {
            return None;
        }
        h.sr_code = fscod;
        h.sr_shift = u32::from(bsid.max(8) - 8);
        h.sample_rate = SAMPLE_RATES[fscod] >> h.sr_shift;
        h.frame_size = FRAME_SIZE_WORDS[frmsizecod][fscod] as usize * 2;
        h.num_blocks = 6;
        h.strmtyp = 2;
        let mut br = Bits::new(&b[6..]);
        h.acmod = br.get(3) as u8;
        if h.acmod == 2 {
            br.skip(2);
        } else {
            if h.acmod & 1 != 0 && h.acmod != 1 {
                br.skip(2);
            }
            if h.acmod & 4 != 0 {
                br.skip(2);
            }
        }
        h.lfe_on = br.get1();
    } else if bsid <= 16 {
        h.eac3 = true;
        h.strmtyp = b[2] >> 6;
        if h.strmtyp == 3 {
            return None;
        }
        h.substreamid = (b[2] >> 3) & 7;
        h.frame_size = (((usize::from(b[2] & 7) << 8) | usize::from(b[3])) + 1) * 2;
        let fscod = (b[4] >> 6) as usize;
        let x = ((b[4] >> 4) & 3) as usize;
        if fscod == 3 {
            if x == 3 {
                return None;
            }
            h.sr_code = x;
            h.sr_shift = 1;
            h.sample_rate = SAMPLE_RATES[x] / 2;
            h.num_blocks = 6;
        } else {
            h.sr_code = fscod;
            h.sample_rate = SAMPLE_RATES[fscod];
            h.num_blocks = EAC3_BLOCKS[x];
        }
        h.acmod = (b[4] >> 1) & 7;
        h.lfe_on = b[4] & 1 != 0;
        if h.frame_size < 7 {
            return None;
        }
    } else {
        return None;
    }
    Some(h)
}

/// A syncframe as a container cuts it out of a stream.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct FrameInfo {
    pub eac3: bool,
    /// Bytes, and samples of each channel: none for more channels of the
    /// frame before it, which it goes with.
    pub size: usize,
    pub samples: u32,
    pub sample_rate: u32,
    pub channels: u16,
}

pub(crate) fn frame_info(data: &[u8]) -> Option<FrameInfo> {
    let h = peek_header(data)?;
    Some(FrameInfo {
        eac3: h.eac3,
        size: h.frame_size,
        samples: if h.plays_by_itself() {
            h.num_blocks as u32 * 256
        } else {
            0
        },
        sample_rate: h.sample_rate,
        channels: h.channels() as u16,
    })
}

/// What a packet of AC-3 / E-AC-3 syncframes holds, told from the headers.
#[cfg(feature = "webos")]
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct PacketInfo {
    /// What the frames are that play by themselves: on a disc AC-3, though
    /// an extension of theirs is E-AC-3 and names the track.
    pub eac3: bool,
    pub sample_rate: u32,
    /// How long it plays.
    pub secs: f64,
}

/// `None` unless `data` is whole syncframes from its first byte to its last.
#[cfg(feature = "webos")]
pub(crate) fn packet_info(data: &[u8]) -> Option<PacketInfo> {
    let first = peek_header(data)?;
    let (mut at, mut blocks) = (0, 0);
    while at < data.len() {
        let h = peek_header(&data[at..])?;
        // Dependent substreams and other programs play along with the first.
        if h.plays_by_itself() {
            if h.eac3 != first.eac3 || h.sample_rate != first.sample_rate {
                return None;
            }
            blocks += h.num_blocks;
        }
        at += h.frame_size;
    }
    (at == data.len() && blocks > 0).then(|| PacketInfo {
        eac3: first.eac3,
        sample_rate: first.sample_rate,
        secs: (blocks * 256) as f64 / f64::from(first.sample_rate),
    })
}

/// The AC-3 frames of a packet without their E-AC-3 extensions.
#[cfg(feature = "webos")]
pub(crate) fn ac3_alone(data: &[u8]) -> Vec<u8> {
    let (mut at, mut alone) = (0, Vec::with_capacity(data.len()));
    while let Some(h) = data.get(at..).and_then(peek_header) {
        let frame = &data[at..data.len().min(at + h.frame_size)];
        if !h.eac3 {
            alone.extend_from_slice(frame);
        }
        at += h.frame_size;
    }
    alone
}

// ---------------------------------------------------------------------------
// IMDCT (A/52 section 7.9.4) via an N/4-point complex FFT
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Cpx {
    re: f32,
    im: f32,
}

pub(super) struct Imdct {
    n: usize,
    tcos: Vec<f32>,
    tsin: Vec<f32>,
    rev: Vec<usize>,
    /// exp(+2*pi*i*k/M) for the M = n/4 point inverse FFT.
    tw: Vec<Cpx>,
    z: Vec<Cpx>,
}

impl Imdct {
    pub(super) fn new(n: usize) -> Self {
        let n4 = n / 4;
        let bits = n4.trailing_zeros();
        let mut tcos = Vec::with_capacity(n4);
        let mut tsin = Vec::with_capacity(n4);
        for i in 0..n4 {
            let a = 2.0 * std::f64::consts::PI * (i as f64 + 0.125) / n as f64;
            tcos.push(-a.cos() as f32);
            tsin.push(-a.sin() as f32);
        }
        let rev = (0..n4)
            .map(|i: usize| i.reverse_bits() >> (usize::BITS - bits))
            .collect();
        let tw = (0..n4 / 2)
            .map(|k| {
                let a = 2.0 * std::f64::consts::PI * k as f64 / n4 as f64;
                Cpx {
                    re: a.cos() as f32,
                    im: a.sin() as f32,
                }
            })
            .collect();
        Self {
            n,
            tcos,
            tsin,
            rev,
            tw,
            z: vec![Cpx::default(); n4],
        }
    }

    fn fft(&mut self) {
        let m = self.z.len();
        let z = &mut self.z;
        let mut len = 2;
        while len <= m {
            let half = len / 2;
            let step = m / len;
            for start in (0..m).step_by(len) {
                for k in 0..half {
                    let w = self.tw[k * step];
                    let a = z[start + k];
                    let b = z[start + k + half];
                    let t = Cpx {
                        re: b.re * w.re - b.im * w.im,
                        im: b.re * w.im + b.im * w.re,
                    };
                    z[start + k] = Cpx {
                        re: a.re + t.re,
                        im: a.im + t.im,
                    };
                    z[start + k + half] = Cpx {
                        re: a.re - t.re,
                        im: a.im - t.im,
                    };
                }
            }
            len <<= 1;
        }
    }

    /// Middle half (n/2 samples) of the n-point IMDCT of `input` (n/2
    /// coefficients): `out[i] = -sum_k X[k] cos(2pi/n (i + n/4 + 1/2 + n/4)(k + 1/2))`.
    pub(super) fn half(&mut self, input: &[f32], out: &mut [f32]) {
        let n2 = self.n / 2;
        let n4 = self.n / 4;
        let n8 = self.n / 8;
        for k in 0..n4 {
            let in1 = input[2 * k];
            let in2 = input[n2 - 1 - 2 * k];
            let (c, s) = (self.tcos[k], self.tsin[k]);
            self.z[self.rev[k]] = Cpx {
                re: in2 * c - in1 * s,
                im: in2 * s + in1 * c,
            };
        }
        self.fft();
        for k in 0..n8 {
            let (i0, i1) = (n8 - k - 1, n8 + k);
            let a = self.z[i0];
            let b = self.z[i1];
            let r0 = a.im * self.tsin[i0] - a.re * self.tcos[i0];
            let im1 = a.im * self.tcos[i0] + a.re * self.tsin[i0];
            let r1 = b.im * self.tsin[i1] - b.re * self.tcos[i1];
            let im0 = b.im * self.tcos[i1] + b.re * self.tsin[i1];
            self.z[i0] = Cpx { re: r0, im: im0 };
            self.z[i1] = Cpx { re: r1, im: im1 };
        }
        for (i, c) in self.z.iter().enumerate() {
            out[2 * i] = c.re;
            out[2 * i + 1] = c.im;
        }
    }
}

/// Rising half (256 taps) of the 512-point KBD window, alpha = 5 (A/52 7.9.4.1).
fn kbd_window() -> [f32; 256] {
    const N: usize = 256;
    let alpha = 5.0 * std::f64::consts::PI / N as f64;
    let alpha2 = alpha * alpha;
    let mut cum = [0.0f64; N];
    let mut sum = 0.0;
    for (i, c) in cum.iter_mut().enumerate() {
        let tmp = (i * (N - i)) as f64 * alpha2;
        let mut bessel = 1.0;
        for j in (1..=50).rev() {
            bessel = bessel * tmp / f64::from(j * j) + 1.0;
        }
        sum += bessel;
        *c = sum;
    }
    sum += 1.0;
    let mut w = [0.0f32; N];
    for i in 0..N {
        w[i] = (cum[i] / sum).sqrt() as f32;
    }
    w
}

// ---------------------------------------------------------------------------
// Dequantisation tables (A/52 7.3)
// ---------------------------------------------------------------------------

struct MantTables {
    b1: [[i32; 3]; 32],
    b2: [[i32; 3]; 128],
    b3: [i32; 8],
    b4: [[i32; 2]; 128],
    b5: [i32; 16],
}

fn sym_dequant(code: i32, levels: i32) -> i32 {
    ((code - (levels >> 1)) << 24) / levels
}

impl MantTables {
    fn new() -> Self {
        let mut t = Self {
            b1: [[0; 3]; 32],
            b2: [[0; 3]; 128],
            b3: [0; 8],
            b4: [[0; 2]; 128],
            b5: [0; 16],
        };
        for i in 0..32i32 {
            t.b1[i as usize] = [
                sym_dequant(i / 9, 3),
                sym_dequant((i % 9) / 3, 3),
                sym_dequant(i % 3, 3),
            ];
        }
        for i in 0..128i32 {
            t.b2[i as usize] = [
                sym_dequant(i / 25, 5),
                sym_dequant((i % 25) / 5, 5),
                sym_dequant(i % 5, 5),
            ];
            t.b4[i as usize] = [sym_dequant(i / 11, 11), sym_dequant(i % 11, 11)];
        }
        for i in 0..7 {
            t.b3[i] = sym_dequant(i as i32, 7);
        }
        for i in 0..15 {
            t.b5[i] = sym_dequant(i as i32, 15);
        }
        t
    }
}

#[derive(Default)]
struct MantGroups {
    b1: usize,
    b1m: [i32; 2],
    b2: usize,
    b2m: [i32; 2],
    b4: usize,
    b4m: i32,
}

// ---------------------------------------------------------------------------
// Decoder state
// ---------------------------------------------------------------------------

/// Counts of coding tools seen (test builds only), to prove coverage.
#[cfg(test)]
#[derive(Debug, Default, Clone, Copy)]
struct ToolStats {
    blocks: usize,
    coupling: usize,
    short_blocks: usize,
    rematrix: usize,
    spx: usize,
    aht: usize,
    dba: usize,
    dither: usize,
}

/// Everything besides the exponents that the bit allocation of one channel
/// depends on.
#[derive(Clone, Copy, PartialEq, Eq)]
struct BitAllocKey {
    start: usize,
    end: usize,
    snr_offset: i32,
    fast_gain: i32,
    uses_aht: bool,
    sdecay: i32,
    fdecay: i32,
    sgain: i32,
    dbknee: i32,
    floor: i32,
    cpl_fleak: i32,
    cpl_sleak: i32,
    dba_mode: u8,
    dba_nsegs: usize,
    dba_offsets: [u8; 8],
    dba_lengths: [u8; 8],
    dba_values: [u8; 8],
}

struct Core {
    #[cfg(test)]
    stats: ToolStats,
    /// The arrangement of the frames so far (coding mode, LFE, rate).
    layout: Option<(u8, bool, u32)>,
    // Frame parameters.
    eac3: bool,
    strmtyp: u8,
    chanmap_exists: bool,
    chanmap: u16,
    num_blocks: usize,
    acmod: u8,
    fbw: usize,
    channels: usize,
    lfe_ch: usize,
    sr_code: usize,
    sr_shift: u32,
    frame_words: usize,

    // Syntax switches (E-AC-3 audfrm; fixed for AC-3).
    snr_offset_strategy: u32,
    block_switch_syntax: bool,
    dither_flag_syntax: bool,
    bit_allocation_syntax: bool,
    fast_gain_syntax: bool,
    dba_syntax: bool,
    skip_syntax: bool,

    cpl_strategy_exists: [bool; 6],
    cpl_in_use: [bool; 6],
    exp_strategy: [[u8; MAX_CH]; 6],
    channel_uses_aht: [bool; MAX_CH],
    spx_atten_code: [i8; MAX_CH],
    first_cpl_leak: bool,
    first_cpl_coords: [bool; MAX_CH],
    first_spx_coords: [bool; MAX_CH],

    block_switch: [bool; MAX_CH],
    dither_flag: [bool; MAX_CH],
    dynrng: [f32; 2],

    // Spectral extension.
    spx_in_use: bool,
    channel_uses_spx: [bool; MAX_CH],
    spx_dst_start: usize,
    spx_src_start: usize,
    spx_dst_end: usize,
    num_spx_bands: usize,
    spx_band_sizes: [usize; 22],
    spx_band_struct: [u8; 17],
    spx_noise_blend: [[f32; 22]; MAX_CH],
    spx_signal_blend: [[f32; 22]; MAX_CH],

    // Coupling.
    channel_in_cpl: [bool; MAX_CH],
    phase_flags_in_use: bool,
    phase_flags: [bool; 22],
    num_cpl_bands: usize,
    cpl_band_sizes: [usize; 22],
    cpl_band_struct: [u8; 18],
    cpl_coords: [[f32; 22]; MAX_CH],

    // Rematrixing.
    num_rematrixing_bands: usize,
    rematrixing_flags: [bool; 4],

    // Exponents and bit allocation.
    start_freq: [usize; MAX_CH],
    end_freq: [usize; MAX_CH],
    num_exp_groups: [usize; MAX_CH],
    dexps: [[u8; 256]; MAX_CH],
    sdecay: i32,
    fdecay: i32,
    sgain: i32,
    dbknee: i32,
    floor: i32,
    cpl_fleak: i32,
    cpl_sleak: i32,
    snr_offset: [i32; MAX_CH],
    fast_gain: [i32; MAX_CH],
    dba_mode: [u8; MAX_CH],
    dba_nsegs: [usize; MAX_CH],
    dba_offsets: [[u8; 8]; MAX_CH],
    dba_lengths: [[u8; 8]; MAX_CH],
    dba_values: [[u8; 8]; MAX_CH],
    psd: [[i32; 256]; MAX_CH],
    band_psd: [[i32; N_BANDS]; MAX_CH],
    mask: [[i32; N_BANDS]; MAX_CH],
    bap: [[u8; 256]; MAX_CH],
    /// What `psd` / `mask` / `bap` of each channel were last computed from
    /// in this syncframe (`None`: stale). Same inputs, same result, so a
    /// block whose exponents are reused and whose parameters did not change
    /// skips the recomputation.
    ba_key: [Option<BitAllocKey>; MAX_CH],

    /// AHT mantissas for all six blocks, decoded in block 0.
    pre_mantissa: [[[i32; 6]; 256]; MAX_CH],
    /// Transform coefficients of the current block (scaled floats).
    coeffs: [[f32; 256]; MAX_CH],

    rng: u32,
    bin_to_band: [u8; 256],
    mant: MantTables,
}

impl Core {
    fn new() -> Box<Self> {
        let mut bin_to_band = [0u8; 256];
        for band in 0..N_BANDS {
            for b in &mut bin_to_band[BAND_START[band] as usize..BAND_START[band + 1] as usize] {
                *b = band as u8;
            }
        }
        for b in &mut bin_to_band[253..] {
            *b = (N_BANDS - 1) as u8;
        }
        Box::new(Self {
            #[cfg(test)]
            stats: ToolStats::default(),
            layout: None,
            eac3: false,
            strmtyp: 0,
            chanmap_exists: false,
            chanmap: 0,
            num_blocks: 6,
            acmod: 2,
            fbw: 2,
            channels: 2,
            lfe_ch: 3,
            sr_code: 0,
            sr_shift: 0,
            frame_words: 0,
            snr_offset_strategy: 2,
            block_switch_syntax: true,
            dither_flag_syntax: true,
            bit_allocation_syntax: true,
            fast_gain_syntax: false,
            dba_syntax: true,
            skip_syntax: true,
            cpl_strategy_exists: [false; 6],
            cpl_in_use: [false; 6],
            exp_strategy: [[0; MAX_CH]; 6],
            channel_uses_aht: [false; MAX_CH],
            spx_atten_code: [-1; MAX_CH],
            first_cpl_leak: false,
            first_cpl_coords: [true; MAX_CH],
            first_spx_coords: [true; MAX_CH],
            block_switch: [false; MAX_CH],
            dither_flag: [false; MAX_CH],
            dynrng: [1.0; 2],
            spx_in_use: false,
            channel_uses_spx: [false; MAX_CH],
            spx_dst_start: 0,
            spx_src_start: 0,
            spx_dst_end: 0,
            num_spx_bands: 0,
            spx_band_sizes: [0; 22],
            spx_band_struct: DEFAULT_SPX_BAND_STRUCT,
            spx_noise_blend: [[0.0; 22]; MAX_CH],
            spx_signal_blend: [[0.0; 22]; MAX_CH],
            channel_in_cpl: [false; MAX_CH],
            phase_flags_in_use: false,
            phase_flags: [false; 22],
            num_cpl_bands: 0,
            cpl_band_sizes: [0; 22],
            cpl_band_struct: DEFAULT_CPL_BAND_STRUCT,
            cpl_coords: [[0.0; 22]; MAX_CH],
            num_rematrixing_bands: 0,
            rematrixing_flags: [false; 4],
            start_freq: [0; MAX_CH],
            end_freq: [0; MAX_CH],
            num_exp_groups: [0; MAX_CH],
            dexps: [[0; 256]; MAX_CH],
            sdecay: SLOW_DECAY[2],
            fdecay: FAST_DECAY[1],
            sgain: SLOW_GAIN[1],
            dbknee: DB_PER_BIT[2],
            floor: FLOOR[7],
            cpl_fleak: 0,
            cpl_sleak: 0,
            snr_offset: [0; MAX_CH],
            fast_gain: [0; MAX_CH],
            dba_mode: [DBA_NONE; MAX_CH],
            dba_nsegs: [0; MAX_CH],
            dba_offsets: [[0; 8]; MAX_CH],
            dba_lengths: [[0; 8]; MAX_CH],
            dba_values: [[0; 8]; MAX_CH],
            psd: [[0; 256]; MAX_CH],
            band_psd: [[0; N_BANDS]; MAX_CH],
            ba_key: [None; MAX_CH],
            mask: [[0; N_BANDS]; MAX_CH],
            bap: [[0; 256]; MAX_CH],
            pre_mantissa: [[[0; 6]; 256]; MAX_CH],
            coeffs: [[0.0; 256]; MAX_CH],
            rng: 0x1234_5678,
            bin_to_band,
            mant: MantTables::new(),
        })
    }

    /// No spectrum in this block.
    fn silence(&mut self) {
        self.coeffs = [[0.0; 256]; MAX_CH];
        self.block_switch = [false; MAX_CH];
    }

    /// Whether frames of `h`'s arrangement begin here. Nothing of another
    /// one is to be left then: coupling and phase flags of a programme that
    /// ended would be read into the next.
    fn begins(&mut self, h: &FrameHeader) -> bool {
        if self.layout == Some(h.layout()) {
            return false;
        }
        if self.layout.is_some() {
            let fresh = Self {
                #[cfg(test)]
                stats: self.stats,
                rng: self.rng,
                ..*Self::new()
            };
            *self = fresh;
        }
        self.layout = Some(h.layout());
        true
    }

    fn next_rand(&mut self) -> u32 {
        // xorshift32
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        x
    }

    // ---- bsi ----------------------------------------------------------------

    /// Parse syncinfo + bsi (and, for E-AC-3, audfrm) and set up the frame.
    fn parse_header(&mut self, br: &mut Bits, h: &FrameHeader) -> Res<()> {
        br.skip(16); // syncword
        self.eac3 = h.eac3;
        // The first block of a frame always computes its bit allocation.
        self.ba_key = [None; MAX_CH];
        self.strmtyp = h.strmtyp;
        self.chanmap_exists = false;
        self.chanmap = 0;
        self.num_blocks = h.num_blocks;
        self.acmod = h.acmod;
        self.sr_code = h.sr_code;
        self.sr_shift = h.sr_shift;
        self.frame_words = h.frame_size / 2;
        let nprog = if h.acmod == 0 { 2 } else { 1 };
        if !h.eac3 {
            br.skip(16 + 2 + 6 + 5 + 3); // crc1 fscod frmsizecod bsid bsmod
            let acmod = br.get(3) as u8;
            if acmod == 2 {
                br.skip(2); // dsurmod
            } else {
                if acmod & 1 != 0 && acmod != 1 {
                    br.skip(2); // cmixlev
                }
                if acmod & 4 != 0 {
                    br.skip(2); // surmixlev
                }
            }
            let lfe_on = br.get1();
            self.set_channels(acmod, lfe_on);
            for _ in 0..nprog {
                br.skip(5); // dialnorm
                if br.get1() {
                    br.skip(8); // compr
                }
                if br.get1() {
                    br.skip(8); // langcod
                }
                if br.get1() {
                    br.skip(7); // mixlevel + roomtyp
                }
            }
            br.skip(2); // copyrightb, origbs
            if h.bsid == 6 {
                if br.get1() {
                    br.skip(14); // xbsi1
                }
                if br.get1() {
                    br.skip(14); // xbsi2
                }
            } else {
                if br.get1() {
                    br.skip(14); // timecod1
                }
                if br.get1() {
                    br.skip(14); // timecod2
                }
            }
            if br.get1() {
                let addbsil = br.get(6) as usize;
                br.skip((addbsil + 1) * 8);
            }
            self.snr_offset_strategy = 2;
            self.block_switch_syntax = true;
            self.dither_flag_syntax = true;
            self.bit_allocation_syntax = true;
            self.fast_gain_syntax = false;
            self.first_cpl_leak = false;
            self.dba_syntax = true;
            self.skip_syntax = true;
            self.channel_uses_aht = [false; MAX_CH];
            return if br.overread {
                Err(DecodeError::Invalid("truncated bsi"))
            } else {
                Ok(())
            };
        }

        // E-AC-3 bsi.
        br.skip(2 + 3 + 11 + 2 + 2); // strmtyp substreamid frmsiz fscod (fscod2|numblkscod)
        let acmod = br.get(3) as u8;
        let lfe_on = br.get1();
        self.set_channels(acmod, lfe_on);
        br.skip(5); // bsid
        for _ in 0..nprog {
            br.skip(5); // dialnorm
            if br.get1() {
                br.skip(8); // compr
            }
        }
        if h.strmtyp == 1 && br.get1() {
            self.chanmap_exists = true;
            self.chanmap = br.get(16) as u16;
        }
        if br.get1() {
            // mixmdate
            if acmod > 2 {
                br.skip(2); // dmixmod
                if acmod & 1 != 0 {
                    br.skip(6); // ltrtcmixlev lorocmixlev
                }
                if acmod & 4 != 0 {
                    br.skip(6); // ltrtsurmixlev lorosurmixlev
                }
            }
            if lfe_on && br.get1() {
                br.skip(5); // lfemixlevcod
            }
            if h.strmtyp == 0 {
                for _ in 0..nprog {
                    if br.get1() {
                        br.skip(6); // pgmscl
                    }
                }
                if br.get1() {
                    br.skip(6); // extpgmscl
                }
                match br.get(2) {
                    1 => br.skip(5),
                    2 => br.skip(12),
                    3 => {
                        let mixdeflen = br.get(5) as usize;
                        br.skip((mixdeflen + 2) * 8);
                    }
                    _ => {}
                }
                if acmod < 2 {
                    for _ in 0..nprog {
                        if br.get1() {
                            br.skip(14); // panmean + paninfo
                        }
                    }
                }
                if br.get1() {
                    // frmmixcfginfoe
                    for _ in 0..h.num_blocks {
                        if h.num_blocks == 1 || br.get1() {
                            br.skip(5);
                        }
                    }
                }
            }
        }
        if br.get1() {
            // infomdate
            br.skip(3 + 2); // bsmod copyrightb origbs
            if acmod == 2 {
                br.skip(4); // dsurmod dheadphonmod
            }
            if acmod >= 6 {
                br.skip(2); // dsurexmod
            }
            for _ in 0..nprog {
                if br.get1() {
                    br.skip(8); // mixlevel roomtyp adconvtyp
                }
            }
            if h.sr_shift == 0 {
                br.skip(1); // sourcefscod
            }
        }
        if h.strmtyp == 0 && h.num_blocks != 6 {
            br.skip(1); // convsync
        }
        if h.strmtyp == 2 && (h.num_blocks == 6 || br.get1()) {
            br.skip(6); // frmsizecod
        }
        if br.get1() {
            let addbsil = br.get(6) as usize;
            br.skip((addbsil + 1) * 8);
        }
        self.parse_audfrm(br)?;
        if br.overread {
            return Err(DecodeError::Invalid("truncated bsi"));
        }
        Ok(())
    }

    fn set_channels(&mut self, acmod: u8, lfe_on: bool) {
        self.acmod = acmod;
        self.fbw = ACMOD_CHANNELS[acmod as usize];
        self.channels = self.fbw + usize::from(lfe_on);
        self.lfe_ch = self.fbw + 1;
        if lfe_on {
            let l = self.lfe_ch;
            self.start_freq[l] = 0;
            self.end_freq[l] = 7;
            self.num_exp_groups[l] = 2;
            self.channel_in_cpl[l] = false;
            self.block_switch[l] = false;
            self.dither_flag[l] = false;
        }
    }

    /// E-AC-3 audio frame element (TS 102 366 E.1.2.3).
    fn parse_audfrm(&mut self, br: &mut Bits) -> Res<()> {
        let nblocks = self.num_blocks;
        let (ac3_expstr, parse_aht) = if nblocks == 6 {
            (br.get1(), br.get1())
        } else {
            (true, false)
        };
        self.snr_offset_strategy = br.get(2);
        let transient = br.get1();
        self.block_switch_syntax = br.get1();
        if !self.block_switch_syntax {
            self.block_switch = [false; MAX_CH];
        }
        self.dither_flag_syntax = br.get1();
        if !self.dither_flag_syntax {
            for ch in 1..=self.fbw {
                self.dither_flag[ch] = true;
            }
        }
        self.dither_flag[CPL] = false;
        self.dither_flag[self.lfe_ch] = false;
        self.bit_allocation_syntax = br.get1();
        if !self.bit_allocation_syntax {
            self.sdecay = SLOW_DECAY[2] >> self.sr_shift;
            self.fdecay = FAST_DECAY[1] >> self.sr_shift;
            self.sgain = SLOW_GAIN[1];
            self.dbknee = DB_PER_BIT[2];
            self.floor = FLOOR[7];
        }
        self.fast_gain_syntax = br.get1();
        self.dba_syntax = br.get1();
        self.skip_syntax = br.get1();
        let spx_atten = br.get1();
        // In force until a block of this frame sends its own (E.1.3.3.7,
        // E.1.3.3.15), whichever the first one is to use them.
        self.spx_band_struct = DEFAULT_SPX_BAND_STRUCT;
        self.cpl_band_struct = DEFAULT_CPL_BAND_STRUCT;

        let mut num_cpl_blocks = 0;
        if self.acmod > 1 {
            for blk in 0..nblocks {
                self.cpl_strategy_exists[blk] = blk == 0 || br.get1();
                self.cpl_in_use[blk] = if self.cpl_strategy_exists[blk] {
                    br.get1()
                } else {
                    self.cpl_in_use[blk - 1]
                };
                num_cpl_blocks += usize::from(self.cpl_in_use[blk]);
            }
        } else {
            self.cpl_in_use = [false; 6];
            self.cpl_strategy_exists = [false; 6];
        }

        if ac3_expstr {
            for blk in 0..nblocks {
                for ch in usize::from(!self.cpl_in_use[blk])..=self.fbw {
                    self.exp_strategy[blk][ch] = br.get(2) as u8;
                }
            }
        } else {
            let first = usize::from(!(self.acmod > 1 && num_cpl_blocks > 0));
            for ch in first..=self.fbw {
                let idx = br.get(5) as usize;
                for blk in 0..6 {
                    self.exp_strategy[blk][ch] = FRM_EXPSTR[idx][blk];
                }
            }
        }
        if self.channels > self.fbw {
            for blk in 0..nblocks {
                self.exp_strategy[blk][self.lfe_ch] = br.get(1) as u8;
            }
        }
        if self.strmtyp == 0 && (nblocks == 6 || br.get1()) {
            br.skip(5 * self.fbw); // convexpstr
        }

        if parse_aht {
            self.channel_uses_aht[CPL] = false;
            for ch in usize::from(num_cpl_blocks != 6)..=self.channels {
                let mut use_aht = true;
                for blk in 1..6 {
                    if self.exp_strategy[blk][ch] != EXP_REUSE
                        || (ch == CPL && self.cpl_strategy_exists[blk])
                    {
                        use_aht = false;
                        break;
                    }
                }
                self.channel_uses_aht[ch] = use_aht && br.get1();
            }
        } else {
            self.channel_uses_aht = [false; MAX_CH];
        }

        if self.snr_offset_strategy == 0 {
            let csnr = (br.get(6) as i32 - 15) << 4;
            let snr = (csnr + br.get(4) as i32) << 2;
            for ch in 0..=self.channels {
                self.snr_offset[ch] = snr;
            }
        }
        if transient {
            for _ in 1..=self.fbw {
                if br.get1() {
                    br.skip(10 + 8); // transprocloc transproclen
                }
            }
        }
        for ch in 1..=self.fbw {
            self.spx_atten_code[ch] = if spx_atten && br.get1() {
                br.get(5) as i8
            } else {
                -1
            };
        }
        if nblocks > 1 && br.get1() {
            br.skip((nblocks - 1) * block_start_bits(self.frame_words));
        }
        for ch in 1..=self.fbw {
            self.first_spx_coords[ch] = true;
            self.first_cpl_coords[ch] = true;
        }
        self.first_cpl_leak = true;
        Ok(())
    }

    // ---- band structures, spectral extension, coupling ---------------------

    /// Returns the number of bands of subbands `start..end` and leaves their
    /// sizes, after reading the banding structure if a new one is there.
    fn band_structure(
        br: &mut Bits,
        eac3: bool,
        start: usize,
        end: usize,
        band_struct: &mut [u8],
        sizes: &mut [usize; 22],
    ) -> usize {
        let n_sub = end - start;
        if !eac3 || br.get1() {
            for sb in 1..n_sub {
                band_struct[start + sb] = br.get(1) as u8;
            }
        }
        let mut n_bands = n_sub;
        let mut bnd = 0;
        sizes[0] = 12;
        for sb in 1..n_sub {
            if band_struct[start + sb] != 0 {
                n_bands -= 1;
                sizes[bnd] += 12;
            } else {
                bnd += 1;
                sizes[bnd] = 12;
            }
        }
        n_bands
    }

    fn spx_strategy(&mut self, br: &mut Bits) -> Res<()> {
        if self.acmod == 1 {
            self.channel_uses_spx[1] = true;
        } else {
            for ch in 1..=self.fbw {
                self.channel_uses_spx[ch] = br.get1();
            }
        }
        let dst_code = br.get(2) as usize;
        let mut start_sb = br.get(3) as usize + 2;
        if start_sb > 7 {
            start_sb += start_sb - 7;
        }
        let mut end_sb = br.get(3) as usize + 5;
        if end_sb > 7 {
            end_sb += end_sb - 7;
        }
        let dst_start = dst_code * 12 + 25;
        let src_start = start_sb * 12 + 25;
        let dst_end = end_sb * 12 + 25;
        if start_sb >= end_sb || dst_start >= src_start {
            return Err(DecodeError::Invalid("bad spectral extension range"));
        }
        self.spx_dst_start = dst_start;
        self.spx_src_start = src_start;
        self.spx_dst_end = dst_end;
        self.num_spx_bands = Self::band_structure(
            br,
            self.eac3,
            start_sb,
            end_sb,
            &mut self.spx_band_struct,
            &mut self.spx_band_sizes,
        );
        Ok(())
    }

    fn spx_coordinates(&mut self, br: &mut Bits) {
        for ch in 1..=self.fbw {
            if !self.channel_uses_spx[ch] {
                self.first_spx_coords[ch] = true;
                continue;
            }
            if self.first_spx_coords[ch] || br.get1() {
                self.first_spx_coords[ch] = false;
                let blend = br.get(5) as f32 / 32.0;
                let master = br.get(2) * 3;
                let mut bin = self.spx_src_start;
                for bnd in 0..self.num_spx_bands {
                    let size = self.spx_band_sizes[bnd];
                    let nratio = ((bin + (size >> 1)) as f32 / self.spx_dst_end as f32 - blend)
                        .clamp(0.0, 1.0);
                    let nblend = (3.0 * nratio).sqrt();
                    let sblend = (1.0 - nratio).sqrt();
                    bin += size;
                    let e = br.get(4);
                    let mut m = br.get(2);
                    if e == 15 {
                        m <<= 1;
                    } else {
                        m += 4;
                    }
                    let shift = 25u32.saturating_sub(e + master);
                    let coord = (m << shift) as f32 / MANT_ONE;
                    self.spx_noise_blend[ch][bnd] = nblend * coord;
                    self.spx_signal_blend[ch][bnd] = sblend * coord;
                }
            }
        }
    }

    fn coupling_strategy(&mut self, br: &mut Bits, blk: usize) -> Res<()> {
        if !self.eac3 {
            self.cpl_in_use[blk] = br.get1();
        }
        if !self.cpl_in_use[blk] {
            for ch in 1..=self.fbw {
                self.channel_in_cpl[ch] = false;
                self.first_cpl_coords[ch] = true;
            }
            self.first_cpl_leak = self.eac3;
            self.phase_flags_in_use = false;
            return Ok(());
        }
        if self.acmod < 2 {
            return Err(DecodeError::Invalid(
                "coupling in a mono or dual-mono stream",
            ));
        }
        if self.eac3 && br.get1() {
            return Err(DecodeError::Unsupported("enhanced coupling"));
        }
        if self.eac3 && self.acmod == 2 {
            self.channel_in_cpl[1] = true;
            self.channel_in_cpl[2] = true;
        } else {
            for ch in 1..=self.fbw {
                self.channel_in_cpl[ch] = br.get1();
            }
        }
        if self.acmod == 2 {
            self.phase_flags_in_use = br.get1();
        }
        let start_sb = br.get(4) as usize;
        let end_sb = if self.spx_in_use {
            self.spx_src_start.saturating_sub(37) / 12
        } else {
            br.get(4) as usize + 3
        };
        if start_sb >= end_sb {
            return Err(DecodeError::Invalid("coupling start >= end"));
        }
        self.start_freq[CPL] = start_sb * 12 + 37;
        self.end_freq[CPL] = end_sb * 12 + 37;
        self.num_cpl_bands = Self::band_structure(
            br,
            self.eac3,
            start_sb,
            end_sb,
            &mut self.cpl_band_struct,
            &mut self.cpl_band_sizes,
        );
        Ok(())
    }

    fn coupling_coordinates(&mut self, br: &mut Bits, blk: usize) -> Res<()> {
        let mut exist = false;
        for ch in 1..=self.fbw {
            if !self.channel_in_cpl[ch] {
                self.first_cpl_coords[ch] = true;
                continue;
            }
            if (self.eac3 && self.first_cpl_coords[ch]) || br.get1() {
                self.first_cpl_coords[ch] = false;
                exist = true;
                let master = 3 * br.get(2);
                for bnd in 0..self.num_cpl_bands {
                    let e = br.get(4);
                    let m = br.get(4) as i32;
                    let c = if e == 15 { m << 22 } else { (m + 16) << 21 };
                    let c = c.checked_shr(e + master).unwrap_or(0);
                    self.cpl_coords[ch][bnd] = c as f32 / MANT_ONE;
                }
            } else if blk == 0 {
                return Err(DecodeError::Invalid(
                    "coupling coordinates missing in block 0",
                ));
            }
        }
        if self.acmod == 2 && exist {
            for bnd in 0..self.num_cpl_bands {
                self.phase_flags[bnd] = self.phase_flags_in_use && br.get1();
            }
        }
        Ok(())
    }

    // ---- exponents and bit allocation --------------------------------------

    fn decode_exponents(
        br: &mut Bits,
        strategy: u8,
        ngrps: usize,
        absexp: u32,
        dexps: &mut [u8],
        start: usize,
    ) -> Res<()> {
        let group_size = match strategy {
            1 => 1,
            2 => 2,
            _ => 4,
        };
        let mut prev = absexp as i32;
        let mut j = start;
        for _ in 0..ngrps {
            let acc = br.get(7) as i32;
            if acc >= 125 {
                return Err(DecodeError::Invalid("exponent group out of range"));
            }
            for d in [acc / 25, (acc % 25) / 5, acc % 5] {
                prev += d - 2;
                if !(0..=24).contains(&prev) {
                    return Err(DecodeError::Invalid("exponent out of range"));
                }
                if j + group_size > dexps.len() {
                    return Err(DecodeError::Invalid("too many exponents"));
                }
                dexps[j..j + group_size].fill(prev as u8);
                j += group_size;
            }
        }
        Ok(())
    }

    fn calc_psd(&mut self, ch: usize) {
        let (start, end) = (self.start_freq[ch], self.end_freq[ch]);
        if start >= end {
            return;
        }
        for bin in start..end {
            self.psd[ch][bin] = 3072 - (i32::from(self.dexps[ch][bin]) << 7);
        }
        let psd = &self.psd[ch];
        let mut bin = start;
        let mut band = self.bin_to_band[start] as usize;
        loop {
            let mut v = psd[bin];
            bin += 1;
            let band_end = (BAND_START[band + 1] as usize).min(end);
            while bin < band_end {
                let p = psd[bin];
                let max = v.max(p);
                let adr = (max - ((v + p + 1) >> 1)).clamp(0, 255) as usize;
                v = max + i32::from(LOG_ADD[adr]);
                bin += 1;
            }
            self.band_psd[ch][band] = v;
            band += 1;
            if band >= N_BANDS || end <= BAND_START[band] as usize {
                break;
            }
        }
    }

    fn calc_mask(&mut self, ch: usize) -> Res<()> {
        let (start, end) = (self.start_freq[ch], self.end_freq[ch]);
        if end == 0 || start >= end {
            return Ok(());
        }
        let is_lfe = ch == self.lfe_ch;
        let fast_gain = self.fast_gain[ch];
        let bpsd = &self.band_psd[ch];
        let band_start = self.bin_to_band[start] as usize;
        let band_end = self.bin_to_band[end - 1] as usize + 1;
        let mut excite = [0i32; N_BANDS];
        let (mut fastleak, mut slowleak);
        let begin;

        fn lowcomp1(a: i32, b0: i32, b1: i32, c: i32) -> i32 {
            if b0 + 256 == b1 {
                c
            } else if b0 > b1 {
                (a - 64).max(0)
            } else {
                a
            }
        }
        fn lowcomp(a: i32, b0: i32, b1: i32, band: usize) -> i32 {
            if band < 7 {
                lowcomp1(a, b0, b1, 384)
            } else if band < 20 {
                lowcomp1(a, b0, b1, 320)
            } else {
                (a - 128).max(0)
            }
        }

        if band_start == 0 {
            let mut lc = lowcomp1(0, bpsd[0], bpsd[1], 384);
            excite[0] = bpsd[0] - fast_gain - lc;
            lc = lowcomp1(lc, bpsd[1], bpsd[2], 384);
            excite[1] = bpsd[1] - fast_gain - lc;
            let mut b = 7;
            fastleak = 0;
            slowleak = 0;
            for band in 2..7 {
                if !(is_lfe && band == 6) {
                    lc = lowcomp1(lc, bpsd[band], bpsd[band + 1], 384);
                }
                fastleak = bpsd[band] - fast_gain;
                slowleak = bpsd[band] - self.sgain;
                excite[band] = fastleak - lc;
                if !(is_lfe && band == 6) && bpsd[band] <= bpsd[band + 1] {
                    b = band + 1;
                    break;
                }
            }
            for band in b..band_end.min(22) {
                if !(is_lfe && band == 6) {
                    lc = lowcomp(lc, bpsd[band], bpsd[band + 1], band);
                }
                fastleak = (fastleak - self.fdecay).max(bpsd[band] - fast_gain);
                slowleak = (slowleak - self.sdecay).max(bpsd[band] - self.sgain);
                excite[band] = (fastleak - lc).max(slowleak);
            }
            begin = 22;
        } else {
            begin = band_start;
            fastleak = (self.cpl_fleak << 8) + 768;
            slowleak = (self.cpl_sleak << 8) + 768;
        }
        for band in begin..band_end {
            fastleak = (fastleak - self.fdecay).max(bpsd[band] - fast_gain);
            slowleak = (slowleak - self.sdecay).max(bpsd[band] - self.sgain);
            excite[band] = fastleak.max(slowleak);
        }
        let hth_row = |band: usize| (band >> self.sr_shift).min(N_BANDS - 1);
        for band in band_start..band_end {
            let tmp = self.dbknee - bpsd[band];
            if tmp > 0 {
                excite[band] += tmp >> 2;
            }
            self.mask[ch][band] =
                i32::from(HEARING_THRESHOLD[hth_row(band)][self.sr_code]).max(excite[band]);
        }
        let mode = self.dba_mode[ch];
        if mode == DBA_REUSE || mode == DBA_NEW {
            let mut band = band_start;
            for seg in 0..self.dba_nsegs[ch].min(8) {
                band += self.dba_offsets[ch][seg] as usize;
                let len = self.dba_lengths[ch][seg] as usize;
                if band >= N_BANDS || len > N_BANDS - band {
                    return Err(DecodeError::Invalid("delta bit allocation out of range"));
                }
                let v = i32::from(self.dba_values[ch][seg]);
                let delta = if v >= 4 { (v - 3) * 128 } else { (v - 4) * 128 };
                for m in &mut self.mask[ch][band..band + len] {
                    *m += delta;
                }
                band += len;
            }
        }
        Ok(())
    }

    fn calc_bap(&mut self, ch: usize) {
        let (start, end) = (self.start_freq[ch], self.end_freq[ch]);
        let snr = self.snr_offset[ch];
        if snr == -960 {
            self.bap[ch] = [0; 256];
            return;
        }
        if start >= end {
            return;
        }
        let tab = if self.channel_uses_aht[ch] {
            &HEBAP_TAB
        } else {
            &BAP_TAB
        };
        let floor = self.floor;
        let mut bin = start;
        let mut band = self.bin_to_band[start] as usize;
        loop {
            let m = ((self.mask[ch][band] - snr - floor).max(0) & 0x1FE0) + floor;
            band += 1;
            let band_end = (BAND_START[band] as usize).min(end);
            while bin < band_end {
                let addr = ((self.psd[ch][bin] - m) >> 5).clamp(0, 63) as usize;
                self.bap[ch][bin] = tab[addr];
                bin += 1;
            }
            if end <= band_end || band >= N_BANDS {
                break;
            }
        }
    }

    // ---- mantissas ---------------------------------------------------------

    /// A dither value: evenly spread between -0.707 and 0.707 (6.3.4).
    fn dither(&mut self) -> i32 {
        ((((self.next_rand() >> 8) * 181) >> 8) as i32) - 5_931_008
    }

    fn decode_coeffs_ch(&mut self, br: &mut Bits, ch: usize, g: &mut MantGroups) {
        // (The coupling channel's comes in [`Self::uncouple`], another for
        // each channel that shares it.)
        let dither = ch != CPL && self.dither_flag[ch];
        for bin in self.start_freq[ch]..self.end_freq[ch] {
            let bap = self.bap[ch][bin];
            let mant: i32 = match bap {
                0 => {
                    if dither {
                        self.dither()
                    } else {
                        0
                    }
                }
                1 => {
                    if g.b1 > 0 {
                        g.b1 -= 1;
                        g.b1m[g.b1]
                    } else {
                        let t = self.mant.b1[br.get(5) as usize];
                        g.b1m = [t[2], t[1]];
                        g.b1 = 2;
                        t[0]
                    }
                }
                2 => {
                    if g.b2 > 0 {
                        g.b2 -= 1;
                        g.b2m[g.b2]
                    } else {
                        let t = self.mant.b2[br.get(7) as usize];
                        g.b2m = [t[2], t[1]];
                        g.b2 = 2;
                        t[0]
                    }
                }
                3 => self.mant.b3[br.get(3) as usize],
                4 => {
                    if g.b4 > 0 {
                        g.b4 = 0;
                        g.b4m
                    } else {
                        let t = self.mant.b4[br.get(7) as usize];
                        g.b4m = t[1];
                        g.b4 = 1;
                        t[0]
                    }
                }
                5 => self.mant.b5[br.get(4) as usize],
                _ => {
                    let q = QUANT_BITS[bap.min(15) as usize];
                    br.sget(q) << (24 - q)
                }
            };
            self.coeffs[ch][bin] = mant as f32 * exp_scale(self.dexps[ch][bin]);
        }
    }

    /// AHT mantissas of one channel for all six blocks (TS 102 366 E.3.4).
    fn decode_aht_ch(&mut self, br: &mut Bits, ch: usize) {
        let (start, end) = (self.start_freq[ch], self.end_freq[ch]);
        let gaq_mode = br.get(2);
        let end_bap = if gaq_mode < 2 { 12 } else { 17 };
        let mut gaq_gain = [0i32; 256];
        let mut gs = 0;
        if gaq_mode == 1 || gaq_mode == 2 {
            for bin in start..end {
                let b = self.bap[ch][bin];
                if b > 7 && b < end_bap {
                    gaq_gain[gs] = (br.get(1) << (gaq_mode - 1)) as i32;
                    gs += 1;
                }
            }
        } else if gaq_mode == 3 {
            let mut gc = 2;
            for bin in start..end {
                let b = self.bap[ch][bin];
                if b > 7 && b < 17 {
                    if gc == 2 {
                        let code = (br.get(5) as i32).min(26);
                        for v in [code / 9, (code % 9) / 3, code % 3] {
                            if gs < 256 {
                                gaq_gain[gs] = v;
                                gs += 1;
                            }
                        }
                        gc = 0;
                    } else {
                        gc += 1;
                    }
                }
            }
        }
        gs = 0;
        for bin in start..end {
            let hebap = self.bap[ch][bin] as usize;
            let bits = u32::from(BITS_VS_HEBAP[hebap.min(19)]);
            let mut pm = [0i32; 6];
            if hebap == 0 {
                if ch != CPL {
                    for v in &mut pm {
                        *v = (self.next_rand() & 0x7F_FFFF) as i32 - 0x40_0000;
                    }
                }
            } else if hebap < 8 {
                let idx = br.get(bits) as usize;
                let row = match hebap {
                    1 => VQ_HEBAP1.get(idx),
                    2 => VQ_HEBAP2.get(idx),
                    3 => VQ_HEBAP3.get(idx),
                    4 => VQ_HEBAP4.get(idx),
                    5 => VQ_HEBAP5.get(idx),
                    6 => VQ_HEBAP6.get(idx),
                    _ => VQ_HEBAP7.get(idx),
                };
                if let Some(row) = row {
                    for (v, &r) in pm.iter_mut().zip(row) {
                        *v = i32::from(r) << 8;
                    }
                }
            } else {
                let log_gain = if gaq_mode != 0 && hebap < end_bap as usize {
                    let g = gaq_gain.get(gs).copied().unwrap_or(0);
                    gs += 1;
                    g
                } else {
                    0
                };
                let gbits = bits - log_gain as u32;
                let fine = (hebap - 8).min(11);
                // (Gains come with the coarser ones only.)
                let h = fine.min(8);
                for v in &mut pm {
                    let mut mant = br.sget(gbits);
                    if log_gain != 0 && mant == -(1 << (gbits - 1)) {
                        let mbits = bits - (2 - log_gain as u32);
                        mant = br.sget(mbits);
                        mant = ((mant as u32) << (23 - (mbits - 1))) as i32;
                        let lg = (log_gain - 1) as usize;
                        let b = if mant >= 0 {
                            1 << (23 - log_gain)
                        } else {
                            GAQ_REMAP_2_4_B[h][lg] << 8
                        };
                        mant += ((i64::from(GAQ_REMAP_2_4_A[h][lg]) * i64::from(mant)) >> 15)
                            as i32
                            + b;
                    } else {
                        mant = mant.wrapping_mul(1 << (24 - bits));
                        if log_gain == 0 {
                            mant += ((i64::from(GAQ_REMAP_1[fine]) * i64::from(mant)) >> 15) as i32;
                        }
                    }
                    *v = mant;
                }
            }
            idct6(&mut pm);
            self.pre_mantissa[ch][bin] = pm;
        }
    }

    fn decode_coeffs_or_aht(&mut self, br: &mut Bits, blk: usize, ch: usize, g: &mut MantGroups) {
        if !self.channel_uses_aht[ch] {
            self.decode_coeffs_ch(br, ch, g);
            return;
        }
        if blk == 0 {
            self.decode_aht_ch(br, ch);
        }
        let dither = self.dither_flag[ch];
        for bin in self.start_freq[ch]..self.end_freq[ch] {
            self.coeffs[ch][bin] = if self.bap[ch][bin] == 0 && !dither {
                0.0
            } else {
                self.pre_mantissa[ch][bin][blk] as f32 * exp_scale(self.dexps[ch][bin])
            };
        }
    }

    fn decode_transform_coeffs(&mut self, br: &mut Bits, blk: usize) {
        let mut g = MantGroups::default();
        let mut got_cpl = false;
        for ch in 1..=self.channels {
            self.decode_coeffs_or_aht(br, blk, ch, &mut g);
            let end = if self.channel_in_cpl[ch] {
                if !got_cpl {
                    self.decode_coeffs_or_aht(br, blk, CPL, &mut g);
                    self.uncouple();
                    got_cpl = true;
                }
                self.end_freq[CPL]
            } else {
                self.end_freq[ch]
            };
            self.coeffs[ch][end.min(256)..].fill(0.0);
        }
    }

    /// The channels that share the coupling channel, each at its own level.
    /// Where that has no bits each gets a noise of its own (6.3.4): one and
    /// the same in all of them would stand in the middle, and be louder than
    /// it should once they are mixed.
    fn uncouple(&mut self) {
        // As loud as the noise in the channels that are coded alone.
        let noise = if self.channel_uses_aht[CPL] {
            3f32.sqrt()
        } else {
            1.0
        };
        let mut bin = self.start_freq[CPL];
        for band in 0..self.num_cpl_bands {
            let band_end = (bin + self.cpl_band_sizes[band]).min(256);
            for ch in 1..=self.fbw {
                if !self.channel_in_cpl[ch] {
                    continue;
                }
                let mut c = self.cpl_coords[ch][band];
                if ch == 2 && self.phase_flags_in_use && self.phase_flags[band] {
                    c = -c;
                }
                let dither = self.dither_flag[ch];
                for b in bin..band_end {
                    self.coeffs[ch][b] = if self.bap[CPL][b] != 0 {
                        self.coeffs[CPL][b] * c
                    } else if dither {
                        self.dither() as f32 * exp_scale(self.dexps[CPL][b]) * c * noise
                    } else {
                        0.0
                    };
                }
            }
            bin = band_end;
        }
    }

    fn rematrix(&mut self) {
        let end = self.end_freq[1].min(self.end_freq[2]);
        for bnd in 0..self.num_rematrixing_bands {
            if !self.rematrixing_flags[bnd] {
                continue;
            }
            let bnd_end = end.min(REMATRIX_BANDS[bnd + 1]);
            for i in REMATRIX_BANDS[bnd]..bnd_end {
                let (a, b) = (self.coeffs[1][i], self.coeffs[2][i]);
                self.coeffs[1][i] = a + b;
                self.coeffs[2][i] = a - b;
            }
        }
    }

    fn apply_spectral_extension(&mut self) {
        let dst_start = self.spx_dst_start;
        let src_start = self.spx_src_start;
        let mut wrapflag = [false; 22];
        wrapflag[0] = true;
        let mut copy_sizes = [0usize; 32];
        let mut ncopy = 0;
        let mut bin = dst_start;
        for bnd in 0..self.num_spx_bands {
            let size = self.spx_band_sizes[bnd];
            if bin + size > src_start {
                if ncopy < 32 {
                    copy_sizes[ncopy] = bin - dst_start;
                    ncopy += 1;
                }
                bin = dst_start;
                wrapflag[bnd] = true;
            }
            let mut i = 0;
            while i < size {
                if bin == src_start {
                    if ncopy < 32 {
                        copy_sizes[ncopy] = bin - dst_start;
                        ncopy += 1;
                    }
                    bin = dst_start;
                }
                let copysize = (size - i).min(src_start - bin);
                bin += copysize;
                i += copysize;
            }
        }
        if ncopy < 32 {
            copy_sizes[ncopy] = bin - dst_start;
            ncopy += 1;
        }

        for ch in 1..=self.fbw {
            if !self.channel_uses_spx[ch] {
                continue;
            }
            let mut bin = src_start;
            for &cs in &copy_sizes[..ncopy] {
                for i in 0..cs {
                    if bin + i < 256 {
                        self.coeffs[ch][bin + i] = self.coeffs[ch][dst_start + i];
                    }
                }
                bin += cs;
            }
            let mut rms = [0f32; 22];
            let mut bin = src_start;
            for (bnd, r) in rms.iter_mut().enumerate().take(self.num_spx_bands) {
                let size = self.spx_band_sizes[bnd];
                let mut acc = 0.0f32;
                for _ in 0..size {
                    let c = self.coeffs[ch].get(bin).copied().unwrap_or(0.0);
                    acc += c * c;
                    bin += 1;
                }
                *r = (acc / size.max(1) as f32).sqrt();
            }
            if self.spx_atten_code[ch] >= 0 {
                let code = self.spx_atten_code[ch] as i32;
                let atten: [f32; 3] = std::array::from_fn(|b| {
                    2f32.powf((b as i32 + 1) as f32 * (code + 1) as f32 / -15.0)
                });
                let mut bin = src_start - 2;
                for bnd in 0..self.num_spx_bands {
                    if wrapflag[bnd] && bin + 5 <= 256 {
                        let c = &mut self.coeffs[ch][bin..bin + 5];
                        c[0] *= atten[0];
                        c[1] *= atten[1];
                        c[2] *= atten[2];
                        c[3] *= atten[1];
                        c[4] *= atten[0];
                    }
                    bin += self.spx_band_sizes[bnd];
                }
            }
            let mut bin = src_start;
            for bnd in 0..self.num_spx_bands {
                let nscale = self.spx_noise_blend[ch][bnd] * rms[bnd] / 2_147_483_648.0;
                let sscale = self.spx_signal_blend[ch][bnd];
                for _ in 0..self.spx_band_sizes[bnd] {
                    let noise = nscale * self.next_rand() as i32 as f32;
                    if bin < 256 {
                        self.coeffs[ch][bin] = self.coeffs[ch][bin] * sscale + noise;
                    }
                    bin += 1;
                }
            }
        }
    }

    // ---- audio block -------------------------------------------------------

    fn decode_block(&mut self, br: &mut Bits, blk: usize) -> Res<()> {
        let fbw = self.fbw;
        if self.block_switch_syntax {
            for ch in 1..=fbw {
                self.block_switch[ch] = br.get1();
            }
        }
        if self.dither_flag_syntax {
            for ch in 1..=fbw {
                self.dither_flag[ch] = br.get1();
            }
        }
        // Dynamic range (dynrng, and dynrng2 for dual mono).
        for i in (0..=usize::from(self.acmod == 0)).rev() {
            if br.get1() {
                self.dynrng[i] = dynrng_gain(br.get(8));
            } else if blk == 0 {
                self.dynrng[i] = 1.0;
            }
        }
        // Spectral extension strategy and coordinates.
        if self.eac3 && (blk == 0 || br.get1()) {
            self.spx_in_use = br.get1();
            if self.spx_in_use {
                self.spx_strategy(br)?;
            }
        }
        if !self.eac3 || !self.spx_in_use {
            self.spx_in_use = false;
            for ch in 1..=fbw {
                self.channel_uses_spx[ch] = false;
                self.first_spx_coords[ch] = true;
            }
        }
        if self.spx_in_use {
            self.spx_coordinates(br);
        }
        // Coupling.
        let cpl_strategy = if self.eac3 {
            self.cpl_strategy_exists[blk]
        } else {
            br.get1()
        };
        if cpl_strategy {
            self.coupling_strategy(br, blk)?;
        } else if !self.eac3 {
            if blk == 0 {
                return Err(DecodeError::Invalid("coupling strategy missing in block 0"));
            }
            self.cpl_in_use[blk] = self.cpl_in_use[blk - 1];
        }
        let cpl = self.cpl_in_use[blk];
        if cpl {
            self.coupling_coordinates(br, blk)?;
        }
        // Rematrixing.
        if self.acmod == 2 {
            if (self.eac3 && blk == 0) || br.get1() {
                let mut n = 4;
                if cpl && self.start_freq[CPL] <= 61 {
                    n -= 1 + usize::from(self.start_freq[CPL] == 37);
                } else if self.spx_in_use && self.spx_src_start <= 61 {
                    n -= 1;
                }
                self.num_rematrixing_bands = n;
                for b in 0..n {
                    self.rematrixing_flags[b] = br.get1();
                }
            } else if blk == 0 {
                self.num_rematrixing_bands = 0;
            }
        }
        // Exponent strategies.
        let ch0 = usize::from(!cpl);
        if !self.eac3 {
            for ch in ch0..=self.channels {
                self.exp_strategy[blk][ch] = br.get(if ch == self.lfe_ch { 1 } else { 2 }) as u8;
            }
        }
        // Channel bandwidths.
        for ch in 1..=fbw {
            self.start_freq[ch] = 0;
            let s = self.exp_strategy[blk][ch];
            if s != EXP_REUSE {
                if self.channel_in_cpl[ch] {
                    self.end_freq[ch] = self.start_freq[CPL];
                } else if self.channel_uses_spx[ch] {
                    self.end_freq[ch] = self.spx_src_start;
                } else {
                    let code = br.get(6) as usize;
                    if code > 60 {
                        return Err(DecodeError::Invalid("bandwidth code > 60"));
                    }
                    self.end_freq[ch] = code * 3 + 73;
                }
                let gs = 3usize << (s - 1);
                self.num_exp_groups[ch] = (self.end_freq[ch] + gs - 4) / gs;
            }
        }
        if cpl {
            let s = self.exp_strategy[blk][CPL];
            if s != EXP_REUSE {
                self.num_exp_groups[CPL] =
                    (self.end_freq[CPL] - self.start_freq[CPL]) / (3 << (s - 1));
            }
        }
        // Exponents.
        for ch in ch0..=self.channels {
            let s = self.exp_strategy[blk][ch];
            if s == EXP_REUSE {
                continue;
            }
            let s = s.min(EXP_D45);
            let abs = br.get(4) << u32::from(ch == CPL);
            let start = if ch == CPL {
                self.start_freq[CPL]
            } else {
                self.dexps[ch][0] = abs as u8;
                1
            };
            Self::decode_exponents(
                br,
                s,
                self.num_exp_groups[ch],
                abs,
                &mut self.dexps[ch],
                start,
            )?;
            self.ba_key[ch] = None;
            if ch != CPL && ch != self.lfe_ch {
                br.skip(2); // gainrng
            }
        }
        // Bit allocation parametric information.
        if self.bit_allocation_syntax {
            if br.get1() {
                self.sdecay = SLOW_DECAY[br.get(2) as usize] >> self.sr_shift;
                self.fdecay = FAST_DECAY[br.get(2) as usize] >> self.sr_shift;
                self.sgain = SLOW_GAIN[br.get(2) as usize];
                self.dbknee = DB_PER_BIT[br.get(2) as usize];
                self.floor = FLOOR[br.get(3) as usize];
            } else if blk == 0 {
                return Err(DecodeError::Invalid(
                    "bit allocation info missing in block 0",
                ));
            }
        }
        // SNR offsets (and AC-3 fast gains). E-AC-3 has them for the whole
        // frame, or in the blocks: always in the first, which says nothing.
        if self.snr_offset_strategy != 0 {
            if (self.eac3 && blk == 0) || br.get1() {
                let csnr = (br.get(6) as i32 - 15) << 4;
                let mut snr = 0;
                for ch in ch0..=self.channels {
                    if ch == ch0 || self.snr_offset_strategy == 2 {
                        snr = (csnr + br.get(4) as i32) << 2;
                    }
                    self.snr_offset[ch] = snr;
                    if !self.eac3 {
                        self.fast_gain[ch] = FAST_GAIN[br.get(3) as usize];
                    }
                }
            } else if blk == 0 {
                return Err(DecodeError::Invalid("SNR offsets missing in block 0"));
            }
        }
        // E-AC-3 fast gains.
        if self.fast_gain_syntax && br.get1() {
            for ch in ch0..=self.channels {
                self.fast_gain[ch] = FAST_GAIN[br.get(3) as usize];
            }
        } else if self.eac3 && blk == 0 {
            for ch in ch0..=self.channels {
                self.fast_gain[ch] = FAST_GAIN[4];
            }
        }
        // Converter SNR offset.
        if self.eac3 && self.strmtyp == 0 && br.get1() {
            br.skip(10);
        }
        // Coupling leak.
        if cpl {
            if self.first_cpl_leak || br.get1() {
                self.cpl_fleak = br.get(3) as i32;
                self.cpl_sleak = br.get(3) as i32;
            } else if !self.eac3 && blk == 0 {
                return Err(DecodeError::Invalid("coupling leak missing in block 0"));
            }
            self.first_cpl_leak = false;
        }
        // Delta bit allocation.
        if self.dba_syntax && br.get1() {
            for ch in ch0..=fbw {
                self.dba_mode[ch] = br.get(2) as u8;
                if self.dba_mode[ch] == 3 {
                    return Err(DecodeError::Invalid("reserved delta bit allocation mode"));
                }
            }
            for ch in ch0..=fbw {
                if self.dba_mode[ch] == DBA_NEW {
                    self.dba_nsegs[ch] = br.get(3) as usize + 1;
                    for seg in 0..self.dba_nsegs[ch] {
                        self.dba_offsets[ch][seg] = br.get(5) as u8;
                        self.dba_lengths[ch][seg] = br.get(4) as u8;
                        self.dba_values[ch][seg] = br.get(3) as u8;
                    }
                }
            }
        } else if blk == 0 {
            self.dba_mode = [DBA_NONE; MAX_CH];
        }
        // Bit allocation: recomputed only when an input changed since the
        // last time (new exponents, bandwidth, offsets, gains, delta
        // allocation, ...); otherwise the earlier result is the same.
        for ch in ch0..=self.channels {
            let key = BitAllocKey {
                start: self.start_freq[ch],
                end: self.end_freq[ch],
                snr_offset: self.snr_offset[ch],
                fast_gain: self.fast_gain[ch],
                uses_aht: self.channel_uses_aht[ch],
                sdecay: self.sdecay,
                fdecay: self.fdecay,
                sgain: self.sgain,
                dbknee: self.dbknee,
                floor: self.floor,
                cpl_fleak: self.cpl_fleak,
                cpl_sleak: self.cpl_sleak,
                dba_mode: self.dba_mode[ch],
                dba_nsegs: self.dba_nsegs[ch],
                dba_offsets: self.dba_offsets[ch],
                dba_lengths: self.dba_lengths[ch],
                dba_values: self.dba_values[ch],
            };
            // (The hybrid transform has all its mantissas in the first block.)
            let all_there = blk > 0 && self.channel_uses_aht[ch];
            if all_there || self.ba_key[ch] == Some(key) {
                continue;
            }
            self.calc_psd(ch);
            self.calc_mask(ch)?;
            self.calc_bap(ch);
            self.ba_key[ch] = Some(key);
        }
        // Skip field.
        if self.skip_syntax && br.get1() {
            let skipl = br.get(9) as usize;
            br.skip(skipl * 8);
        }
        if br.overread {
            return Err(DecodeError::Invalid("truncated audio block"));
        }
        self.decode_transform_coeffs(br, blk);
        if self.acmod == 2 {
            self.rematrix();
        }
        // Dynamic range gain.
        for ch in 1..=self.channels {
            let prog = if self.acmod == 0 && ch <= 2 {
                2 - ch
            } else {
                0
            };
            let gain = self.dynrng[prog];
            if gain != 1.0 {
                for c in &mut self.coeffs[ch] {
                    *c *= gain;
                }
            }
        }
        if self.spx_in_use {
            self.apply_spectral_extension();
        }
        if br.overread {
            return Err(DecodeError::Invalid("truncated mantissas"));
        }
        #[cfg(test)]
        {
            let st = &mut self.stats;
            st.blocks += 1;
            st.coupling += usize::from(cpl);
            st.short_blocks += usize::from(self.block_switch[1..=fbw].iter().any(|&b| b));
            st.rematrix += usize::from(
                self.acmod == 2
                    && self.rematrixing_flags[..self.num_rematrixing_bands]
                        .iter()
                        .any(|&f| f),
            );
            st.spx += usize::from(self.spx_in_use);
            st.aht += usize::from(self.channel_uses_aht.iter().any(|&a| a));
            st.dba += usize::from(self.dba_mode[..=fbw].iter().any(|&m| m != DBA_NONE));
            st.dither += usize::from(self.dither_flag[1..=fbw].iter().any(|&d| d));
        }
        Ok(())
    }
}

/// 2^-exp in the 2^23 fixed-point mantissa unit, times the synthesis gain
/// ([`OUTPUT_GAIN_LOG2`]).
#[inline]
fn exp_scale(exp: u8) -> f32 {
    f32::from_bits((127 - OUTPUT_GAIN_LOG2 - u32::from(exp.min(24))) << 23)
}

/// dynrng code -> linear gain (A/52 7.7.1.2).
fn dynrng_gain(code: u32) -> f32 {
    let x = ((code >> 5) as i32) - (((code >> 7) as i32) << 3);
    2f32.powi(x - 5) * ((code & 0x1f) | 0x20) as f32
}

/// 6-point IDCT of the AHT pre-mantissas (24-bit fixed point).
fn idct6(p: &mut [i32; 6]) {
    const COEFF_0: i64 = 10_273_905;
    const COEFF_1: i64 = 11_863_283;
    const COEFF_2: i64 = 3_070_444;
    let odd1 = p[1] - p[3] - p[5];
    let even2 = ((i64::from(p[2]) * COEFF_0) >> 23) as i32;
    let tmp = ((i64::from(p[4]) * COEFF_1) >> 23) as i32;
    let odd0 = ((i64::from(p[1] + p[5]) * COEFF_2) >> 23) as i32;
    let even0 = p[0] + (tmp >> 1);
    let even1 = p[0] - tmp;
    let (even0, even2) = (even0 + even2, even0 - even2);
    let odd2 = odd0 + p[5] - p[3];
    let odd0 = odd0 + p[1] + p[3];
    *p = [
        even0 + odd0,
        even1 + odd1,
        even2 + odd2,
        even2 - odd2,
        even1 - odd1,
        even0 - odd0,
    ];
}

// ---------------------------------------------------------------------------
// Output channel mapping
// ---------------------------------------------------------------------------

/// The output's channel count and the way of each coded channel into it.
fn output_map(acmod: u8, lfe: bool) -> (usize, Vec<Route>) {
    const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
    // Slots of the 6-channel layout: FL FR FC LFE BL BR.
    let (fl, fr, fc, lf, bl, br) = (0, 1, 2, 3, 4, 5);
    let fbw = ACMOD_CHANNELS[acmod as usize];
    let lfe_idx = fbw + 1;
    // AC-3 coded order per acmod -> 6-channel slots.
    let six: Vec<Route> = match acmod {
        0 => vec![(1, fl, 1.0), (2, fr, 1.0)],
        1 => vec![(1, fc, 1.0)],
        2 => vec![(1, fl, 1.0), (2, fr, 1.0)],
        3 => vec![(1, fl, 1.0), (2, fc, 1.0), (3, fr, 1.0)],
        4 => vec![(1, fl, 1.0), (2, fr, 1.0), (3, bl, K), (3, br, K)],
        5 => vec![
            (1, fl, 1.0),
            (2, fc, 1.0),
            (3, fr, 1.0),
            (4, bl, K),
            (4, br, K),
        ],
        6 => vec![(1, fl, 1.0), (2, fr, 1.0), (3, bl, 1.0), (4, br, 1.0)],
        _ => vec![
            (1, fl, 1.0),
            (2, fc, 1.0),
            (3, fr, 1.0),
            (4, bl, 1.0),
            (5, br, 1.0),
        ],
    };
    if lfe {
        let mut m = six;
        m.push((lfe_idx, lf, 1.0));
        return (6, m);
    }
    // Compact to the count-based layouts where they are exact.
    match acmod {
        1 => (1, vec![(1, 0, 1.0)]),
        0 | 2 => (2, six),
        3 => (3, vec![(1, 0, 1.0), (2, 2, 1.0), (3, 1, 1.0)]),
        6 => (4, vec![(1, 0, 1.0), (2, 1, 1.0), (3, 2, 1.0), (4, 3, 1.0)]),
        // 2/1, 3/1 and 3/2: FL FR FC BL BR.
        _ => (
            5,
            six.into_iter()
                .map(|(s, d, g)| (s, if d >= bl { d - 1 } else { d }, g))
                .collect(),
        ),
    }
}

/// `(1-based coded channel, 0-based output slot, gain)`.
type Route = (usize, usize, f32);

/// The routes of the core and those of its extension.
type DepChannelMap = (&'static [Route], &'static [Route]);

/// Channel routing for pairing a 5.1 independent core with a supported
/// E-AC-3 dependent substream (`strmtyp == 1`, `substreamid == 0`) into
/// WAV / SMPTE 7.1 order: `FL FR FC LFE BL BR SL SR`.
///
fn dependent_71_map(
    core_acmod: u8,
    core_lfe: bool,
    dep_acmod: u8,
    dep_lfe: bool,
    chanmap_exists: bool,
    chanmap: u16,
) -> Option<DepChannelMap> {
    if core_acmod != 7 || !core_lfe || !chanmap_exists || dep_lfe {
        return None;
    }
    match (chanmap, dep_acmod) {
        // Standard 7.1: core carries L, C, R, Ls(SL), Rs(SR), LFE;
        // dependent adds Lrs(BL), Rrs(BR).
        (CHANMAP_LRS_RRS, 2) => Some((
            &[
                (1, 0, 1.0),
                (2, 2, 1.0),
                (3, 1, 1.0),
                (4, 6, 1.0),
                (5, 7, 1.0),
                (6, 3, 1.0),
            ],
            &[(1, 4, 1.0), (2, 5, 1.0)],
        )),
        // Four channels replace Ls/Rs and add Lrs/Rrs, in the order of the
        // map whatever arrangement the substream is coded as.
        (m, 5 | 6) if m == (CHANMAP_LS | CHANMAP_RS | CHANMAP_LRS_RRS) => Some((
            &[(1, 0, 1.0), (2, 2, 1.0), (3, 1, 1.0), (6, 3, 1.0)],
            &[(1, 6, 1.0), (2, 7, 1.0), (3, 4, 1.0), (4, 5, 1.0)],
        )),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Public decoder
// ---------------------------------------------------------------------------

/// AC-3 / E-AC-3 decoder producing interleaved f32 in WAV/SMPTE order.
pub struct Ac3Decoder {
    core: Box<Core>,
    /// Its E-AC-3 extension's, once one is there.
    dep_core: Option<Box<Core>>,
    imdct512: Imdct,
    imdct256: Imdct,
    window: [f32; 256],
    /// Overlap-add delay lines, by coded channel (1-based minus one).
    delay: [[f32; 128]; 6],
    /// Overlap-add delay lines for the E-AC-3 dependent substream.
    dep_delay: [[f32; 128]; 6],
    tmp: [f32; 256],
    short_in: [f32; 128],
    warnings: u64,
    /// The last frame that was whole.
    last: Option<FrameHeader>,
    /// Frames of the last packet of which something was decoded.
    decoded: usize,
    dep_chanmap: u16,
    /// The extension's channels of one frame, one after the other.
    dep_pcm: Vec<f32>,
    /// Output channel map of the layout last seen (`map_for`).
    map: (usize, Vec<Route>),
    map_for: Option<(u8, bool)>,
}

impl Default for Ac3Decoder {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for Ac3Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Ac3Decoder")
            .field("eac3", &self.core.eac3)
            .field("acmod", &self.core.acmod)
            .field("channels", &self.core.channels)
            .field("has_dep", &self.dep_core.is_some())
            .field("warnings", &self.warnings)
            .finish_non_exhaustive()
    }
}

impl Ac3Decoder {
    pub fn new() -> Self {
        Self {
            core: Core::new(),
            dep_core: None,
            imdct512: Imdct::new(512),
            imdct256: Imdct::new(256),
            window: kbd_window(),
            delay: [[0.0; 128]; 6],
            dep_delay: [[0.0; 128]; 6],
            tmp: [0.0; 256],
            short_in: [0.0; 128],
            warnings: 0,
            last: None,
            decoded: 0,
            dep_chanmap: 0,
            dep_pcm: Vec::new(),
            map: (0, Vec::new()),
            map_for: None,
        }
    }

    /// Reset overlap-add, exponent, coupling, AHT and SPX state (on seek).
    pub fn reset(&mut self) {
        let rng = self.core.rng;
        self.core = Core::new();
        self.core.rng = rng;
        self.dep_core = None;
        self.delay = [[0.0; 128]; 6];
        self.dep_delay = [[0.0; 128]; 6];
        self.last = None;
    }

    /// Nothing in the last packet could be decoded.
    pub fn concealed(&self) -> bool {
        self.decoded == 0
    }

    fn warn(&mut self, msg: &str) {
        self.warnings += 1;
        if self.warnings <= 16 || self.warnings.is_multiple_of(500) {
            log::warn!("ac3: {msg} (warning #{})", self.warnings);
        }
    }

    /// Decode one packet holding one or more AC-3 / E-AC-3 syncframes
    /// (independent and dependent substreams) into interleaved f32 frames.
    /// A frame that is cut or damaged keeps its time: what comes after it
    /// would be early against the picture otherwise.
    pub fn decode(&mut self, data: &[u8], pts_secs: f64) -> Result<Vec<AudioFrame>> {
        self.decoded = 0;
        let mut out: Vec<AudioFrame> = Vec::new();
        let (mut pos, mut found) = (0, false);
        while pos + 7 <= data.len() {
            let Some(h) = peek_header(&data[pos..]) else {
                pos += 1;
                continue;
            };
            found = true;
            let Some(frame) = data.get(pos..pos + h.frame_size) else {
                self.warn("truncated syncframe");
                if h.plays_by_itself() {
                    out.push(self.conceal(&h));
                }
                break;
            };
            pos += h.frame_size;
            if !h.plays_by_itself() {
                // Orphan dependent substream or another independent program.
                continue;
            }
            if crc16(&frame[2..]) != 0 {
                self.warn("syncframe CRC mismatch");
                out.push(self.conceal(&h));
                continue;
            }
            // An extension of it, where one follows.
            let dep = data
                .get(pos..)
                .and_then(peek_header)
                .filter(|d| d.eac3 && d.strmtyp == 1 && d.substreamid == 0);
            let dep = dep.and_then(|dep_h| {
                let whole = data.get(pos..pos + dep_h.frame_size);
                pos += dep_h.frame_size;
                match whole {
                    Some(dep) if crc16(&dep[2..]) == 0 => Some((dep, dep_h)),
                    _ => {
                        self.warn("dependent syncframe damaged, left out");
                        None
                    }
                }
            });
            let (decoded, result) = self.decode_frame(frame, &h, dep);
            match result {
                Ok(()) => {
                    self.decoded += 1;
                    self.last = Some(h);
                }
                // It passed its CRC and cannot be decoded all the same
                // (syntax violation or enhanced coupling).
                Err(DecodeError::Invalid(why)) => self.warn(&format!("invalid frame: {why}")),
                Err(DecodeError::Unsupported(what)) => {
                    self.warn(&format!("unsupported tool: {what}"));
                }
            }
            out.push(decoded);
        }
        if !found && !data.is_empty() {
            // In the middle of a track, one whose head is damaged.
            self.warn("no syncframe in packet");
            if let Some(last) = self.last {
                out.push(self.conceal(&last));
            }
        }
        let mut pts = pts_secs;
        for f in &mut out {
            f.pts_secs = pts;
            let samples = f.samples.len() / usize::from(f.channels.max(1));
            pts += samples as f64 / f64::from(f.sample_rate.max(1));
        }
        Ok(out)
    }

    /// What stands in for the undecodable frame `h`, as long as it and in the
    /// arrangement of the frames before it (its own header may be what is
    /// damaged): the last sound fades out, silence follows.
    fn conceal(&mut self, h: &FrameHeader) -> AudioFrame {
        let h = self.last.unwrap_or(*h);
        self.dep_delay = [[0.0; 128]; 6];
        self.fit_map(&h);
        let (nch, map) = std::mem::take(&mut self.map);
        let (samples, _) = self.decode_core(None, &h, nch, &map);
        self.map = (nch, map);
        AudioFrame {
            pts_secs: 0.0,
            sample_rate: h.sample_rate,
            channels: nch as u16,
            samples,
        }
    }

    fn fit_map(&mut self, h: &FrameHeader) {
        if self.map_for != Some((h.acmod, h.lfe_on)) {
            self.map = output_map(h.acmod, h.lfe_on);
            self.map_for = Some((h.acmod, h.lfe_on));
        }
    }

    /// One syncframe, with its extension to 7.1 if there is one. After an
    /// error the frame has what was decoded before it.
    fn decode_frame(
        &mut self,
        frame: &[u8],
        h: &FrameHeader,
        dep: Option<(&[u8], FrameHeader)>,
    ) -> (AudioFrame, Res<()>) {
        // The extension first: the core is a whole mix by itself, for when it
        // cannot be decoded.
        let extension = dep.and_then(|(frame, dep_h)| self.decode_extension(frame, &dep_h, h));
        let (channels, (samples, result)) = if let Some((core_map, dep_map)) = extension {
            const WIDE: usize = 8;
            let (mut samples, result) = self.decode_core(Some(frame), h, WIDE, core_map);
            let n = h.num_blocks * 256;
            for &(src, dst, gain) in dep_map {
                let from = &self.dep_pcm[(src - 1) * n..src * n];
                for (frame, &v) in samples.chunks_exact_mut(WIDE).zip(from) {
                    frame[dst] += v * gain;
                }
            }
            (WIDE, (samples, result))
        } else {
            self.dep_delay = [[0.0; 128]; 6];
            self.fit_map(h);
            let (nch, map) = std::mem::take(&mut self.map);
            let decoded = self.decode_core(Some(frame), h, nch, &map);
            self.map = (nch, map);
            (nch, decoded)
        };
        let decoded = AudioFrame {
            pts_secs: 0.0,
            sample_rate: h.sample_rate,
            channels: channels as u16,
            samples,
        };
        (decoded, result)
    }

    /// The core's channels of one syncframe (`None`: of one that is lost), on
    /// their ways into `nch` interleaved ones. From the first block on that
    /// cannot be decoded there is no spectrum.
    fn decode_core(
        &mut self,
        frame: Option<&[u8]>,
        h: &FrameHeader,
        nch: usize,
        map: &[Route],
    ) -> (Vec<f32>, Res<()>) {
        if self.core.begins(h) {
            self.delay = [[0.0; 128]; 6];
        }
        let mut br = Bits::new(frame.unwrap_or_default());
        let mut result = match frame {
            Some(_) => self.core.parse_header(&mut br, h),
            None => Err(DecodeError::Invalid("lost")),
        };
        let channels = h.channels();
        let mut samples = vec![0.0f32; h.num_blocks * 256 * nch];
        // One block (256 samples per channel) at a time: synthesise it, then
        // route it into the interleaved output. Per output sample the
        // contributions are added in map order, as for a whole frame.
        let mut block = [[0.0f32; 256]; 6];
        for (blk, chunk) in samples.chunks_exact_mut(256 * nch).enumerate() {
            if result.is_ok() {
                result = self.core.decode_block(&mut br, blk);
            }
            if result.is_err() {
                self.core.silence();
            }
            for ch in 1..=channels {
                Self::synthesize_with(
                    &self.core,
                    &mut self.delay[ch - 1],
                    &mut self.imdct512,
                    &mut self.imdct256,
                    &self.window,
                    &mut self.tmp,
                    &mut self.short_in,
                    ch,
                    &mut block[ch - 1],
                );
            }
            for &(src, dst, gain) in map {
                if src > channels {
                    continue;
                }
                for (frame, &v) in chunk.chunks_exact_mut(nch).zip(&block[src - 1]) {
                    frame[dst] += v * gain;
                }
            }
        }
        (samples, result)
    }

    /// Decodes the extension of a frame `h` into `dep_pcm` and says where its
    /// channels and those of the core go; `None` when it adds no channels to
    /// 7.1 or cannot be decoded.
    fn decode_extension(
        &mut self,
        frame: &[u8],
        dep_h: &FrameHeader,
        h: &FrameHeader,
    ) -> Option<DepChannelMap> {
        if dep_h.sample_rate != h.sample_rate || dep_h.num_blocks != h.num_blocks {
            self.warn("dependent substream of another rate or length, left out");
            return None;
        }
        let core = self.dep_core.get_or_insert_with(Core::new);
        let begins = core.begins(dep_h);
        let mut br = Bits::new(frame);
        let mut result = core.parse_header(&mut br, dep_h);
        let routes = dependent_71_map(
            h.acmod,
            h.lfe_on,
            dep_h.acmod,
            dep_h.lfe_on,
            core.chanmap_exists,
            core.chanmap,
        );
        if result.is_ok() {
            // Height, wide or object channels: the core plays alone.
            let routes = routes?;
            if begins || self.dep_chanmap != core.chanmap {
                self.dep_delay = [[0.0; 128]; 6];
                self.dep_chanmap = core.chanmap;
            }
            let (channels, n) = (dep_h.channels(), dep_h.num_blocks * 256);
            self.dep_pcm.clear();
            self.dep_pcm.resize(channels * n, 0.0);
            for blk in 0..dep_h.num_blocks {
                result = core.decode_block(&mut br, blk);
                if result.is_err() {
                    break;
                }
                for ch in 1..=channels {
                    let at = (ch - 1) * n + blk * 256;
                    Self::synthesize_with(
                        core,
                        &mut self.dep_delay[ch - 1],
                        &mut self.imdct512,
                        &mut self.imdct256,
                        &self.window,
                        &mut self.tmp,
                        &mut self.short_in,
                        ch,
                        &mut self.dep_pcm[at..at + 256],
                    );
                }
            }
            if result.is_ok() {
                return Some(routes);
            }
        }
        if let Err(DecodeError::Invalid(why) | DecodeError::Unsupported(why)) = result {
            self.warn(&format!("dependent substream left out: {why}"));
        }
        None
    }

    /// IMDCT, windowing and overlap-add of one block of channel `ch`.
    #[allow(clippy::too_many_arguments)]
    fn synthesize_with(
        core: &Core,
        delay: &mut [f32; 128],
        imdct512: &mut Imdct,
        imdct256: &mut Imdct,
        window: &[f32; 256],
        tmp: &mut [f32; 256],
        short_in: &mut [f32; 128],
        ch: usize,
        out: &mut [f32],
    ) {
        let coeffs = core.coeffs[ch];
        if core.block_switch[ch] {
            for i in 0..128 {
                short_in[i] = coeffs[2 * i];
            }
            imdct256.half(short_in, &mut tmp[..128]);
            window_overlap(out, delay, &tmp[..128], window);
            for i in 0..128 {
                short_in[i] = coeffs[2 * i + 1];
            }
            imdct256.half(short_in, &mut delay[..]);
        } else {
            imdct512.half(&coeffs, tmp);
            window_overlap(out, delay, &tmp[..128], window);
            delay.copy_from_slice(&tmp[128..]);
        }
    }
}

/// TDAC windowed overlap-add of the previous half (`delay`) and the current
/// half (`cur`), both 128 folded samples, into 256 output samples.
fn window_overlap(out: &mut [f32], delay: &[f32; 128], cur: &[f32], win: &[f32; 256]) {
    for a in 0..128 {
        let s0 = delay[a];
        let s1 = cur[127 - a];
        let wi = win[a];
        let wj = win[255 - a];
        out[a] = s0 * wj - s1 * wi;
        out[255 - a] = s0 * wi + s1 * wj;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_start_info_width_follows_the_standard() {
        for (words, bits) in [
            (256, 8),
            (257, 9),
            (384, 9),
            (512, 9),
            (768, 10),
            (1024, 10),
        ] {
            assert_eq!(block_start_bits(words), 4 + bits, "{words} words");
        }
    }

    #[test]
    fn table_crc16_matches_the_bitwise_definition() {
        fn bitwise(data: &[u8]) -> u16 {
            let mut crc: u16 = 0;
            for &b in data {
                crc ^= u16::from(b) << 8;
                for _ in 0..8 {
                    crc = if crc & 0x8000 != 0 {
                        (crc << 1) ^ 0x8005
                    } else {
                        crc << 1
                    };
                }
            }
            crc
        }
        let data: Vec<u8> = (0..1500u32).map(|i| (i * 31 + i / 7) as u8).collect();
        for n in [0, 1, 2, 17, 255, 1500] {
            assert_eq!(crc16(&data[..n]), bitwise(&data[..n]), "len {n}");
        }
    }
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const FFMPEG: &str = "/usr/bin/ffmpeg";

    fn have_ffmpeg() -> bool {
        if Path::new(FFMPEG).exists() {
            true
        } else {
            eprintln!("ffmpeg not found at {FFMPEG}; skipping reference comparison");
            false
        }
    }

    /// Isolated scratch directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("veylo-ac3-{}-{name}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("scratch dir");
            Self(dir)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// A music-like channel signal: a tone, a modulated overtone and a
    /// percussive burst every 0.4 s (sharp onsets exercise block switching).
    fn voice(f: f64, amp: f64) -> String {
        format!(
            "{a1}*sin(2*PI*{f}*t)+{a2}*sin(2*PI*{f2}*t)*(0.6+0.4*sin(2*PI*1.7*t))\
             +{a3}*exp(-40*mod(t,0.4))*sin(2*PI*{f3}*t)",
            a1 = 0.45 * amp,
            a2 = 0.2 * amp,
            a3 = 0.3 * amp,
            f2 = f * 2.0 + 7.0,
            f3 = f * 3.0 + 11.0,
        )
    }

    fn encode(
        dir: &Path,
        name: &str,
        codec: &str,
        rate: u32,
        layout: &str,
        exprs: &[String],
        bitrate: &str,
    ) -> PathBuf {
        encode_with(dir, name, codec, rate, layout, exprs, bitrate, &[])
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_with(
        dir: &Path,
        name: &str,
        codec: &str,
        rate: u32,
        layout: &str,
        exprs: &[String],
        bitrate: &str,
        extra: &[&str],
    ) -> PathBuf {
        let out = dir.join(name);
        let src = format!(
            "aevalsrc=exprs='{}':s={rate}:c={layout}:d=2.0",
            exprs.join("|")
        );
        let status = Command::new(FFMPEG)
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                &src,
            ])
            .args(["-c:a", codec, "-b:a", bitrate])
            .args(extra)
            .args(["-f", codec])
            .arg(&out)
            .status()
            .expect("run ffmpeg encode");
        assert!(status.success(), "ffmpeg encode failed");
        out
    }

    fn reference(path: &Path) -> Vec<f32> {
        reference_with(path, &[])
    }

    fn reference_with(path: &Path, decoder_opts: &[&str]) -> Vec<f32> {
        let out = Command::new(FFMPEG)
            .args(["-hide_banner", "-loglevel", "error"])
            .args(decoder_opts)
            .arg("-i")
            .arg(path)
            .args(["-f", "f32le", "-c:a", "pcm_f32le", "-"])
            .output()
            .expect("run ffmpeg decode");
        assert!(out.status.success(), "ffmpeg decode failed");
        out.stdout
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect()
    }

    /// Split a raw elementary stream into syncframes.
    fn syncframes(data: &[u8]) -> Vec<&[u8]> {
        let mut v = Vec::new();
        let mut pos = 0;
        while pos + 7 <= data.len() {
            let h = peek_header(&data[pos..]).expect("valid syncframe");
            v.push(&data[pos..pos + h.frame_size]);
            pos += h.frame_size;
        }
        v
    }

    struct Decoded {
        rate: u32,
        channels: usize,
        samples: Vec<f32>,
        frames: usize,
    }

    fn decode_all(dec: &mut Ac3Decoder, data: &[u8], per_packet: usize) -> Decoded {
        let frames = syncframes(data);
        let mut d = Decoded {
            rate: 0,
            channels: 0,
            samples: Vec::new(),
            frames: 0,
        };
        let mut expected_pts = 0.0;
        for chunk in frames.chunks(per_packet) {
            let packet: Vec<u8> = chunk.concat();
            let out = dec.decode(&packet, expected_pts).expect("decode ok");
            for f in out {
                assert!((f.pts_secs - expected_pts).abs() < 1e-9, "pts continuity");
                d.rate = f.sample_rate;
                d.channels = usize::from(f.channels);
                expected_pts += (f.samples.len() / d.channels) as f64 / f64::from(f.sample_rate);
                d.samples.extend_from_slice(&f.samples);
                d.frames += 1;
            }
        }
        d
    }

    /// Per-channel (Pearson correlation, SNR in dB) of `ours` against `reference`.
    fn compare(reference: &[f32], ours: &[f32], channels: usize) -> Vec<(f64, f64)> {
        (0..channels)
            .map(|c| {
                let r: Vec<f64> = reference
                    .iter()
                    .skip(c)
                    .step_by(channels)
                    .map(|&v| f64::from(v))
                    .collect();
                let o: Vec<f64> = ours
                    .iter()
                    .skip(c)
                    .step_by(channels)
                    .map(|&v| f64::from(v))
                    .collect();
                let n = r.len() as f64;
                let (mr, mo) = (r.iter().sum::<f64>() / n, o.iter().sum::<f64>() / n);
                let (mut sro, mut srr, mut soo, mut sig, mut err) = (0.0, 0.0, 0.0, 0.0, 0.0);
                for (a, b) in r.iter().zip(&o) {
                    sro += (a - mr) * (b - mo);
                    srr += (a - mr) * (a - mr);
                    soo += (b - mo) * (b - mo);
                    sig += a * a;
                    err += (a - b) * (a - b);
                }
                let corr = sro / (srr * soo).sqrt().max(1e-30);
                let snr = 10.0 * (sig / err.max(1e-30)).log10();
                (corr, snr)
            })
            .collect()
    }

    /// Power of `freq` in channel `c` (Goertzel), normalised by length.
    fn tone_power(samples: &[f32], channels: usize, c: usize, rate: u32, freq: f64) -> f64 {
        let w = 2.0 * std::f64::consts::PI * freq / f64::from(rate);
        let coeff = 2.0 * w.cos();
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        let mut n = 0.0;
        for &x in samples.iter().skip(c).step_by(channels) {
            let s0 = f64::from(x) + coeff * s1 - s2;
            s2 = s1;
            s1 = s0;
            n += 1.0;
        }
        (s1 * s1 + s2 * s2 - coeff * s1 * s2) / (n * n)
    }

    fn run_case(
        name: &str,
        codec: &str,
        rate: u32,
        layout: &str,
        freqs: &[f64],
        bitrate: &str,
        per_packet: usize,
    ) -> ToolStats {
        run_case_with(name, codec, rate, layout, freqs, bitrate, per_packet, &[])
    }

    #[allow(clippy::too_many_arguments)]
    fn run_case_with(
        name: &str,
        codec: &str,
        rate: u32,
        layout: &str,
        freqs: &[f64],
        bitrate: &str,
        per_packet: usize,
        extra: &[&str],
    ) -> ToolStats {
        if !have_ffmpeg() {
            return ToolStats::default();
        }
        let scratch = Scratch::new(name);
        let exprs: Vec<String> = freqs.iter().map(|&f| voice(f, 1.0)).collect();
        let path = encode_with(
            &scratch.0,
            &format!("{name}.{codec}"),
            codec,
            rate,
            layout,
            &exprs,
            bitrate,
            extra,
        );
        let data = std::fs::read(&path).expect("read stream");
        let reference = reference(&path);
        let mut dec = Ac3Decoder::new();
        let started = std::time::Instant::now();
        let ours = decode_all(&mut dec, &data, per_packet);
        let elapsed = started.elapsed().as_secs_f64();
        let stats_tools = dec.core.stats;
        let audio_secs = ours.samples.len() as f64 / freqs.len() as f64 / f64::from(rate);
        println!(
            "{name}: {} syncframes, {:.0}x realtime, tools {stats_tools:?}",
            ours.frames,
            audio_secs / elapsed.max(1e-9)
        );
        let channels = freqs.len();

        assert_eq!(ours.rate, rate, "{name}: sample rate");
        assert_eq!(ours.channels, channels, "{name}: channel count");
        assert_eq!(
            ours.samples.len(),
            reference.len(),
            "{name}: sample count vs ffmpeg"
        );
        assert_eq!(
            ours.frames,
            syncframes(&data).len(),
            "{name}: one AudioFrame per syncframe"
        );

        let stats = compare(&reference, &ours.samples, channels);
        for (c, (corr, snr)) in stats.iter().enumerate() {
            println!(
                "{name}: ch{c} ({:>6.1} Hz) corr={corr:.6} snr={snr:.2} dB",
                freqs[c]
            );
        }
        for (c, &(corr, snr)) in stats.iter().enumerate() {
            assert!(corr > 0.99, "{name} ch{c}: correlation {corr}");
            assert!(snr > 35.0, "{name} ch{c}: SNR {snr} dB");
        }
        // Channel mapping: each output slot carries its own fundamental.
        for (c, &f) in freqs.iter().enumerate() {
            let own = tone_power(&ours.samples, channels, c, rate, f);
            for (o, &g) in freqs.iter().enumerate() {
                if o != c {
                    let other = tone_power(&ours.samples, channels, c, rate, g);
                    assert!(
                        own > other * 100.0,
                        "{name}: slot {c} has {g} Hz ({other}) vs own {f} Hz ({own})"
                    );
                }
            }
        }
        stats_tools
    }

    /// FL FR FC LFE BL BR fundamentals for the 5.1 cases.
    const FREQS_51: [f64; 6] = [440.0, 660.0, 880.0, 50.0, 1100.0, 1320.0];

    #[test]
    fn ac3_stereo_matches_ffmpeg() {
        let t = run_case(
            "ac3-20",
            "ac3",
            48_000,
            "stereo",
            &[440.0, 660.0],
            "192k",
            1,
        );
        if t.blocks > 0 {
            assert!(t.rematrix > 0, "rematrixing exercised");
        }
    }

    #[test]
    fn ac3_and_eac3_coupling_match_ffmpeg() {
        // Coupling from bin 37 (3.5 kHz) with tones well inside the coupled range.
        let forced = ["-channel_coupling", "1", "-cpl_start_band", "0"];
        let f51 = [4200.0, 5300.0, 880.0, 50.0, 6400.0, 7500.0];
        for (name, codec, layout, freqs, rate) in [
            ("ac3-cpl-20", "ac3", "stereo", &[4200.0, 6000.0][..], "128k"),
            ("ac3-cpl-51", "ac3", "5.1", &f51[..], "320k"),
            (
                "eac3-cpl-20",
                "eac3",
                "stereo",
                &[4200.0, 6000.0][..],
                "128k",
            ),
            ("eac3-cpl-51", "eac3", "5.1", &f51[..], "320k"),
        ] {
            let t = run_case_with(name, codec, 48_000, layout, freqs, rate, 2, &forced);
            if t.blocks > 0 {
                assert!(t.coupling > 0, "{name}: coupling exercised");
            }
        }
    }

    #[test]
    fn ac3_51_matches_ffmpeg_and_maps_channels() {
        run_case("ac3-51", "ac3", 48_000, "5.1", &FREQS_51, "448k", 1);
    }

    #[test]
    fn eac3_stereo_matches_ffmpeg() {
        run_case(
            "eac3-20",
            "eac3",
            48_000,
            "stereo",
            &[440.0, 660.0],
            "128k",
            1,
        );
    }

    #[test]
    fn eac3_51_matches_ffmpeg_and_maps_channels() {
        run_case("eac3-51", "eac3", 48_000, "5.1", &FREQS_51, "384k", 1);
    }

    #[test]
    fn eac3_44k1_multi_frame_packets_and_reset() {
        run_case(
            "eac3-441",
            "eac3",
            44_100,
            "stereo",
            &[440.0, 660.0],
            "192k",
            4,
        );
        if !have_ffmpeg() {
            return;
        }
        // reset(): decode part of a stream, seek back to the start, and the
        // output must again match ffmpeg from the first sample.
        let scratch = Scratch::new("eac3-reset");
        let exprs = vec![voice(500.0, 1.0), voice(750.0, 1.0)];
        let path = encode(
            &scratch.0,
            "reset.eac3",
            "eac3",
            44_100,
            "stereo",
            &exprs,
            "192k",
        );
        let data = std::fs::read(&path).expect("read stream");
        let reference = reference(&path);
        let mut dec = Ac3Decoder::new();
        let frames = syncframes(&data);
        let half: Vec<u8> = frames[frames.len() / 2..].concat();
        let junk = dec.decode(&half, 1.0).expect("decode");
        assert!(!junk.is_empty());
        dec.reset();
        let ours = decode_all(&mut dec, &data, 3);
        assert_eq!(ours.rate, 44_100);
        assert_eq!(ours.samples.len(), reference.len());
        for (c, (corr, snr)) in compare(&reference, &ours.samples, 2)
            .into_iter()
            .enumerate()
        {
            println!("eac3-reset: ch{c} corr={corr:.6} snr={snr:.2} dB");
            assert!(
                corr > 0.99 && snr > 35.0,
                "after reset ch{c}: corr {corr} snr {snr}"
            );
        }
    }

    /// Real Dolby encodes (block switching, spectral extension, dynrng, ...):
    /// set `VEYLO_AC3_SAMPLES` to a directory of `.ac3` / `.eac3` files, e.g.
    /// FFmpeg's FATE suite samples, to compare them against ffmpeg.
    #[test]
    fn real_dolby_samples_match_ffmpeg() {
        let Some(dir) = std::env::var_os("VEYLO_AC3_SAMPLES") else {
            eprintln!("VEYLO_AC3_SAMPLES not set; skipping real-sample comparison");
            return;
        };
        if !have_ffmpeg() {
            return;
        }
        let mut entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("read VEYLO_AC3_SAMPLES")
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("ac3" | "eac3")))
            .collect();
        entries.sort();
        for path in entries {
            let name = path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("?")
                .to_string();
            let data = std::fs::read(&path).expect("read sample");
            let reference = reference(&path);
            let mut dec = Ac3Decoder::new();
            let mut ours = Vec::new();
            let mut channels = 0;
            let mut rate = 0;
            // A frame and its extension, as a container keeps them.
            let start = |at: usize| (at..data.len()).find(|&p| peek_header(&data[p..]).is_some());
            let mut pos = start(0).unwrap_or(data.len());
            while let Some(h) = peek_header(&data[pos..]) {
                let mut end = pos + h.frame_size;
                while let Some(h) = data.get(end..).and_then(peek_header) {
                    if h.plays_by_itself() {
                        break;
                    }
                    end += h.frame_size;
                }
                let end = end.min(data.len());
                for f in dec.decode(&data[pos..end], 0.0).expect("decode") {
                    channels = usize::from(f.channels);
                    rate = f.sample_rate;
                    ours.extend_from_slice(&f.samples);
                }
                pos = end;
            }
            // The same decoder with another noise seed: the floor any
            // decoder can reach where the stream asks for noise (dither,
            // AHT zero mantissas, SPX noise blending).
            let reseeded = reference_with(&path, &["-cons_noisegen", "1"]);
            let n = ours.len().min(reference.len()).min(reseeded.len());
            let floor = compare(&reference[..n], &reseeded[..n], channels.max(1));
            println!(
                "{name}: {rate} Hz, {channels} ch, ours {} / ffmpeg {} samples, tools {:?}",
                ours.len(),
                reference.len(),
                dec.core.stats
            );
            // ffmpeg may emit a different layout for unusual streams; only
            // compare when the channel counts agree.
            let stats = compare(&reference[..n], &ours[..n], channels);
            for (c, (corr, snr)) in stats.iter().enumerate() {
                println!(
                    "  ch{c}: corr={corr:.6} snr={snr:.2} dB (ffmpeg vs reseeded ffmpeg: {:.2} dB)",
                    floor[c].1
                );
            }
            for (c, &(corr, snr)) in stats.iter().enumerate() {
                let energy: f64 = reference[..n]
                    .iter()
                    .skip(c)
                    .step_by(channels)
                    .map(|&v| f64::from(v).powi(2))
                    .sum();
                if energy < 1e-9 {
                    let ours_energy: f64 = ours[..n]
                        .iter()
                        .skip(c)
                        .step_by(channels)
                        .map(|&v| f64::from(v).powi(2))
                        .sum();
                    assert!(
                        ours_energy < 1e-6,
                        "{name} ch{c}: silent in ffmpeg but not ours"
                    );
                    continue;
                }
                let (fc, fs) = floor[c];
                assert!(
                    corr > 0.99f64.min(fc - 0.01),
                    "{name} ch{c}: corr {corr} (floor {fc})"
                );
                assert!(
                    snr > 35.0f64.min(fs - 3.0),
                    "{name} ch{c}: snr {snr} (floor {fs})"
                );
            }
        }
    }

    #[test]
    fn dependent_substreams_are_skipped() {
        if !have_ffmpeg() {
            return;
        }
        let scratch = Scratch::new("eac3-dep");
        let exprs = vec![voice(440.0, 1.0), voice(660.0, 1.0)];
        let path = encode(
            &scratch.0, "dep.eac3", "eac3", 48_000, "stereo", &exprs, "128k",
        );
        let data = std::fs::read(&path).expect("read stream");
        let mut plain = Ac3Decoder::new();
        let mut with_dep = Ac3Decoder::new();
        for frame in syncframes(&data) {
            // Fake dependent substream (strmtyp = 1) and a second program
            // (substreamid = 1) after every independent frame.
            let mut dep = frame.to_vec();
            dep[2] = (dep[2] & 0x3f) | 0x40;
            let mut prog = frame.to_vec();
            prog[2] = (prog[2] & 0xc7) | 0x08;
            let packet = [frame, &dep, &prog].concat();
            let a = plain.decode(frame, 0.0).expect("decode");
            let b = with_dep.decode(&packet, 0.0).expect("decode");
            assert_eq!(a.len(), 1);
            assert_eq!(a, b, "extra substreams must not change the core output");
        }
    }

    #[test]
    fn corrupt_and_truncated_packets_do_not_panic() {
        let mut dec = Ac3Decoder::new();
        assert!(dec.decode(&[], 0.0).expect("ok").is_empty());
        assert!(dec
            .decode(&[0x0B, 0x77, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff], 0.0)
            .expect("ok")
            .is_empty());
        let mut seed = 0x9e37_79b9u32;
        let mut rnd = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for _ in 0..200 {
            let len = (rnd() % 4000) as usize;
            let mut v: Vec<u8> = (0..len).map(|_| rnd() as u8).collect();
            if len > 8 {
                v[0] = 0x0B;
                v[1] = 0x77;
            }
            let _ = dec.decode(&v, 0.0).expect("never an error");
        }
        if !have_ffmpeg() {
            return;
        }
        let scratch = Scratch::new("corrupt");
        for codec in ["ac3", "eac3"] {
            let exprs = vec![voice(440.0, 1.0), voice(660.0, 1.0)];
            let path = encode(
                &scratch.0,
                &format!("c.{codec}"),
                codec,
                48_000,
                "stereo",
                &exprs,
                "192k",
            );
            let data = std::fs::read(&path).expect("read stream");
            let frames = syncframes(&data);
            let mut dec = Ac3Decoder::new();
            // Truncated frame: silence as long as it.
            let f = frames[3];
            let cut = dec.decode(&f[..f.len() / 2], 0.0).expect("ok");
            assert_eq!(cut.len(), 1);
            assert_eq!(cut[0].samples, vec![0.0; 2 * 1536]);
            // Bit flips: CRC rejects them; still never panics or errors.
            for i in 0..frames.len() {
                let mut g = frames[i].to_vec();
                let at = 8 + (rnd() as usize) % (g.len() - 8);
                g[at] ^= 1 << (rnd() % 8);
                let _ = dec.decode(&g, 0.0).expect("ok");
            }
            // A CRC failure keeps the timeline: one frame of silence.
            let mut g = frames[4].to_vec();
            let mid = g.len() / 2;
            g[mid] ^= 0x10;
            let muted = dec.decode(&g, 1.0).expect("ok");
            assert_eq!(muted.len(), 1, "{codec}: CRC-failed frame muted");
            let m = &muted[0];
            assert_eq!(m.pts_secs, 1.0);
            assert_eq!(m.samples.len() / usize::from(m.channels), 1536);
            assert!(m.samples.iter().all(|&s| s == 0.0));
            // Valid frames still decode afterwards.
            assert_eq!(dec.decode(frames[5], 0.0).expect("ok").len(), 1);
        }
    }

    #[test]
    fn fast_imdct_matches_definition() {
        for n in [256usize, 512] {
            let mut t = Imdct::new(n);
            let x: Vec<f32> = (0..n / 2)
                .map(|k| ((k * 7919 % 113) as f32 / 56.0) - 1.0)
                .collect();
            let mut fast = vec![0.0f32; n / 2];
            t.half(&x, &mut fast);
            for (i, &v) in fast.iter().enumerate() {
                let m = (n / 4 + i) as f64;
                let direct: f64 = x
                    .iter()
                    .enumerate()
                    .map(|(k, &xk)| {
                        f64::from(xk)
                            * (2.0 * std::f64::consts::PI / n as f64
                                * (m + 0.5 + n as f64 / 4.0)
                                * (k as f64 + 0.5))
                                .cos()
                    })
                    .sum();
                assert!(
                    (f64::from(v) + direct).abs() < 1e-3,
                    "n={n} i={i}: {v} vs {}",
                    -direct
                );
            }
        }
    }

    #[test]
    fn output_maps_follow_remixer_layouts() {
        assert_eq!(output_map(7, true).0, 6);
        assert_eq!(output_map(7, false).0, 5);
        assert_eq!(output_map(2, false).0, 2);
        assert_eq!(output_map(1, false).0, 1);
        assert_eq!(output_map(6, false).0, 4);
        assert_eq!(output_map(3, false).0, 3);
        // 3/2.1: L C R Ls Rs LFE -> FL FR FC LFE BL BR.
        let (_, m) = output_map(7, true);
        let slot = |src| m.iter().find(|e| e.0 == src).map(|e| e.1);
        assert_eq!(
            [slot(1), slot(2), slot(3), slot(4), slot(5), slot(6)],
            [Some(0), Some(2), Some(1), Some(4), Some(5), Some(3)]
        );
    }

    #[test]
    fn dependent_71_map_routes_expected_slots() {
        // 5.1 core + 2ch Lrs/Rrs (0x0200) -> FL FR FC LFE BL BR SL SR.
        let (core, dep) = dependent_71_map(7, true, 2, false, true, CHANMAP_LRS_RRS)
            .expect("standard 7.1 mapping");
        let slot = |m: &[Route], src| m.iter().find(|e| e.0 == src).map(|e| e.1);
        assert_eq!(
            [
                slot(core, 1), // L -> FL
                slot(core, 3), // R -> FR
                slot(core, 2), // C -> FC
                slot(core, 6), // LFE -> LFE
                slot(dep, 1),  // Lrs -> BL
                slot(dep, 2),  // Rrs -> BR
                slot(core, 4), // Ls -> SL
                slot(core, 5), // Rs -> SR
            ],
            [
                Some(0),
                Some(1),
                Some(2),
                Some(3),
                Some(4),
                Some(5),
                Some(6),
                Some(7)
            ]
        );
        // 5.1 core + 4ch Ls/Rs/Lrs/Rrs (0x1A00) -> FL FR FC LFE BL BR SL SR,
        // coded as 2/2 or, on discs, as 3/1.
        for acmod in [5, 6] {
            let map = CHANMAP_LS | CHANMAP_RS | CHANMAP_LRS_RRS;
            let (core4, dep4) = dependent_71_map(7, true, acmod, false, true, map)
                .expect("4ch dependent 7.1 mapping");
            assert_eq!(
                [
                    slot(core4, 1),
                    slot(core4, 3),
                    slot(core4, 2),
                    slot(core4, 6),
                    slot(dep4, 3),
                    slot(dep4, 4),
                    slot(dep4, 1),
                    slot(dep4, 2),
                ],
                std::array::from_fn(Some)
            );
        }
        // Unsupported / replacement / missing chanmap -> None (keep clean 5.1).
        assert!(dependent_71_map(7, true, 2, false, false, 0).is_none());
        assert!(dependent_71_map(7, true, 2, false, true, CHANMAP_LS | CHANMAP_RS).is_none());
        assert!(dependent_71_map(7, true, 2, false, true, 0x0400).is_none());
        assert!(dependent_71_map(2, false, 2, false, true, CHANMAP_LRS_RRS).is_none());
        assert!(dependent_71_map(7, true, 2, true, true, CHANMAP_LRS_RRS).is_none());
    }

    struct BitWriter {
        bits: Vec<u8>,
    }

    impl BitWriter {
        fn new() -> Self {
            Self { bits: Vec::new() }
        }

        fn put(&mut self, val: u32, n: u32) {
            for i in (0..n).rev() {
                self.bits.push(((val >> i) & 1) as u8);
            }
        }

        fn copy_from(&mut self, br: &mut Bits, n: u32) -> u32 {
            let v = br.get(n);
            self.put(v, n);
            v
        }

        fn finish_with_crc(&mut self, frame_len_bytes: usize) -> Vec<u8> {
            let target_bits = (frame_len_bytes - 2) * 8;
            if self.bits.len() > target_bits {
                // Only valid if the extra bits are trailing zero padding.
                assert!(
                    self.bits[target_bits..].iter().all(|&b| b == 0),
                    "dependent frame rewrite overflowed non-zero bits"
                );
                self.bits.truncate(target_bits);
            } else {
                self.bits.resize(target_bits, 0);
            }
            let mut out = vec![0u8; frame_len_bytes];
            for (i, chunk) in self.bits.chunks_exact(8).enumerate() {
                let mut byte = 0u8;
                for &bit in chunk {
                    byte = (byte << 1) | bit;
                }
                out[i] = byte;
            }
            let crc = crc16(&out[2..frame_len_bytes - 2]);
            out[frame_len_bytes - 2] = (crc >> 8) as u8;
            out[frame_len_bytes - 1] = crc as u8;
            out
        }
    }

    /// Convert a simple FFmpeg-encoded stereo E-AC-3 independent syncframe
    /// (produced with `-channel_coupling 0`) into a valid E-AC-3 dependent
    /// substream (`strmtyp = 1`, `substreamid = 0`) with the given `chanmap`
    /// (or `chanmape = 0` when `chanmap` is `None`).
    fn stereo_eac3_to_dependent(frame: &[u8], chanmap: Option<u16>) -> Vec<u8> {
        rewritten(frame, Rewrite::Dependent(chanmap))
    }

    #[derive(Clone, Copy, PartialEq)]
    enum Rewrite {
        /// As a dependent substream with this `chanmap`, if any.
        Dependent(Option<u16>),
        /// With the SNR offsets in the blocks instead of for the frame.
        SnrInBlocks,
    }

    fn rewritten(frame: &[u8], how: Rewrite) -> Vec<u8> {
        let dependent = matches!(how, Rewrite::Dependent(_));
        // A word more has room for whatever is added.
        let size = frame.len() + if dependent { 0 } else { 2 };
        let mut br = Bits::new(frame);
        let mut bw = BitWriter::new();
        bw.copy_from(&mut br, 16); // syncword
        let _old_strmtyp = br.get(2);
        bw.put(u32::from(dependent), 2); // strmtyp
        bw.copy_from(&mut br, 3); // substreamid = 0
        br.skip(11); // frmsiz
        bw.put(size as u32 / 2 - 1, 11);
        bw.copy_from(&mut br, 2); // fscod
        let numblkscod = bw.copy_from(&mut br, 2);
        assert_eq!(numblkscod, 3, "expected 6 blocks per frame");
        let acmod = bw.copy_from(&mut br, 3);
        assert_eq!(acmod, 2, "expected stereo frame");
        let lfeon = bw.copy_from(&mut br, 1);
        assert_eq!(lfeon, 0, "expected no LFE");
        let bsid = bw.copy_from(&mut br, 5);
        assert_eq!(bsid, 16, "expected E-AC-3 bsid 16");
        bw.copy_from(&mut br, 5); // dialnorm
        if bw.copy_from(&mut br, 1) != 0 {
            bw.copy_from(&mut br, 8); // compr
        }
        // Insert chanmape / chanmap for dependent substream.
        match how {
            Rewrite::Dependent(Some(cm)) => {
                bw.put(1, 1);
                bw.put(u32::from(cm), 16);
            }
            Rewrite::Dependent(None) => bw.put(0, 1),
            Rewrite::SnrInBlocks => {}
        }
        assert_eq!(bw.copy_from(&mut br, 1), 0, "mixmdate");
        assert_eq!(bw.copy_from(&mut br, 1), 0, "infomdate");
        assert_eq!(bw.copy_from(&mut br, 1), 0, "addbsie");
        // audfrm
        assert_eq!(bw.copy_from(&mut br, 1), 0, "ac3_expstr");
        assert_eq!(bw.copy_from(&mut br, 1), 0, "ahte");
        let snr_str = br.get(2);
        if dependent {
            bw.put(snr_str, 2);
        } else {
            assert_eq!(snr_str, 0, "offsets for the frame");
            bw.put(1, 2);
        }
        assert_eq!(bw.copy_from(&mut br, 1), 0, "transproce");
        let blksw_syn = bw.copy_from(&mut br, 1) != 0;
        let dither_syn = bw.copy_from(&mut br, 1) != 0;
        let bamode_syn = bw.copy_from(&mut br, 1) != 0;
        let fgain_syn = bw.copy_from(&mut br, 1) != 0;
        let dba_syn = bw.copy_from(&mut br, 1) != 0;
        let skip_syn = bw.copy_from(&mut br, 1) != 0;
        assert_eq!(bw.copy_from(&mut br, 1), 0, "spxattene");
        for blk in 0..6 {
            let stre = if blk == 0 {
                1
            } else {
                bw.copy_from(&mut br, 1)
            };
            if stre != 0 {
                assert_eq!(bw.copy_from(&mut br, 1), 0, "cpl_in_use must be 0");
            }
        }
        let mut expstr = [[0u8; 3]; 6];
        for ch in 1..=2 {
            let idx = bw.copy_from(&mut br, 5) as usize;
            for blk in 0..6 {
                expstr[blk][ch] = FRM_EXPSTR[idx][blk];
            }
        }
        // Drop convexpstr (5 * fbw = 10 bits): absent when strmtyp == 1.
        if dependent {
            br.skip(10);
        } else {
            bw.copy_from(&mut br, 10);
        }
        let offsets = if snr_str == 0 { br.get(10) } else { 0 };
        if dependent && snr_str == 0 {
            bw.put(offsets, 10); // csnroffst + fsnroffst
        }
        assert_eq!(bw.copy_from(&mut br, 1), 0, "blkstrtinfo");

        // Parse/copy each of the 6 audio blocks, stripping convsnroffste (1 bit
        // per block when strmtyp == 0).
        let mut core = Core::new();
        core.eac3 = true;
        core.strmtyp = 1;
        core.num_blocks = 6;
        core.set_channels(2, false);
        core.sr_code = ((frame[4] >> 6) & 3) as usize;
        core.sr_shift = 0;
        core.snr_offset_strategy = snr_str;
        core.block_switch_syntax = blksw_syn;
        core.dither_flag_syntax = dither_syn;
        core.bit_allocation_syntax = bamode_syn;
        core.fast_gain_syntax = fgain_syn;
        core.dba_syntax = dba_syn;
        core.skip_syntax = skip_syn;
        if !bamode_syn {
            core.sdecay = SLOW_DECAY[2];
            core.fdecay = FAST_DECAY[1];
            core.sgain = SLOW_GAIN[1];
            core.dbknee = DB_PER_BIT[2];
            core.floor = FLOOR[7];
        }
        for ch in 1..=2 {
            core.dither_flag[ch] = !dither_syn;
            core.fast_gain[ch] = FAST_GAIN[4];
        }
        if snr_str == 0 {
            let mut sbr = Bits::new(frame);
            sbr.pos = br.pos - 11;
            let csnr = (sbr.get(6) as i32 - 15) << 4;
            let snr = (csnr + sbr.get(4) as i32) << 2;
            core.snr_offset[1] = snr;
            core.snr_offset[2] = snr;
        }
        core.exp_strategy = expstr.map(|e| [0, e[1], e[2], 0, 0, 0, 0]);

        for blk in 0..6 {
            if blksw_syn {
                bw.copy_from(&mut br, 2);
            }
            if dither_syn {
                bw.copy_from(&mut br, 2);
            }
            if bw.copy_from(&mut br, 1) != 0 {
                bw.copy_from(&mut br, 8); // dynrng
            }
            if blk == 0 || bw.copy_from(&mut br, 1) != 0 {
                let spx_in_use = bw.copy_from(&mut br, 1) != 0;
                assert!(!spx_in_use, "expected no SPX in helper frame");
            }
            if blk == 0 || bw.copy_from(&mut br, 1) != 0 {
                for _ in 0..4 {
                    bw.copy_from(&mut br, 1);
                }
            }
            for ch in 1..=2 {
                core.start_freq[ch] = 0;
                let s = core.exp_strategy[blk][ch];
                if s != EXP_REUSE {
                    let code = bw.copy_from(&mut br, 6) as usize;
                    core.end_freq[ch] = code * 3 + 73;
                    let gs = 3usize << (s - 1);
                    core.num_exp_groups[ch] = (core.end_freq[ch] + gs - 4) / gs;
                }
            }
            for ch in 1..=2 {
                let s = core.exp_strategy[blk][ch];
                if s == EXP_REUSE {
                    continue;
                }
                let start_pos = br.pos;
                let abs = bw.copy_from(&mut br, 4);
                core.dexps[ch][0] = abs as u8;
                let mut ebr = Bits::new(frame);
                ebr.pos = br.pos;
                Core::decode_exponents(
                    &mut ebr,
                    s.min(EXP_D45),
                    core.num_exp_groups[ch],
                    abs,
                    &mut core.dexps[ch],
                    1,
                )
                .expect("decode exponents");
                while br.pos < ebr.pos {
                    bw.copy_from(&mut br, 1);
                }
                bw.copy_from(&mut br, 2); // gainrng
                let _ = start_pos;
            }
            if bamode_syn && bw.copy_from(&mut br, 1) != 0 {
                core.sdecay = SLOW_DECAY[bw.copy_from(&mut br, 2) as usize];
                core.fdecay = FAST_DECAY[bw.copy_from(&mut br, 2) as usize];
                core.sgain = SLOW_GAIN[bw.copy_from(&mut br, 2) as usize];
                core.dbknee = DB_PER_BIT[bw.copy_from(&mut br, 2) as usize];
                core.floor = FLOOR[bw.copy_from(&mut br, 3) as usize];
            }
            if how == Rewrite::SnrInBlocks {
                if blk == 0 {
                    bw.put(offsets, 10);
                } else {
                    bw.put(0, 1);
                }
            }
            if blk == 0 && snr_str != 0 && bw.copy_from(&mut br, 1) != 0 {
                let csnr = (bw.copy_from(&mut br, 6) as i32 - 15) << 4;
                let mut snr = 0;
                for ch in 1..=2 {
                    if ch == 1 || snr_str == 2 {
                        snr = (csnr + bw.copy_from(&mut br, 4) as i32) << 2;
                    }
                    core.snr_offset[ch] = snr;
                }
            }
            if fgain_syn && bw.copy_from(&mut br, 1) != 0 {
                for ch in 1..=2 {
                    core.fast_gain[ch] = FAST_GAIN[bw.copy_from(&mut br, 3) as usize];
                }
            }
            // Drop convsnroffste (1 bit, plus 10 if set): absent when strmtyp == 1.
            assert_eq!(br.get(1), 0, "unexpected convsnroffste=1");
            if !dependent {
                bw.put(0, 1);
            }
            if dba_syn && bw.copy_from(&mut br, 1) != 0 {
                for ch in 1..=2 {
                    core.dba_mode[ch] = bw.copy_from(&mut br, 2) as u8;
                }
                for ch in 1..=2 {
                    if core.dba_mode[ch] == DBA_NEW {
                        core.dba_nsegs[ch] = bw.copy_from(&mut br, 3) as usize + 1;
                        for seg in 0..core.dba_nsegs[ch] {
                            core.dba_offsets[ch][seg] = bw.copy_from(&mut br, 5) as u8;
                            core.dba_lengths[ch][seg] = bw.copy_from(&mut br, 4) as u8;
                            core.dba_values[ch][seg] = bw.copy_from(&mut br, 3) as u8;
                        }
                    }
                }
            } else if blk == 0 {
                core.dba_mode = [DBA_NONE; MAX_CH];
            }
            if skip_syn && bw.copy_from(&mut br, 1) != 0 {
                let skipl = bw.copy_from(&mut br, 9) as usize;
                for _ in 0..skipl * 8 {
                    bw.copy_from(&mut br, 1);
                }
            }
            for ch in 1..=2 {
                core.calc_psd(ch);
                core.calc_mask(ch).expect("calc_mask");
                core.calc_bap(ch);
            }
            // Copy exact mantissa bits for this block.
            let m_start = br.pos;
            let mut g = MantGroups::default();
            for ch in 1..=2 {
                core.decode_coeffs_ch(&mut br, ch, &mut g);
            }
            let m_end = br.pos;
            br.pos = m_start;
            while br.pos < m_end {
                bw.copy_from(&mut br, 1);
            }
        }
        bw.finish_with_crc(size)
    }

    #[test]
    fn eac3_71_dependent_matches_ffmpeg_and_maps_channels() {
        if !have_ffmpeg() {
            return;
        }
        let scratch = Scratch::new("eac3-71-dep");
        // WAV / SMPTE 7.1 order: FL FR FC LFE BL BR SL SR.
        let freqs_51 = [440.0, 660.0, 880.0, 50.0, 1100.0, 1320.0];
        let freqs_bl_br = [1540.0, 1760.0];
        let freqs_71 = [440.0, 660.0, 880.0, 50.0, 1540.0, 1760.0, 1100.0, 1320.0];
        let exprs_51: Vec<String> = freqs_51.iter().map(|&f| voice(f, 1.0)).collect();
        let exprs_20: Vec<String> = freqs_bl_br.iter().map(|&f| voice(f, 1.0)).collect();
        let core_path = encode_with(
            &scratch.0,
            "core51.eac3",
            "eac3",
            48_000,
            "5.1",
            &exprs_51,
            "384k",
            &[],
        );
        let dep_path = encode_with(
            &scratch.0,
            "dep20.eac3",
            "eac3",
            48_000,
            "stereo",
            &exprs_20,
            "192k",
            &["-channel_coupling", "0"],
        );
        let core_bytes = std::fs::read(&core_path).expect("read core");
        let dep_bytes = std::fs::read(&dep_path).expect("read dep");
        let core_frames = syncframes(&core_bytes);
        let dep_frames = syncframes(&dep_bytes);
        assert_eq!(core_frames.len(), dep_frames.len());

        let mut combined = Vec::new();
        for (c, d) in core_frames.iter().zip(dep_frames.iter()) {
            let dep = stereo_eac3_to_dependent(d, Some(CHANMAP_LRS_RRS));
            assert_eq!(crc16(&dep[2..]), 0, "rewritten dependent CRC");
            combined.extend_from_slice(c);
            combined.extend_from_slice(&dep);
        }
        let combined_path = scratch.0.join("combined71.eac3");
        std::fs::write(&combined_path, &combined).expect("write combined 7.1");

        let ref_combined = reference(&combined_path);
        assert_eq!(
            ref_combined.len(),
            core_frames.len() * 6 * 256 * 8,
            "ffmpeg decoded 8 channels"
        );
        // Assemble the exact 8-channel SMPTE 7.1 oracle from FFmpeg's independent
        // 5.1 core decode (FL FR FC LFE SL SR) and FFmpeg's 2.0 dependent decode (BL BR).
        let ref_core = reference(&core_path);
        let ref_dep = reference(&dep_path);
        let total_samples = core_frames.len() * 6 * 256;
        let mut oracle_71 = Vec::with_capacity(total_samples * 8);
        for i in 0..total_samples {
            let c = &ref_core[i * 6..i * 6 + 6];
            let d = &ref_dep[i * 2..i * 2 + 2];
            // FL FR FC LFE BL BR SL SR
            oracle_71.extend_from_slice(&[c[0], c[1], c[2], c[3], d[0], d[1], c[4], c[5]]);
        }

        for per_packet in [2usize, 4] {
            let mut dec = Ac3Decoder::new();
            let ours = decode_all(&mut dec, &combined, per_packet);
            assert_eq!(ours.rate, 48_000);
            assert_eq!(ours.channels, 8, "7.1 output channels");
            assert_eq!(
                ours.samples.len(),
                oracle_71.len(),
                "sample count vs ffmpeg oracle"
            );
            assert_eq!(
                ours.frames,
                core_frames.len(),
                "one AudioFrame per 7.1 pair"
            );

            let stats = compare(&oracle_71, &ours.samples, 8);
            if per_packet == 2 {
                for (c, (corr, snr)) in stats.iter().enumerate() {
                    println!(
                        "eac3-71-dep: ch{c} ({:>6.1} Hz) corr={corr:.6} snr={snr:.2} dB",
                        freqs_71[c]
                    );
                }
            }
            for (c, &(corr, snr)) in stats.iter().enumerate() {
                assert!(corr > 0.99, "eac3-71-dep ch{c}: corr {corr}");
                assert!(snr > 35.0, "eac3-71-dep ch{c}: snr {snr} dB");
            }
            // Also verify direct agreement with FFmpeg's combined 7.1 decode on
            // FL, FR, FC, LFE, BL, BR (ffmpeg n9.1 zeroes SL and duplicates BL into SR
            // for standalone chanmap=0x0200 streams).
            let combined_stats = compare(&ref_combined, &ours.samples, 8);
            for (c, &(corr, snr)) in combined_stats[..6].iter().enumerate() {
                assert!(corr > 0.99, "eac3-71-dep vs combined ch{c}: corr {corr}");
                assert!(snr > 35.0, "eac3-71-dep vs combined ch{c}: snr {snr} dB");
            }
            // Verify WAV/SMPTE 7.1 channel mapping: FL FR FC LFE BL BR SL SR.
            for (c, &f) in freqs_71.iter().enumerate() {
                let own = tone_power(&ours.samples, 8, c, 48_000, f);
                for (o, &g) in freqs_71.iter().enumerate() {
                    if o != c {
                        let other = tone_power(&ours.samples, 8, c, 48_000, g);
                        assert!(
                            own > other * 100.0,
                            "eac3-71-dep: slot {c} has {g} Hz ({other}) vs own {f} Hz ({own})"
                        );
                    }
                }
            }
        }

        // Verify reset() on a 7.1 stream reproduces identical output from sample 0.
        let mut dec = Ac3Decoder::new();
        let all_frames = syncframes(&combined);
        let second_half: Vec<u8> = all_frames[all_frames.len() / 2..].concat();
        assert!(!dec.decode(&second_half, 1.0).expect("decode").is_empty());
        dec.reset();
        let after_reset = decode_all(&mut dec, &combined, 2);
        assert_eq!(after_reset.channels, 8);
        for (c, (corr, snr)) in compare(&oracle_71, &after_reset.samples, 8)
            .into_iter()
            .enumerate()
        {
            assert!(
                corr > 0.99 && snr > 35.0,
                "eac3-71-dep after reset ch{c}: corr {corr} snr {snr}"
            );
        }
    }

    #[test]
    fn eac3_dependent_edge_cases_and_malformed_frames() {
        if !have_ffmpeg() {
            return;
        }
        let scratch = Scratch::new("eac3-dep-edge");
        let exprs_51: Vec<String> = FREQS_51.iter().map(|&f| voice(f, 1.0)).collect();
        let exprs_20: Vec<String> = [1540.0, 1760.0].iter().map(|&f| voice(f, 1.0)).collect();
        let core_path = encode(
            &scratch.0, "c51.eac3", "eac3", 48_000, "5.1", &exprs_51, "384k",
        );
        let dep_path = encode_with(
            &scratch.0,
            "d20.eac3",
            "eac3",
            48_000,
            "stereo",
            &exprs_20,
            "192k",
            &["-channel_coupling", "0"],
        );
        let core_bytes = std::fs::read(&core_path).expect("read core");
        let dep_bytes = std::fs::read(&dep_path).expect("read dep");
        let core_frames = syncframes(&core_bytes);
        let dep_frames = syncframes(&dep_bytes);

        let dep_71 = stereo_eac3_to_dependent(dep_frames[0], Some(CHANMAP_LRS_RRS));
        let dep_ls_rs = stereo_eac3_to_dependent(dep_frames[0], Some(CHANMAP_LS | CHANMAP_RS));
        let dep_lc_rc = stereo_eac3_to_dependent(dep_frames[0], Some(0x0400));
        let dep_no_map = stereo_eac3_to_dependent(dep_frames[0], None);

        // Orphan dependent frame: skipped cleanly, no output.
        let mut dec = Ac3Decoder::new();
        assert!(dec.decode(&dep_71, 0.0).expect("ok").is_empty());

        // Unsupported / replacement / absent chanmap: clean 5.1 fallback.
        for dep in [&dep_ls_rs, &dep_lc_rc, &dep_no_map] {
            let mut dec = Ac3Decoder::new();
            let pkt = [core_frames[0], dep.as_slice()].concat();
            let out = dec.decode(&pkt, 0.0).expect("ok");
            assert_eq!(out.len(), 1);
            assert_eq!(out[0].channels, 6);
        }

        // Truncated dependent frame after core: core still emits cleanly as 5.1.
        let mut dec = Ac3Decoder::new();
        let pkt = [core_frames[0], &dep_71[..dep_71.len() / 2]].concat();
        let out = dec.decode(&pkt, 0.0).expect("ok");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].channels, 6);

        // CRC-corrupted dependent frame: core emits as 5.1, next valid pair emits as 7.1.
        let mut bad_dep = dep_71.clone();
        bad_dep[12] ^= 0xff;
        let dep_71_next = stereo_eac3_to_dependent(dep_frames[1], Some(CHANMAP_LRS_RRS));
        let mut dec = Ac3Decoder::new();
        let pkt = [
            core_frames[0],
            bad_dep.as_slice(),
            core_frames[1],
            dep_71_next.as_slice(),
        ]
        .concat();
        let out = dec.decode(&pkt, 0.0).expect("ok");
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].channels, 6);
        assert_eq!(out[1].channels, 8);
    }

    #[test]
    fn a_disc_71_is_an_ac3_frame_and_an_extension() {
        if !have_ffmpeg() {
            return;
        }
        let scratch = Scratch::new("disc-71");
        let core: Vec<String> = FREQS_51.iter().map(|&f| voice(f, 1.0)).collect();
        let backs: Vec<String> = [1540.0, 1760.0].iter().map(|&f| voice(f, 1.0)).collect();
        let core = encode(&scratch.0, "c.ac3", "ac3", 48_000, "5.1", &core, "448k");
        let backs = encode_with(
            &scratch.0,
            "d.eac3",
            "eac3",
            48_000,
            "stereo",
            &backs,
            "192k",
            &["-channel_coupling", "0"],
        );
        let (ref_core, ref_backs) = (reference(&core), reference(&backs));
        let core = std::fs::read(&core).expect("read core");
        let backs = std::fs::read(&backs).expect("read extension");
        let packets: Vec<Vec<u8>> = syncframes(&core)
            .iter()
            .zip(syncframes(&backs))
            .map(|(c, d)| {
                let d = stereo_eac3_to_dependent(d, Some(CHANMAP_LRS_RRS));
                [c, d.as_slice()].concat()
            })
            .collect();
        let mut dec = Ac3Decoder::new();
        let mut ours = Vec::new();
        for p in &packets {
            let out = dec.decode(p, 0.0).expect("ok");
            assert_eq!((out.len(), out[0].channels), (1, 8));
            ours.extend_from_slice(&out[0].samples);
        }
        // FL FR FC LFE BL BR SL SR, the core's surrounds at the sides.
        let whole: Vec<f32> = ref_core
            .chunks_exact(6)
            .zip(ref_backs.chunks_exact(2))
            .flat_map(|(c, b)| [c[0], c[1], c[2], c[3], b[0], b[1], c[4], c[5]])
            .collect();
        assert_eq!(ours.len(), whole.len());
        for (ch, (corr, snr)) in compare(&whole, &ours, 8).into_iter().enumerate() {
            assert!(corr > 0.99 && snr > 35.0, "ch{ch}: corr {corr} snr {snr}");
        }
    }

    #[cfg(feature = "webos")]
    #[test]
    fn a_disc_71_is_known_by_its_core() {
        let ac3: &[u8] = include_bytes!("silence.ac3");
        let mut dep = include_bytes!("silence.eac3").to_vec();
        dep[2] = (dep[2] & 0x3f) | 0x40;
        let disc = [ac3, &dep].concat();
        let info = packet_info(&disc).expect("whole frames");
        assert!(!info.eac3);
        assert!((info.secs - 0.032).abs() < 1e-9, "{info:?}");
        assert_eq!(ac3_alone(&disc), ac3);
        // An extension of E-AC-3 stays with it.
        let stream = [&include_bytes!("silence.eac3")[..], &dep].concat();
        assert!(packet_info(&stream).expect("whole frames").eac3);
        // Two that play by themselves and are not of a kind are no packet.
        assert!(packet_info(&[ac3, include_bytes!("silence.eac3")].concat()).is_none());
    }

    #[test]
    fn the_hybrid_codebooks_begin_and_end_as_printed() {
        // TS 102 366, Table E.3.4.
        assert_eq!(VQ_HEBAP4[0], [22787, 5568, -5658, -156, -506, -33]);
        assert_eq!(VQ_HEBAP4[31], [7788, 1462, 18395, 15296, -15763, -1131]);
    }

    #[test]
    fn the_finest_hybrid_quantisers_are_all_but_exact() {
        for (hebap, bits, m, want) in [
            (19u8, 16, 12_345i32, 12_345 << 8),
            (19, 16, -20_000, -20_000 << 8),
            (
                17,
                12,
                1000,
                (1000 << 12) + ((8i64 * (1000 << 12)) >> 15) as i32,
            ),
        ] {
            let mut core = Core::new();
            core.start_freq[1] = 0;
            core.end_freq[1] = 1;
            core.bap[1][0] = hebap;
            let mut bw = BitWriter::new();
            bw.put(0, 2); // no gains
            bw.put(m as u32 & ((1u32 << bits) - 1), bits);
            bw.bits.resize(256, 0);
            let bytes: Vec<u8> = bw
                .bits
                .chunks_exact(8)
                .map(|b| b.iter().fold(0, |v, &bit| v << 1 | bit))
                .collect();
            core.decode_aht_ch(&mut Bits::new(&bytes), 1);
            // Only the first of the six: the same in every block.
            assert_eq!(core.pre_mantissa[1][0], [want; 6], "hebap {hebap}");
        }
    }

    #[test]
    fn coupled_channels_have_a_noise_of_their_own() {
        let mut core = Core::new();
        core.start_freq[CPL] = 37;
        core.end_freq[CPL] = 133;
        core.num_cpl_bands = 8;
        core.cpl_band_sizes = [12; 22];
        core.channel_in_cpl[1..=2].fill(true);
        core.cpl_coords = [[1.0; 22]; MAX_CH];
        core.dither_flag[1..=2].fill(true);
        core.uncouple();
        let (l, r) = (core.coeffs[1], core.coeffs[2]);
        let power = |x: &[f32; 256], y: &[f32; 256]| -> f32 {
            x[37..133].iter().zip(&y[37..133]).map(|(a, b)| a * b).sum()
        };
        let correlation = power(&l, &r) / (power(&l, &l) * power(&r, &r)).sqrt();
        assert!(correlation.abs() < 0.4, "{correlation}");
        // None where a channel does not want any.
        core.dither_flag[2] = false;
        core.uncouple();
        assert!(core.coeffs[1][37..133].iter().all(|&c| c != 0.0));
        assert!(core.coeffs[2][37..133].iter().all(|&c| c == 0.0));
    }

    #[test]
    fn snr_offsets_in_the_blocks_are_read() {
        if !have_ffmpeg() {
            return;
        }
        let scratch = Scratch::new("snr-blocks");
        let path = encode_with(
            &scratch.0,
            "s.eac3",
            "eac3",
            48_000,
            "stereo",
            &[voice(440.0, 1.0), voice(660.0, 1.0)],
            "192k",
            &["-channel_coupling", "0"],
        );
        let data = std::fs::read(&path).expect("read stream");
        let (mut plain, mut blocks) = (Ac3Decoder::new(), Ac3Decoder::new());
        for frame in syncframes(&data) {
            let a = plain.decode(frame, 0.0).expect("ok");
            let b = blocks
                .decode(&rewritten(frame, Rewrite::SnrInBlocks), 0.0)
                .expect("ok");
            assert!(!plain.concealed() && !blocks.concealed());
            assert!(a == b, "the same sound, said in another way");
        }
    }

    #[test]
    fn a_frame_begins_with_the_default_bands() {
        if !have_ffmpeg() {
            return;
        }
        let scratch = Scratch::new("bands");
        let path = encode(
            &scratch.0,
            "b.eac3",
            "eac3",
            48_000,
            "stereo",
            &[voice(440.0, 1.0), voice(660.0, 1.0)],
            "192k",
        );
        let data = std::fs::read(&path).expect("read stream");
        let h = peek_header(&data).expect("header");
        let mut core = Core::new();
        // What the frame before sent for itself.
        core.cpl_band_struct = [1; 18];
        core.spx_band_struct = [0; 17];
        core.parse_header(&mut Bits::new(&data), &h).expect("ok");
        assert_eq!(core.cpl_band_struct, DEFAULT_CPL_BAND_STRUCT);
        assert_eq!(core.spx_band_struct, DEFAULT_SPX_BAND_STRUCT);
        // Coupling that begins in a later block and says nothing of bands.
        let mut sizes = [0; 22];
        let n = Core::band_structure(
            &mut Bits::new(&[0]),
            true,
            0,
            18,
            &mut core.cpl_band_struct,
            &mut sizes,
        );
        let joined = DEFAULT_CPL_BAND_STRUCT.iter().filter(|&&b| b != 0).count();
        assert_eq!(n, 18 - joined);
    }

    #[test]
    fn a_programme_leaves_nothing_to_the_next() {
        if !have_ffmpeg() {
            return;
        }
        let scratch = Scratch::new("programmes");
        let stereo = encode_with(
            &scratch.0,
            "2.eac3",
            "eac3",
            48_000,
            "stereo",
            &[voice(4200.0, 1.0), voice(6000.0, 1.0)],
            "128k",
            &["-channel_coupling", "1", "-cpl_start_band", "0"],
        );
        let mono = encode(
            &scratch.0,
            "1.eac3",
            "eac3",
            48_000,
            "mono",
            &[voice(5000.0, 1.0)],
            "96k",
        );
        let stereo = std::fs::read(&stereo).expect("read stereo");
        let reference = reference(&mono);
        let mono = std::fs::read(&mono).expect("read mono");
        let mut dec = Ac3Decoder::new();
        decode_all(&mut dec, &stereo, 1);
        assert!(dec.core.stats.coupling > 0, "coupling exercised");
        let ours = decode_all(&mut dec, &mono, 1);
        assert_eq!(ours.channels, 1);
        assert!(!dec.concealed());
        let (corr, snr) = compare(&reference, &ours.samples, 1)[0];
        assert!(corr > 0.99 && snr > 35.0, "corr {corr} snr {snr}");
        // And phase flags of a stereo programme do not turn the centre of
        // the 5.1 one after it round.
        dec.core.phase_flags = [true; 22];
        dec.core.phase_flags_in_use = true;
        let h = FrameHeader {
            acmod: 7,
            lfe_on: true,
            sample_rate: 48_000,
            ..FrameHeader::default()
        };
        assert!(dec.core.begins(&h));
        assert!(!dec.core.phase_flags_in_use && !dec.core.phase_flags[0]);
        assert!(!dec.core.begins(&h));
    }

    #[test]
    fn a_damaged_frame_fades_out_and_keeps_its_time() {
        if !have_ffmpeg() {
            return;
        }
        let scratch = Scratch::new("fades");
        for codec in ["ac3", "eac3"] {
            // Deep, so that a sample is close to the one after it.
            let path = encode(
                &scratch.0,
                &format!("f.{codec}"),
                codec,
                48_000,
                "stereo",
                &["0.7*cos(2*PI*60*t)".into(), "0.7*sin(2*PI*50*t)".into()],
                "192k",
            );
            let data = std::fs::read(&path).expect("read stream");
            let frames = syncframes(&data);
            for damage in ["flipped", "cut", "no head"] {
                let mut dec = Ac3Decoder::new();
                let mut before = Vec::new();
                for f in &frames[..20] {
                    before = dec.decode(f, 0.0).expect("ok")[0].samples.clone();
                    assert!(!dec.concealed());
                }
                let mut bad = frames[20].to_vec();
                match damage {
                    "flipped" => bad[100] ^= 4,
                    "cut" => bad.truncate(300),
                    _ => bad[0] = 0,
                }
                let out = dec.decode(&bad, 1.0).expect("ok");
                assert!(dec.concealed(), "{codec} {damage}");
                assert_eq!(out.len(), 1, "{codec} {damage}");
                assert_eq!((out[0].channels, out[0].pts_secs), (2, 1.0));
                let faded = &out[0].samples;
                assert_eq!(faded.len(), before.len(), "{codec} {damage}");
                for ch in 0..2 {
                    let step = faded[ch] - before[before.len() - 2 + ch];
                    assert!(step.abs() < 0.03, "{codec} {damage}: a step of {step}");
                }
                assert!(faded[2 * 256..].iter().all(|&s| s.abs() < 1e-6));
                // And the next one comes in as softly.
                let next = dec.decode(frames[21], 2.0).expect("ok");
                assert!(!dec.concealed());
                assert!(next[0].samples[..2].iter().all(|s| s.abs() < 0.03));
            }
        }
    }
}
