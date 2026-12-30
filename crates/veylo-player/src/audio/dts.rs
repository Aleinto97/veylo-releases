//! Pure-Rust DTS Coherent Acoustics core decoder (ETSI TS 102 114).
//!
//! Decodes the core substream of DTS packets (16-bit big/little endian and
//! 14-bit big/little endian bitstreams) to interleaved `f32` in the WAV /
//! SMPTE channel order [`super::mix::Remixer`] expects. Anything after the
//! core frame (XCH / XXCH / X96 core extensions, the DTS-HD extension
//! substream with XLL / XBR / LBR) is skipped, so DTS-HD MA and HRA streams
//! play their lossy 5.1 core.
//!
//! Signal path: frame header -> primary audio coding header -> per subframe
//! side information and quantised subband samples (Huffman, block codes or
//! raw) -> dequantisation, high frequency VQ, 4-tap ADPCM, joint intensity
//! -> 32-band QMF synthesis (perfect or non-perfect reconstruction window)
//! plus 64x / 128x LFE interpolation -> sum/difference decoding -> speaker
//! remap. Integer arithmetic before the filter bank follows the reference
//! fixed-point rules, so output matches other conforming decoders closely.

use std::fmt;
use std::sync::OnceLock;
use veylo_base::log;

use crate::{AudioFrame, Result};

#[path = "dts_tables.rs"]
mod dts_tables;
use dts_tables::*;

const SYNC_CORE_BE: u32 = 0x7FFE_8001;
const SYNC_CORE_LE: u32 = 0xFE7F_0180;
const SYNC_CORE_14B_BE: u32 = 0x1FFF_E800;
const SYNC_CORE_14B_LE: u32 = 0xFF1F_00E8;

/// Primary channels the core can carry (3/2 layout).
const MAX_CHANNELS: usize = 5;
const SUBBANDS: usize = 32;
const SUBBAND_SAMPLES: usize = 8;
const ADPCM_COEFFS: usize = 4;
const LFE_HISTORY: usize = 8;
const ABITS_MAX: i32 = 26;
const CODE_BOOKS: usize = 10;
const PCMBLOCK_SAMPLES: usize = 32;

const SAMPLE_RATES: [u32; 16] = [
    0, 8000, 16000, 32000, 0, 0, 11025, 22050, 44100, 0, 0, 12000, 24000, 48000, 0, 0,
];
/// Primary channel count for each audio channel arrangement (AMODE).
const AMODE_CHANNELS: [usize; 10] = [1, 2, 2, 2, 2, 3, 3, 4, 4, 5];
const BITS_PER_SAMPLE: [u32; 8] = [16, 16, 20, 20, 0, 24, 24, 0];
const QUANT_INDEX_SEL_NBITS: [u32; CODE_BOOKS] = [1, 2, 2, 2, 2, 3, 3, 3, 3, 3];
const QUANT_INDEX_GROUP_SIZE: [usize; CODE_BOOKS] = [1, 3, 3, 3, 3, 7, 7, 7, 7, 7];
const BITALLOC_SIZES: [usize; CODE_BOOKS] = [3, 5, 7, 9, 13, 17, 25, 33, 65, 129];
const BITALLOC_OFFSETS: [i32; CODE_BOOKS] = [-1, -2, -3, -4, -6, -8, -12, -16, -32, -64];
const BLOCK_CODE_NBITS: [u32; 7] = [7, 10, 12, 13, 15, 17, 19];

// DTS speaker positions used by the core.
const SPK_C: usize = 0;
const SPK_L: usize = 1;
const SPK_R: usize = 2;
const SPK_LS: usize = 3;
const SPK_RS: usize = 4;
const SPK_LFE: usize = 5;
const SPK_CS: usize = 6;
const SPEAKERS: usize = 7;

/// Primary channel -> speaker for each AMODE (DTS transmission order).
const PRM_CH_TO_SPKR: [&[usize]; 10] = [
    &[SPK_C],
    &[SPK_L, SPK_R],
    &[SPK_L, SPK_R],
    &[SPK_L, SPK_R],
    &[SPK_L, SPK_R],
    &[SPK_C, SPK_L, SPK_R],
    &[SPK_L, SPK_R, SPK_CS],
    &[SPK_C, SPK_L, SPK_R, SPK_CS],
    &[SPK_L, SPK_R, SPK_LS, SPK_RS],
    &[SPK_C, SPK_L, SPK_R, SPK_LS, SPK_RS],
];

/// Why a packet was not decoded. Only ever logged.
type DecodeResult<T> = std::result::Result<T, &'static str>;

// ---------------------------------------------------------------------------
// Bit reader and Huffman code books
// ---------------------------------------------------------------------------

/// MSB-first reader. Reads past the end yield zero bits; callers check
/// [`Bits::overrun`] at the points the bitstream syntax allows.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Up to 32 bits, unsigned.
    fn get(&mut self, n: u32) -> u32 {
        let v = self.peek(n);
        self.pos += n as usize;
        v
    }

    /// The next `n` (<= 32) bits without consuming them; zero bits past the
    /// end.
    #[inline(always)]
    fn peek(&self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let byte = self.pos >> 3;
        // One big-endian 64-bit load; the tail of the frame (and reads past
        // it, which `check` later reports) fall back to zero padding.
        let acc = match self.data.get(byte..byte + 8) {
            Some(w) => u64::from_be_bytes(w.try_into().expect("8-byte window")),
            None => {
                let mut buf = [0u8; 8];
                if let Some(tail) = self.data.get(byte..) {
                    buf[..tail.len()].copy_from_slice(tail);
                }
                u64::from_be_bytes(buf)
            }
        };
        ((acc << (self.pos & 7)) >> (64 - n)) as u32
    }

    fn bit(&mut self) -> bool {
        self.get(1) != 0
    }

    /// `n` bits (1..=32), two's complement.
    fn get_signed(&mut self, n: u32) -> i32 {
        let v = self.get(n);
        ((v << (32 - n)) as i32) >> (32 - n)
    }

    fn skip(&mut self, n: usize) {
        self.pos += n;
    }

    fn overrun(&self) -> bool {
        self.pos > self.data.len() * 8
    }

    fn check(&self) -> DecodeResult<()> {
        if self.overrun() {
            Err("truncated frame")
        } else {
            Ok(())
        }
    }
}

/// Binary decoding tree of one prefix code book.
struct Vlc {
    /// Children of each inner node: `0` = no code, `LEAF | i` = symbol `i`,
    /// otherwise the index of the next inner node (the root is node 0).
    nodes: Vec<[u32; 2]>,
    symbols: Vec<i32>,
    /// Peek table indexed by the next `PEEK_BITS` bits: `len << 16 |
    /// symbol` (a 16-bit two's complement value) for codes of at most
    /// `PEEK_BITS` bits, `0` for longer or invalid ones (the tree decides).
    peek: Vec<u32>,
}

const LEAF: u32 = 1 << 31;
/// Width of the Huffman peek table.
const PEEK_BITS: u32 = 10;

impl Vlc {
    /// Build from `(symbol, code length)` pairs listed in code order: codes
    /// are assigned canonically left to right, as the reference tables do.
    fn from_lengths(src: &[(u8, u8)], offset: i32) -> Self {
        let mut vlc = Vlc {
            nodes: vec![[0, 0]],
            symbols: Vec::with_capacity(src.len()),
            peek: vec![0; 1 << PEEK_BITS],
        };
        let mut code: u64 = 0;
        for &(sym, len) in src {
            let len = u32::from(len);
            if len == 0 || len > 32 {
                continue;
            }
            let value = (code >> (32 - len)) as u32;
            code += 1u64 << (32 - len);
            if len <= PEEK_BITS {
                let symbol = i32::from(sym) + offset;
                if let Ok(symbol) = i16::try_from(symbol) {
                    let first = (value << (PEEK_BITS - len)) as usize;
                    let entry = len << 16 | u32::from(symbol as u16);
                    vlc.peek[first..first + (1 << (PEEK_BITS - len))].fill(entry);
                }
            }
            let mut node = 0usize;
            for depth in (0..len).rev() {
                let b = ((value >> depth) & 1) as usize;
                if depth == 0 {
                    vlc.nodes[node][b] = LEAF | vlc.symbols.len() as u32;
                    vlc.symbols.push(i32::from(sym) + offset);
                } else {
                    let next = vlc.nodes[node][b];
                    node = if next == 0 || next & LEAF != 0 {
                        vlc.nodes.push([0, 0]);
                        let idx = vlc.nodes.len() - 1;
                        vlc.nodes[node][b] = idx as u32;
                        idx
                    } else {
                        next as usize
                    };
                }
            }
        }
        vlc
    }

    #[inline]
    fn decode(&self, bits: &mut Bits) -> DecodeResult<i32> {
        let entry = self.peek[bits.peek(PEEK_BITS) as usize];
        if entry != 0 {
            bits.pos += (entry >> 16) as usize;
            return Ok(i32::from(entry as u16 as i16));
        }
        self.decode_tree(bits)
    }

    /// Bit-by-bit walk: codes longer than the peek table, and the error
    /// cases.
    fn decode_tree(&self, bits: &mut Bits) -> DecodeResult<i32> {
        let mut node = 0usize;
        for _ in 0..32 {
            let next = self.nodes[node][usize::from(bits.bit())];
            if next == 0 {
                return Err("invalid Huffman code");
            }
            if next & LEAF != 0 {
                return Ok(self.symbols[(next & !LEAF) as usize]);
            }
            node = next as usize;
        }
        Err("invalid Huffman code")
    }
}

struct CodeBooks {
    /// `[abits - 1][quant index select]`.
    quant_index: Vec<Vec<Vlc>>,
    bit_allocation: Vec<Vlc>,
    scale_factor: Vec<Vlc>,
    transition_mode: Vec<Vlc>,
}

fn code_books() -> &'static CodeBooks {
    static BOOKS: OnceLock<CodeBooks> = OnceLock::new();
    BOOKS.get_or_init(|| {
        let mut src: &[(u8, u8)] = &VLC_SRC;
        let mut take = |n: usize, offset: i32| {
            let (head, rest) = src.split_at(n);
            src = rest;
            Vlc::from_lengths(head, offset)
        };
        let quant_index = (0..CODE_BOOKS)
            .map(|i| {
                (0..QUANT_INDEX_GROUP_SIZE[i])
                    .map(|_| take(BITALLOC_SIZES[i], BITALLOC_OFFSETS[i]))
                    .collect()
            })
            .collect();
        let bit_allocation = (0..5).map(|_| take(12, 1)).collect();
        let scale_factor = (0..5).map(|_| take(129, -64)).collect();
        let transition_mode = (0..4).map(|_| take(4, 0)).collect();
        CodeBooks {
            quant_index,
            bit_allocation,
            scale_factor,
            transition_mode,
        }
    })
}

// ---------------------------------------------------------------------------
// Fixed-point helpers (reference decoder arithmetic)
// ---------------------------------------------------------------------------

fn norm(a: i64, bits: u32) -> i32 {
    if bits > 0 {
        ((a + (1i64 << (bits - 1))) >> bits) as i32
    } else {
        a as i32
    }
}

fn clip23(a: i32) -> i32 {
    a.clamp(-(1 << 23), (1 << 23) - 1)
}

fn mul(a: i32, b: i32, bits: u32) -> i32 {
    norm(i64::from(a) * i64::from(b), bits)
}

/// Scale quantised samples by step size and scale factor into Q23 subband
/// samples.
fn dequantize(out: &mut [i32], input: &[i32], step_size: i32, scale: i32) {
    let mut step_scale = i64::from(step_size) * i64::from(scale);
    let mut shift = 0u32;
    // Limit the scale factor resolution to 22 bits.
    if step_scale > (1 << 23) {
        shift = 63 - (step_scale >> 23).leading_zeros() + 1;
        step_scale >>= shift;
    }
    for (o, &i) in out.iter_mut().zip(input) {
        *o = clip23(norm(i64::from(i) * step_scale, 22u32.saturating_sub(shift)));
    }
}

// ---------------------------------------------------------------------------
// Bitstream normalisation
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Packing {
    Be16,
    Le16,
    Be14,
    Le14,
}

fn find_sync(data: &[u8]) -> Option<(usize, Packing)> {
    (0..data.len().saturating_sub(3)).find_map(|p| packing_at(&data[p..]).map(|k| (p, k)))
}

fn packing_at(data: &[u8]) -> Option<Packing> {
    let w = u32::from_be_bytes(data.get(..4)?.try_into().ok()?);
    match w {
        SYNC_CORE_BE => Some(Packing::Be16),
        SYNC_CORE_LE => Some(Packing::Le16),
        // 14-bit streams: the next word also starts with the sync pattern.
        SYNC_CORE_14B_BE
            if data
                .get(4..6)
                .is_some_and(|b| b[0] == 0x07 && b[1] & 0xF0 == 0xF0) =>
        {
            Some(Packing::Be14)
        }
        SYNC_CORE_14B_LE
            if data
                .get(4..6)
                .is_some_and(|b| b[1] == 0x07 && b[0] & 0xF0 == 0xF0) =>
        {
            Some(Packing::Le14)
        }
        _ => None,
    }
}

/// Rewrite the stream at `src` (starting at a sync word) as plain 16-bit
/// big-endian bytes.
fn normalize(src: &[u8], packing: Packing, out: &mut Vec<u8>) {
    out.clear();
    match packing {
        Packing::Be16 => out.extend_from_slice(src),
        Packing::Le16 => {
            for pair in src.chunks(2) {
                if let [a, b] = *pair {
                    out.extend_from_slice(&[b, a]);
                }
            }
        }
        Packing::Be14 | Packing::Le14 => {
            let mut acc = 0u32;
            let mut nbits = 0u32;
            for pair in src.chunks_exact(2) {
                let word = if packing == Packing::Be14 {
                    u16::from_be_bytes([pair[0], pair[1]])
                } else {
                    u16::from_le_bytes([pair[0], pair[1]])
                };
                acc = (acc << 14) | u32::from(word & 0x3FFF);
                nbits += 14;
                while nbits >= 8 {
                    nbits -= 8;
                    out.push((acc >> nbits) as u8);
                }
                acc &= (1 << nbits) - 1;
            }
            if nbits > 0 {
                out.push((acc << (8 - nbits)) as u8);
            }
        }
    }
}

/// Bytes of the packed stream that carry `frame_size` normalised bytes.
fn packed_len(frame_size: usize, packing: Packing) -> usize {
    match packing {
        Packing::Be16 | Packing::Le16 => frame_size,
        Packing::Be14 | Packing::Le14 => (frame_size * 8).div_ceil(14) * 2,
    }
}

// ---------------------------------------------------------------------------
// Frame state
// ---------------------------------------------------------------------------

/// Core frame header (5.3.1).
#[derive(Debug, Default, Clone)]
struct FrameHeader {
    crc_present: bool,
    /// Subband samples per subband (NBLKS + 1), a multiple of 8.
    npcmblocks: usize,
    /// Core frame size in bytes (FSIZE + 1).
    frame_size: usize,
    amode: usize,
    sample_rate: u32,
    /// Bit rate index; 31 selects the lossless quantiser table.
    rate: u32,
    drc_present: bool,
    sync_ssf: bool,
    /// 0 = no LFE, 1 = 128x interpolation, 2 = 64x interpolation.
    lfe: u32,
    predictor_history: bool,
    filter_perfect: bool,
    sumdiff_front: bool,
    sumdiff_surround: bool,
}

fn parse_frame_header(bits: &mut Bits) -> DecodeResult<FrameHeader> {
    if bits.get(32) != SYNC_CORE_BE {
        return Err("missing core sync word");
    }
    let mut h = FrameHeader::default();
    let _normal_frame = bits.bit();
    if bits.get(5) + 1 != PCMBLOCK_SAMPLES as u32 {
        return Err("deficit sample frames are not supported");
    }
    h.crc_present = bits.bit();
    h.npcmblocks = bits.get(7) as usize + 1;
    if h.npcmblocks % SUBBAND_SAMPLES != 0 {
        return Err("unsupported number of PCM sample blocks");
    }
    h.frame_size = bits.get(14) as usize + 1;
    if h.frame_size < 96 {
        return Err("invalid core frame size");
    }
    h.amode = bits.get(6) as usize;
    if h.amode >= AMODE_CHANNELS.len() {
        return Err("unsupported audio channel arrangement");
    }
    h.sample_rate = SAMPLE_RATES[bits.get(4) as usize];
    if h.sample_rate == 0 {
        return Err("invalid core sampling frequency");
    }
    h.rate = bits.get(5);
    if bits.bit() {
        return Err("reserved header bit set");
    }
    h.drc_present = bits.bit();
    let _timestamp = bits.bit();
    let _aux = bits.bit();
    let _hdcd = bits.bit();
    let _ext_audio_id = bits.get(3);
    let _ext_audio = bits.bit();
    h.sync_ssf = bits.bit();
    h.lfe = bits.get(2);
    if h.lfe == 3 {
        return Err("invalid LFE flag");
    }
    h.predictor_history = bits.bit();
    if h.crc_present {
        bits.skip(16);
    }
    h.filter_perfect = bits.bit();
    let _version = bits.get(4);
    let _copy_history = bits.get(2);
    if BITS_PER_SAMPLE[bits.get(3) as usize] == 0 {
        return Err("invalid source PCM resolution");
    }
    h.sumdiff_front = bits.bit();
    h.sumdiff_surround = bits.bit();
    let _dialnorm = bits.get(4);
    Ok(h)
}

/// Primary audio coding header and side information of the frame being
/// decoded (5.3.2, 5.4.1).
struct Side {
    nsubframes: usize,
    nchannels: usize,
    nsubbands: [usize; MAX_CHANNELS],
    vq_start: [usize; MAX_CHANNELS],
    joint_intensity: [usize; MAX_CHANNELS],
    transition_mode_sel: [usize; MAX_CHANNELS],
    scale_factor_sel: [usize; MAX_CHANNELS],
    bit_allocation_sel: [usize; MAX_CHANNELS],
    quant_index_sel: [[usize; CODE_BOOKS]; MAX_CHANNELS],
    scale_factor_adj: [[i32; CODE_BOOKS]; MAX_CHANNELS],
    nsubsubframes: usize,
    prediction_mode: [[bool; SUBBANDS]; MAX_CHANNELS],
    prediction_vq: [[usize; SUBBANDS]; MAX_CHANNELS],
    bit_allocation: [[i32; SUBBANDS]; MAX_CHANNELS],
    transition_mode: [[usize; SUBBANDS]; MAX_CHANNELS],
    scale_factors: [[[i32; 2]; SUBBANDS]; MAX_CHANNELS],
    joint_scale_sel: [usize; MAX_CHANNELS],
    joint_scale_factors: [[i32; SUBBANDS]; MAX_CHANNELS],
}

impl Side {
    fn new() -> Self {
        Side {
            nsubframes: 0,
            nchannels: 0,
            nsubbands: [0; MAX_CHANNELS],
            vq_start: [0; MAX_CHANNELS],
            joint_intensity: [0; MAX_CHANNELS],
            transition_mode_sel: [0; MAX_CHANNELS],
            scale_factor_sel: [0; MAX_CHANNELS],
            bit_allocation_sel: [0; MAX_CHANNELS],
            quant_index_sel: [[0; CODE_BOOKS]; MAX_CHANNELS],
            scale_factor_adj: [[0; CODE_BOOKS]; MAX_CHANNELS],
            nsubsubframes: 0,
            prediction_mode: [[false; SUBBANDS]; MAX_CHANNELS],
            prediction_vq: [[0; SUBBANDS]; MAX_CHANNELS],
            bit_allocation: [[0; SUBBANDS]; MAX_CHANNELS],
            transition_mode: [[0; SUBBANDS]; MAX_CHANNELS],
            scale_factors: [[[0; 2]; SUBBANDS]; MAX_CHANNELS],
            joint_scale_sel: [0; MAX_CHANNELS],
            joint_scale_factors: [[0; SUBBANDS]; MAX_CHANNELS],
        }
    }
}

/// QMF synthesis history of one channel.
#[derive(Clone)]
struct Synth {
    /// Ring of the last 16 inverse-MDCT outputs (512 samples).
    hist1: [f32; 512],
    /// Overlap carried to the next block.
    hist2: [f32; 32],
    offset: usize,
}

impl Synth {
    fn new() -> Self {
        Synth {
            hist1: [0.0; 512],
            hist2: [0.0; 32],
            offset: 0,
        }
    }

    /// Turn one sample from each of the 32 subbands into 32 PCM samples.
    fn run(&mut self, input: &[f32; 32], window: &[f32; 512], out: &mut [f32], scale: f32) {
        let off = self.offset;
        imdct_half_32(input, &mut self.hist1[off..off + 32]);
        let buf = &self.hist1;
        let mut a: [f32; 16] = self.hist2[..16].try_into().expect("16 samples");
        let mut b: [f32; 16] = self.hist2[16..].try_into().expect("16 samples");
        let mut c = [0.0f32; 16];
        let mut d = [0.0f32; 16];
        // Eight 64-tap rows, newest first; the outputs accumulate in row
        // order, so the sums are the same as an output-by-output loop.
        for j in (0..512).step_by(64) {
            let base = (off + j) & 511;
            let blk: &[f32; 32] = buf[base..base + 32].try_into().expect("32 samples");
            let w: &[f32; 64] = window[j..j + 64].try_into().expect("64 taps");
            for i in 0..16 {
                a[i] += w[i] * -blk[15 - i];
                b[i] += w[16 + i] * blk[i];
                c[i] += w[32 + i] * blk[16 + i];
                d[i] += w[48 + i] * blk[31 - i];
            }
        }
        for i in 0..16 {
            out[i] = a[i] * scale;
            out[i + 16] = b[i] * scale;
        }
        self.hist2[..16].copy_from_slice(&c);
        self.hist2[16..].copy_from_slice(&d);
        self.offset = (off + 512 - 32) & 511;
    }
}

/// Half-length inverse MDCT: 32 coefficients -> the middle 32 of 64 output
/// samples, unscaled. Precomputed as a dense matrix (it is linear).
fn imdct_half_32(input: &[f32; 32], out: &mut [f32]) {
    // `m[k]` is the response to unit coefficient `k`: output sample `n` is
    // the sum over `k` of `m[k][n] * input[k]`, accumulated in order of `k`
    // exactly as a row-by-row dot product would, but the 32 outputs are
    // independent accumulators, so the loop vectorises.
    static MATRIX: OnceLock<Vec<[f32; 32]>> = OnceLock::new();
    let m = MATRIX.get_or_init(|| {
        (0..32)
            .map(|k| {
                let mut unit = [0.0f64; 32];
                unit[k] = 1.0;
                let col = imdct_half_32_f64(&unit);
                let mut resp = [0.0f32; 32];
                for (r, v) in resp.iter_mut().zip(col.iter()) {
                    *r = *v as f32;
                }
                resp
            })
            .collect()
    });
    let mut acc = [0.0f32; 32];
    for (resp, &x) in m.iter().zip(input) {
        for (a, &r) in acc.iter_mut().zip(resp) {
            *a += r * x;
        }
    }
    out[..32].copy_from_slice(&acc);
}

/// Reference half IMDCT (pre-twiddle, 16-point inverse FFT, post-twiddle).
fn imdct_half_32_f64(src: &[f64; 32]) -> [f64; 32] {
    use std::f64::consts::{FRAC_PI_2, PI};
    const N2: usize = 16;
    const N4: usize = 8;
    let tw: Vec<(f64, f64)> = (0..N2)
        .map(|i| {
            let a = FRAC_PI_2 * (i as f64 + 0.125) / N2 as f64;
            (a.cos(), a.sin())
        })
        .collect();
    let cmul = |a: (f64, f64), b: (f64, f64)| (a.0 * b.0 - a.1 * b.1, a.0 * b.1 + a.1 * b.0);
    let mut z = [(0.0f64, 0.0f64); N2];
    for i in 0..N2 {
        let k = 2 * i;
        z[i] = cmul((src[31 - k], src[k]), tw[i]);
    }
    let mut f = [(0.0f64, 0.0f64); N2];
    for (i, fi) in f.iter_mut().enumerate() {
        for (j, zj) in z.iter().enumerate() {
            let ph = 2.0 * PI * (i * j) as f64 / N2 as f64;
            let r = cmul(*zj, (ph.cos(), ph.sin()));
            fi.0 += r.0;
            fi.1 += r.1;
        }
    }
    let mut z = f;
    for i in 0..N4 {
        let i0 = N4 + i;
        let i1 = N4 - i - 1;
        let s1 = (z[i1].1, z[i1].0);
        let s0 = (z[i0].1, z[i0].0);
        let e1 = (tw[i1].1, tw[i1].0);
        let e0 = (tw[i0].1, tw[i0].0);
        z[i1].0 = s1.0 * e1.0 - s1.1 * e1.1;
        z[i0].1 = s1.0 * e1.1 + s1.1 * e1.0;
        z[i0].0 = s0.0 * e0.0 - s0.1 * e0.1;
        z[i1].1 = s0.0 * e0.1 + s0.1 * e0.0;
    }
    let mut out = [0.0f64; 32];
    for (i, c) in z.iter().enumerate() {
        out[2 * i] = c.0;
        out[2 * i + 1] = c.1;
    }
    out
}

// ---------------------------------------------------------------------------
// Decoder
// ---------------------------------------------------------------------------

/// DTS Coherent Acoustics core decoder.
pub struct DtsDecoder {
    /// `[ch * 32 + band]`: `ADPCM_COEFFS` samples of history, then
    /// `npcmblocks` Q23 subband samples of the current frame.
    subband: Vec<Vec<i32>>,
    npcmblocks: usize,
    /// `LFE_HISTORY` decimated samples of history, then this frame's.
    lfe: Vec<i32>,
    synth: Vec<Synth>,
    /// Scratch: the normalised (16-bit big-endian) bitstream.
    norm: Vec<u8>,
    /// Scratch: one PCM plane per speaker (empty = speaker absent), reused
    /// from frame to frame.
    planes: Vec<Vec<f32>>,
    /// Scratch: source subband samples of joint-intensity coding.
    joint_src: Vec<i32>,
    /// Scratch: one channel's subband samples as `[block][band]`.
    blocks: Vec<f32>,
    /// Head and channel count of the last frame that decoded.
    last: Option<(FrameHeader, usize)>,
    /// Frames of the last packet that decoded.
    decoded: usize,
    frames_decoded: u64,
    errors: u64,
}

impl Default for DtsDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for DtsDecoder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DtsDecoder")
            .field("npcmblocks", &self.npcmblocks)
            .field("frames_decoded", &self.frames_decoded)
            .field("errors", &self.errors)
            .finish_non_exhaustive()
    }
}

impl DtsDecoder {
    pub fn new() -> Self {
        DtsDecoder {
            subband: vec![vec![0; ADPCM_COEFFS]; MAX_CHANNELS * SUBBANDS],
            npcmblocks: 0,
            lfe: vec![0; LFE_HISTORY],
            synth: vec![Synth::new(); MAX_CHANNELS],
            norm: Vec::new(),
            planes: vec![Vec::new(); SPEAKERS],
            joint_src: Vec::new(),
            blocks: Vec::new(),
            last: None,
            decoded: 0,
            frames_decoded: 0,
            errors: 0,
        }
    }

    /// Reset QMF synthesis filterbank, LFE and ADPCM history (on seek).
    pub fn reset(&mut self) {
        for band in &mut self.subband {
            band.fill(0);
        }
        self.lfe.fill(0);
        for s in &mut self.synth {
            *s = Synth::new();
        }
        self.last = None;
    }

    /// Nothing in the last packet could be decoded.
    pub fn concealed(&self) -> bool {
        self.decoded == 0
    }

    /// Decode one DTS packet: every core frame in it (normally one) becomes
    /// an [`AudioFrame`]; extension data after each core frame (XCH, XXCH,
    /// X96, the DTS-HD substream) is ignored. Corrupt or truncated packets
    /// are logged; after a good one the sound fades out over their time, so
    /// that what follows them is not early.
    pub fn decode(&mut self, data: &[u8], pts_secs: f64) -> Result<Vec<AudioFrame>> {
        self.decoded = 0;
        let mut frames = Vec::new();
        if data.is_empty() {
            return Ok(frames);
        }
        let Some((mut pos, packing)) = find_sync(data) else {
            if data.len() >= 4 && data[..4] == [0x64, 0x58, 0x20, 0x25] {
                log::warn!("dts: packet has no core substream (DTS-HD only); skipped");
            } else {
                log::warn!("dts: no core sync word in {}-byte packet", data.len());
            }
            self.errors += 1;
            frames.extend(self.conceal(pts_secs));
            return Ok(frames);
        };
        let mut pts = pts_secs;
        while pos < data.len() && packing_at(&data[pos..]) == Some(packing) {
            let result = if packing == Packing::Be16 {
                // Already plain 16-bit big-endian: no copy of the packet.
                self.decode_frame(&data[pos..], pts)
            } else {
                let mut norm = std::mem::take(&mut self.norm);
                normalize(&data[pos..], packing, &mut norm);
                let result = self.decode_frame(&norm, pts);
                self.norm = norm;
                result
            };
            match result {
                Ok((frame, frame_size)) => {
                    self.frames_decoded += 1;
                    self.decoded += 1;
                    pts += (frame.samples.len() / usize::from(frame.channels).max(1)) as f64
                        / f64::from(frame.sample_rate);
                    frames.push(frame);
                    pos += packed_len(frame_size, packing);
                }
                Err(e) => {
                    self.errors += 1;
                    log::warn!("dts: undecodable frame at {pts:.3}s: {e}");
                    frames.extend(self.conceal(pts));
                    break;
                }
            }
        }
        Ok(frames)
    }

    /// What stands in for a lost frame, as long as the one before it: nothing
    /// new goes into the filter banks and what they hold rings out. `None`
    /// before the first good frame.
    fn conceal(&mut self, pts: f64) -> Option<AudioFrame> {
        let (h, nchannels) = self.last.clone()?;
        self.prepare_buffers(h.npcmblocks, false);
        for band in &mut self.subband {
            band.fill(0);
        }
        self.lfe[LFE_HISTORY..].fill(0);
        self.synthesize(&h, nchannels);
        Some(pcm_to_frame(&h, &mut self.planes, pts))
    }

    /// Decode one core frame from the normalised stream. Returns the PCM and
    /// the core frame size in normalised bytes.
    fn decode_frame(&mut self, data: &[u8], pts: f64) -> DecodeResult<(AudioFrame, usize)> {
        let mut bits = Bits::new(data);
        let h = parse_frame_header(&mut bits)?;
        // DTS in WAV can carry a short last frame: decode what is there.
        let frame_size = h.frame_size.min(data.len());
        let mut bits = Bits {
            data: &data[..frame_size],
            pos: bits.pos,
        };

        self.prepare_buffers(h.npcmblocks, h.predictor_history);
        let mut side = Side::new();
        self.parse_frame_data(&mut bits, &h, &mut side)?;

        self.synthesize(&h, side.nchannels);
        let frame = pcm_to_frame(&h, &mut self.planes, pts);
        let size = h.frame_size;
        self.last = Some((h, side.nchannels));
        Ok((frame, size))
    }

    fn prepare_buffers(&mut self, npcmblocks: usize, predictor_history: bool) {
        if npcmblocks != self.npcmblocks {
            for band in &mut self.subband {
                band.resize(ADPCM_COEFFS + npcmblocks, 0);
            }
            self.lfe.resize(LFE_HISTORY + npcmblocks / 2, 0);
            self.npcmblocks = npcmblocks;
        }
        if !predictor_history {
            for band in &mut self.subband {
                band[..ADPCM_COEFFS].fill(0);
            }
        }
    }

    fn parse_frame_data(
        &mut self,
        bits: &mut Bits,
        h: &FrameHeader,
        s: &mut Side,
    ) -> DecodeResult<()> {
        parse_coding_header(bits, h, s)?;
        let mut sub_pos = 0;
        let mut lfe_pos = LFE_HISTORY;
        for _ in 0..s.nsubframes {
            parse_subframe_header(bits, h, s)?;
            self.parse_subframe_audio(bits, h, s, &mut sub_pos, &mut lfe_pos)?;
        }
        // Keep the last samples as ADPCM history; clear inactive subbands.
        for ch in 0..s.nchannels {
            let mut active = s.nsubbands[ch];
            if s.joint_intensity[ch] > 0 {
                active = active.max(s.nsubbands[s.joint_intensity[ch] - 1]);
            }
            for band in 0..SUBBANDS {
                let buf = &mut self.subband[ch * SUBBANDS + band];
                if band < active {
                    buf.copy_within(h.npcmblocks..h.npcmblocks + ADPCM_COEFFS, 0);
                } else {
                    buf.fill(0);
                }
            }
        }
        Ok(())
    }

    fn parse_subframe_audio(
        &mut self,
        bits: &mut Bits,
        h: &FrameHeader,
        s: &Side,
        sub_pos: &mut usize,
        lfe_pos: &mut usize,
    ) -> DecodeResult<()> {
        let books = code_books();
        let nsamples = s.nsubsubframes * SUBBAND_SAMPLES;
        if *sub_pos + nsamples > h.npcmblocks {
            return Err("subband sample buffer overflow");
        }
        bits.check()?;

        // High frequency VQ subbands.
        for ch in 0..s.nchannels {
            for band in s.vq_start[ch]..s.nsubbands[ch] {
                let vq = &HIGH_FREQ_VQ[bits.get(10) as usize];
                let scale = s.scale_factors[ch][band][0];
                let dst = &mut self.subband[ch * SUBBANDS + band][ADPCM_COEFFS + *sub_pos..];
                for (d, &c) in dst[..nsamples].iter_mut().zip(vq.iter()) {
                    *d = clip23((i32::from(c) * scale + 8) >> 4);
                }
            }
        }

        // Low frequency effects data.
        if h.lfe > 0 {
            let n = 2 * h.lfe as usize * s.nsubsubframes;
            if *lfe_pos + n > self.lfe.len() {
                return Err("LFE sample buffer overflow");
            }
            let mut audio = [0i32; 16];
            for a in &mut audio[..n] {
                *a = bits.get_signed(8);
            }
            let index = bits.get(8) as usize;
            if index >= SCALE_FACTOR_QUANT7.len() {
                return Err("invalid LFE scale factor index");
            }
            // Quantiser step size 0.035 in Q27.
            let scale = mul(4_697_620, SCALE_FACTOR_QUANT7[index], 23);
            for (i, &a) in audio[..n].iter().enumerate() {
                self.lfe[*lfe_pos + i] = clip23((a * scale) >> 4);
            }
            *lfe_pos += n;
        }

        // Audio data.
        let mut ofs = *sub_pos;
        let mut audio = [0i32; SUBBAND_SAMPLES];
        for ssf in 0..s.nsubsubframes {
            for ch in 0..s.nchannels {
                bits.check()?;
                for band in 0..s.vq_start[ch] {
                    let abits = s.bit_allocation[ch][band];
                    let huffman = extract_audio(bits, books, s, &mut audio, abits, ch)?;
                    let step_size = if h.rate == 31 {
                        LOSSLESS_QUANT[abits as usize]
                    } else {
                        LOSSY_QUANT[abits as usize]
                    };
                    let trans = s.transition_mode[ch][band];
                    let mut scale = if trans == 0 || ssf < trans {
                        s.scale_factors[ch][band][0]
                    } else {
                        s.scale_factors[ch][band][1]
                    };
                    if huffman {
                        let adj = i64::from(s.scale_factor_adj[ch][abits as usize - 1]);
                        scale = clip23(((adj * i64::from(scale)) >> 22) as i32);
                    }
                    let dst = &mut self.subband[ch * SUBBANDS + band]
                        [ADPCM_COEFFS + ofs..ADPCM_COEFFS + ofs + SUBBAND_SAMPLES];
                    dequantize(dst, &audio, step_size, scale);
                }
            }
            // DSYNC
            if (ssf == s.nsubsubframes - 1 || h.sync_ssf) && bits.get(16) != 0xFFFF {
                return Err("DSYNC check failed");
            }
            ofs += SUBBAND_SAMPLES;
        }
        bits.check()?;

        // Inverse ADPCM.
        for ch in 0..s.nchannels {
            for band in 0..s.nsubbands[ch] {
                if !s.prediction_mode[ch][band] {
                    continue;
                }
                let coeff = &ADPCM_VB[s.prediction_vq[ch][band]];
                let buf = &mut self.subband[ch * SUBBANDS + band];
                for p in ADPCM_COEFFS + *sub_pos..ADPCM_COEFFS + *sub_pos + nsamples {
                    let past = &buf[p - ADPCM_COEFFS..p];
                    let pred = i64::from(past[3]) * i64::from(coeff[0])
                        + i64::from(past[2]) * i64::from(coeff[1])
                        + i64::from(past[1]) * i64::from(coeff[2])
                        + i64::from(past[0]) * i64::from(coeff[3]);
                    let x = clip23(norm(pred, 13));
                    buf[p] = clip23(buf[p].wrapping_add(x));
                }
            }
        }

        // Joint subband coding.
        for ch in 0..s.nchannels {
            if s.joint_intensity[ch] == 0 {
                continue;
            }
            let src_ch = s.joint_intensity[ch] - 1;
            for band in s.nsubbands[ch]..s.nsubbands[src_ch] {
                let scale = s.joint_scale_factors[ch][band];
                let range = ADPCM_COEFFS + *sub_pos..ADPCM_COEFFS + *sub_pos + nsamples;
                self.joint_src.clear();
                self.joint_src
                    .extend_from_slice(&self.subband[src_ch * SUBBANDS + band][range.clone()]);
                let dst = &mut self.subband[ch * SUBBANDS + band][range];
                for (d, &v) in dst.iter_mut().zip(&self.joint_src) {
                    *d = clip23(mul(v, scale, 17));
                }
            }
        }

        *sub_pos = ofs;
        Ok(())
    }

    /// Run the filter banks into `self.planes`: one plane per DTS speaker
    /// (empty when the speaker is absent).
    fn synthesize(&mut self, h: &FrameHeader, nchannels: usize) {
        let nsamples = h.npcmblocks * PCMBLOCK_SAMPLES;
        let mut planes = std::mem::take(&mut self.planes);
        planes.resize_with(SPEAKERS, Vec::new);
        for p in &mut planes {
            p.clear();
        }
        let window: &[f32; 512] = if h.filter_perfect {
            &FIR_32BANDS_PERFECT
        } else {
            &FIR_32BANDS_NONPERFECT
        };
        let scale = 1.0 / (1 << 17) as f32;

        for ch in 0..nchannels {
            let spkr = PRM_CH_TO_SPKR[h.amode][ch];
            let mut pcm = std::mem::take(&mut planes[spkr]);
            pcm.clear();
            pcm.resize(nsamples, 0.0);
            // Transpose the band-major subband samples into one contiguous
            // `[block][band]` array (spectral inversion folded in), so each
            // block's 32 inputs are adjacent.
            let blocks = &mut self.blocks;
            blocks.clear();
            blocks.resize(h.npcmblocks * SUBBANDS, 0.0);
            for i in 0..SUBBANDS {
                let band =
                    &self.subband[ch * SUBBANDS + i][ADPCM_COEFFS..ADPCM_COEFFS + h.npcmblocks];
                // Subbands 0, 3, 4, 7, 8, ... are spectrally inverted.
                let sign = if (i as i32 - 1) & 2 != 0 {
                    -1.0f32
                } else {
                    1.0
                };
                for (j, &v) in band.iter().enumerate() {
                    blocks[j * SUBBANDS + i] = sign * v as f32;
                }
            }
            for (input, out) in blocks
                .chunks_exact(SUBBANDS)
                .zip(pcm.chunks_exact_mut(PCMBLOCK_SAMPLES))
            {
                let input: &[f32; 32] = input.try_into().expect("32 subbands");
                self.synth[ch].run(input, window, out, scale);
            }
            planes[spkr] = pcm;
        }

        if h.lfe > 0 {
            let dec_select = usize::from(h.lfe == 1);
            let coeff: &[f32; 256] = if dec_select == 1 {
                &LFE_FIR_128
            } else {
                &LFE_FIR_64
            };
            let factor = 64 << dec_select;
            let ncoeffs = 8 >> dec_select;
            let nlfe = h.npcmblocks >> (dec_select + 1);
            let mut pcm = std::mem::take(&mut planes[SPK_LFE]);
            pcm.clear();
            pcm.resize(nsamples, 0.0);
            for i in 0..nlfe {
                let cur = LFE_HISTORY + i;
                for j in 0..factor / 2 {
                    let mut a = 0.0f32;
                    let mut b = 0.0f32;
                    for k in 0..ncoeffs {
                        let x = self.lfe[cur - k] as f32;
                        a += coeff[j * ncoeffs + k] * x;
                        b += coeff[255 - j * ncoeffs - k] * x;
                    }
                    pcm[i * factor + j] = a;
                    pcm[i * factor + factor / 2 + j] = b;
                }
            }
            self.lfe.copy_within(nlfe..nlfe + LFE_HISTORY, 0);
            planes[SPK_LFE] = pcm;
        }

        // Sum/difference decoding.
        if (h.sumdiff_front && h.amode > 0) || h.amode == 3 {
            butterflies(&mut planes, SPK_L, SPK_R);
        }
        if h.sumdiff_surround && h.amode >= 8 {
            butterflies(&mut planes, SPK_LS, SPK_RS);
        }
        self.planes = planes;
    }
}

fn butterflies(planes: &mut [Vec<f32>], a: usize, b: usize) {
    let (lo, hi) = planes.split_at_mut(b);
    for (x, y) in lo[a].iter_mut().zip(hi[0].iter_mut()) {
        let d = *x - *y;
        *x += *y;
        *y = d;
    }
}

/// Interleave DTS speaker planes in the WAV order the remixer assumes for
/// the channel count: 1 = C; 2 = L R; 3 = L R C; 4 = L R Ls Rs;
/// 5 = L R C Ls Rs; 6 = L R C LFE Ls Rs. A back centre (Cs) is spread over
/// Ls/Rs at -3 dB; absent speakers in a wider layout are silent.
fn pcm_to_frame(h: &FrameHeader, planes: &mut [Vec<f32>], pts: f64) -> AudioFrame {
    let nsamples = h.npcmblocks * PCMBLOCK_SAMPLES;
    let has = |p: &[Vec<f32>], s: usize| !p[s].is_empty();
    if has(planes, SPK_CS) {
        let cs = std::mem::take(&mut planes[SPK_CS]);
        for spk in [SPK_LS, SPK_RS] {
            if planes[spk].is_empty() {
                planes[spk].resize(nsamples, 0.0);
            }
            for (o, c) in planes[spk].iter_mut().zip(&cs) {
                *o += c * std::f32::consts::FRAC_1_SQRT_2;
            }
        }
        // Back to its slot, so its buffer is reused (the plane is now
        // folded into Ls/Rs and must not be read again).
        planes[SPK_CS] = cs;
        planes[SPK_CS].clear();
    }
    let surround = has(planes, SPK_LS) || has(planes, SPK_RS);
    let front = has(planes, SPK_L) || has(planes, SPK_R);
    let order: &[usize] = if has(planes, SPK_LFE) {
        &[SPK_L, SPK_R, SPK_C, SPK_LFE, SPK_LS, SPK_RS]
    } else if surround && has(planes, SPK_C) {
        &[SPK_L, SPK_R, SPK_C, SPK_LS, SPK_RS]
    } else if surround {
        &[SPK_L, SPK_R, SPK_LS, SPK_RS]
    } else if front && has(planes, SPK_C) {
        &[SPK_L, SPK_R, SPK_C]
    } else if front {
        &[SPK_L, SPK_R]
    } else {
        &[SPK_C]
    };
    let nch = order.len();
    // Absent speakers stay silent; present ones fill their column.
    let mut samples = vec![0.0f32; nsamples * nch];
    for (c, &spk) in order.iter().enumerate() {
        let plane = &planes[spk];
        let n = plane.len().min(nsamples);
        for (frame, &v) in samples.chunks_exact_mut(nch).zip(&plane[..n]) {
            frame[c] = v;
        }
    }
    AudioFrame {
        pts_secs: pts,
        sample_rate: h.sample_rate,
        channels: order.len() as u16,
        samples,
    }
}

/// Primary audio coding header (5.3.2).
// Channel loops mirror the bitstream syntax, field by field.
#[allow(clippy::needless_range_loop)]
fn parse_coding_header(bits: &mut Bits, h: &FrameHeader, s: &mut Side) -> DecodeResult<()> {
    bits.check()?;
    s.nsubframes = bits.get(4) as usize + 1;
    s.nchannels = bits.get(3) as usize + 1;
    if s.nchannels != AMODE_CHANNELS[h.amode] {
        return Err("primary channel count does not match the channel arrangement");
    }
    let n = s.nchannels;
    for ch in 0..n {
        s.nsubbands[ch] = bits.get(5) as usize + 2;
        if s.nsubbands[ch] > SUBBANDS {
            return Err("invalid subband activity count");
        }
    }
    for ch in 0..n {
        // May lie past the active subbands (of a joint channel, say): what
        // is sent for those in between is read all the same (5.4.1) and
        // comes to nothing. 32 at most, as many as there are.
        s.vq_start[ch] = bits.get(5) as usize + 1;
    }
    for ch in 0..n {
        let j = bits.get(3) as usize;
        if j > n {
            return Err("invalid joint intensity coding index");
        }
        s.joint_intensity[ch] = j;
    }
    for ch in 0..n {
        s.transition_mode_sel[ch] = bits.get(2) as usize;
    }
    for ch in 0..n {
        s.scale_factor_sel[ch] = bits.get(3) as usize;
        if s.scale_factor_sel[ch] == 7 {
            return Err("invalid scale factor code book");
        }
    }
    for ch in 0..n {
        s.bit_allocation_sel[ch] = bits.get(3) as usize;
        if s.bit_allocation_sel[ch] == 7 {
            return Err("invalid bit allocation quantiser select");
        }
    }
    for book in 0..CODE_BOOKS {
        for ch in 0..n {
            s.quant_index_sel[ch][book] = bits.get(QUANT_INDEX_SEL_NBITS[book]) as usize;
        }
    }
    for book in 0..CODE_BOOKS {
        for ch in 0..n {
            if s.quant_index_sel[ch][book] < QUANT_INDEX_GROUP_SIZE[book] {
                s.scale_factor_adj[ch][book] = SCALE_FACTOR_ADJ[bits.get(2) as usize];
            }
        }
    }
    if h.crc_present {
        bits.skip(16);
    }
    bits.check()
}

/// Scale factor via the 6- or 7-bit root square table; Huffman books code
/// the difference to the previous index.
fn parse_scale(
    bits: &mut Bits,
    books: &CodeBooks,
    index: &mut i32,
    sel: usize,
) -> DecodeResult<i32> {
    let table: &[i32] = if sel > 5 {
        &SCALE_FACTOR_QUANT7
    } else {
        &SCALE_FACTOR_QUANT6
    };
    if sel < 5 {
        *index += books.scale_factor[sel].decode(bits)?;
    } else {
        *index = bits.get(sel as u32 + 1) as i32;
    }
    usize::try_from(*index)
        .ok()
        .and_then(|i| table.get(i).copied())
        .ok_or("invalid scale factor index")
}

fn parse_joint_scale(bits: &mut Bits, books: &CodeBooks, sel: usize) -> DecodeResult<i32> {
    let index = if sel < 5 {
        books.scale_factor[sel].decode(bits)?
    } else {
        bits.get(sel as u32 + 1) as i32
    } + 64;
    usize::try_from(index)
        .ok()
        .and_then(|i| JOINT_SCALE_FACTORS.get(i).copied())
        .ok_or("invalid joint scale factor index")
}

/// Primary audio coding side information (5.4.1).
fn parse_subframe_header(bits: &mut Bits, h: &FrameHeader, s: &mut Side) -> DecodeResult<()> {
    let books = code_books();
    bits.check()?;
    let n = s.nchannels;
    s.nsubsubframes = bits.get(2) as usize + 1;
    let _partial_samples = bits.get(3);

    for ch in 0..n {
        for band in 0..s.nsubbands[ch] {
            s.prediction_mode[ch][band] = bits.bit();
        }
    }
    for ch in 0..n {
        for band in 0..s.nsubbands[ch] {
            if s.prediction_mode[ch][band] {
                s.prediction_vq[ch][band] = bits.get(12) as usize;
            }
        }
    }
    for ch in 0..n {
        let sel = s.bit_allocation_sel[ch];
        for band in 0..s.vq_start[ch] {
            let abits = if sel < 5 {
                books.bit_allocation[sel].decode(bits)?
            } else {
                bits.get(sel as u32 - 1) as i32
            };
            if !(0..=ABITS_MAX).contains(&abits) {
                return Err("invalid bit allocation index");
            }
            s.bit_allocation[ch][band] = abits;
        }
    }
    for ch in 0..n {
        s.transition_mode[ch] = [0; SUBBANDS];
        if s.nsubsubframes > 1 {
            let book = &books.transition_mode[s.transition_mode_sel[ch]];
            for band in 0..s.vq_start[ch] {
                if s.bit_allocation[ch][band] != 0 {
                    s.transition_mode[ch][band] = book.decode(bits)?.clamp(0, 3) as usize;
                }
            }
        }
    }
    for ch in 0..n {
        let sel = s.scale_factor_sel[ch];
        let mut index = 0i32;
        for band in 0..s.vq_start[ch] {
            if s.bit_allocation[ch][band] != 0 {
                s.scale_factors[ch][band][0] = parse_scale(bits, books, &mut index, sel)?;
                if s.transition_mode[ch][band] != 0 {
                    s.scale_factors[ch][band][1] = parse_scale(bits, books, &mut index, sel)?;
                }
            } else {
                s.scale_factors[ch][band][0] = 0;
            }
        }
        for band in s.vq_start[ch]..s.nsubbands[ch] {
            s.scale_factors[ch][band][0] = parse_scale(bits, books, &mut index, sel)?;
        }
    }
    for ch in 0..n {
        if s.joint_intensity[ch] > 0 {
            s.joint_scale_sel[ch] = bits.get(3) as usize;
            if s.joint_scale_sel[ch] == 7 {
                return Err("invalid joint scale factor code book");
            }
        }
    }
    for ch in 0..n {
        if s.joint_intensity[ch] > 0 {
            let src_ch = s.joint_intensity[ch] - 1;
            let sel = s.joint_scale_sel[ch];
            for band in s.nsubbands[ch]..s.nsubbands[src_ch] {
                s.joint_scale_factors[ch][band] = parse_joint_scale(bits, books, sel)?;
            }
        }
    }
    if h.drc_present {
        let _dynrange = bits.get(8);
    }
    if h.crc_present {
        bits.skip(16);
    }
    bits.check()
}

/// Read 8 quantised samples of one subband. Returns whether a Huffman code
/// book was used (the scale factor then needs its adjustment).
fn extract_audio(
    bits: &mut Bits,
    books: &CodeBooks,
    s: &Side,
    audio: &mut [i32; SUBBAND_SAMPLES],
    abits: i32,
    ch: usize,
) -> DecodeResult<bool> {
    if abits == 0 {
        *audio = [0; SUBBAND_SAMPLES];
        return Ok(false);
    }
    let a = abits as usize;
    if a <= CODE_BOOKS {
        let sel = s.quant_index_sel[ch][a - 1];
        if sel < QUANT_INDEX_GROUP_SIZE[a - 1] {
            let book = &books.quant_index[a - 1][sel];
            for x in audio.iter_mut() {
                *x = book.decode(bits)?;
            }
            return Ok(true);
        }
        if a <= 7 {
            // Block codes: 4 samples per code in base `levels`.
            let nbits = BLOCK_CODE_NBITS[a - 1];
            let levels = QUANT_LEVELS[a];
            let offset = (levels - 1) / 2;
            for half in audio.chunks_exact_mut(SUBBAND_SAMPLES / 2) {
                let mut code = bits.get(nbits) as i32;
                for x in half.iter_mut() {
                    *x = code % levels - offset;
                    code /= levels;
                }
                if code != 0 {
                    return Err("invalid block code");
                }
            }
            return Ok(false);
        }
    }
    for x in audio.iter_mut() {
        *x = bits.get_signed(abits as u32 - 3);
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    //! Round trips through the `ffmpeg` CLI: its DTS encoder makes the test
    //! streams and its decoder is the reference PCM. Skipped (with a note)
    //! when `ffmpeg` or its `dca` encoder is unavailable.
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const FFMPEG: &str = "/usr/bin/ffmpeg";

    fn ffmpeg_ok() -> bool {
        Command::new(FFMPEG)
            .args(["-hide_banner", "-h", "encoder=dca"])
            .output()
            .map(|o| o.status.success() && String::from_utf8_lossy(&o.stdout).contains("DCA"))
            .unwrap_or(false)
    }

    fn tmp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("veylo-dts-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn run(args: &[&str]) {
        let out = Command::new(FFMPEG)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "ffmpeg {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// Encode `exprs` (one `aevalsrc` expression per channel) to raw DTS.
    fn encode(
        dir: &Path,
        exprs: &[&str],
        layout: &str,
        rate: u32,
        secs: f32,
        extra: &[&str],
    ) -> PathBuf {
        let dts = dir.join("test.dts");
        let src = format!(
            "aevalsrc=exprs={}:c={layout}:s={rate}:d={secs}",
            exprs.join("|")
        );
        let mut args = vec!["-f", "lavfi", "-i", &src, "-c:a", "dca", "-strict", "-2"];
        args.extend_from_slice(extra);
        let path = dts.to_str().unwrap().to_string();
        args.push(&path);
        run(&args);
        dts
    }

    /// ffmpeg's decode as interleaved f32.
    fn reference(dts: &Path) -> Vec<f32> {
        let raw = dts.with_extension("f32");
        run(&[
            "-i",
            dts.to_str().unwrap(),
            "-f",
            "f32le",
            "-c:a",
            "pcm_f32le",
            raw.to_str().unwrap(),
        ]);
        std::fs::read(&raw)
            .unwrap()
            .chunks_exact(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect()
    }

    /// Split a raw 16-bit BE core stream into frames using FSIZE.
    fn split_frames(data: &[u8]) -> Vec<&[u8]> {
        let mut frames = Vec::new();
        let mut pos = 0;
        while pos + 16 <= data.len() {
            let mut bits = Bits::new(&data[pos..]);
            let h = parse_frame_header(&mut bits).expect("frame header");
            frames.push(&data[pos..pos + h.frame_size]);
            pos += h.frame_size;
        }
        frames
    }

    struct Decoded {
        rate: u32,
        channels: usize,
        samples: Vec<f32>,
        frames: usize,
    }

    fn decode_all(dec: &mut DtsDecoder, packets: &[Vec<u8>]) -> Decoded {
        let mut out = Decoded {
            rate: 0,
            channels: 0,
            samples: Vec::new(),
            frames: 0,
        };
        let mut pts = 0.0;
        for p in packets {
            let frames = dec.decode(p, pts).unwrap();
            assert_eq!(frames.len(), 1, "one frame per packet");
            for f in frames {
                assert!((f.pts_secs - pts).abs() < 1e-9);
                pts +=
                    (f.samples.len() / usize::from(f.channels)) as f64 / f64::from(f.sample_rate);
                out.rate = f.sample_rate;
                out.channels = usize::from(f.channels);
                out.samples.extend_from_slice(&f.samples);
                out.frames += 1;
            }
        }
        out
    }

    /// (Pearson correlation, SNR in dB) of channel `ch`.
    fn compare(ours: &[f32], reference: &[f32], channels: usize, ch: usize) -> (f64, f64) {
        let a: Vec<f64> = ours
            .iter()
            .skip(ch)
            .step_by(channels)
            .map(|&v| f64::from(v))
            .collect();
        let b: Vec<f64> = reference
            .iter()
            .skip(ch)
            .step_by(channels)
            .map(|&v| f64::from(v))
            .collect();
        let n = a.len() as f64;
        let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
        let (mut sab, mut saa, mut sbb, mut sig, mut err) = (0.0, 0.0, 0.0, 0.0, 0.0);
        for (x, y) in a.iter().zip(&b) {
            sab += (x - ma) * (y - mb);
            saa += (x - ma) * (x - ma);
            sbb += (y - mb) * (y - mb);
            sig += y * y;
            err += (x - y) * (x - y);
        }
        let corr = sab / (saa.sqrt() * sbb.sqrt());
        let snr = 10.0 * (sig / err.max(1e-30)).log10();
        (corr, snr)
    }

    fn assert_matches(name: &str, ours: &Decoded, reference: &[f32]) {
        assert_eq!(ours.samples.len(), reference.len(), "{name}: sample count");
        for ch in 0..ours.channels {
            let (corr, snr) = compare(&ours.samples, reference, ours.channels, ch);
            println!("{name}: channel {ch}: correlation {corr:.6}, SNR {snr:.1} dB");
            assert!(corr > 0.99, "{name}: channel {ch} correlation {corr}");
            assert!(snr > 35.0, "{name}: channel {ch} SNR {snr} dB");
        }
    }

    /// Amplitude of the `freq` component of channel `ch` (single-bin DFT).
    fn tone_level(pcm: &[f32], channels: usize, ch: usize, rate: u32, freq: f64) -> f64 {
        let (mut re, mut im, mut n) = (0.0, 0.0, 0.0);
        for (i, &v) in pcm.iter().skip(ch).step_by(channels).enumerate() {
            let ph = 2.0 * std::f64::consts::PI * freq * i as f64 / f64::from(rate);
            re += f64::from(v) * ph.cos();
            im += f64::from(v) * ph.sin();
            n += 1.0;
        }
        2.0 * (re * re + im * im).sqrt() / n
    }

    #[test]
    fn stereo_48k_matches_ffmpeg() {
        if !ffmpeg_ok() {
            eprintln!("skipping: {FFMPEG} with the dca encoder is not available");
            return;
        }
        let dir = tmp_dir("stereo");
        let dts = encode(
            &dir,
            &[
                "0.3*sin(2*PI*440*t)+0.2*sin(2*PI*1250*t)",
                "0.3*sin(2*PI*660*t)+0.15*sin(2*PI*3100*t)+0.1*sin(2*PI*9000*t)",
            ],
            "stereo",
            48000,
            2.0,
            &[],
        );
        let data = std::fs::read(&dts).unwrap();
        let packets: Vec<Vec<u8>> = split_frames(&data)
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect();
        let reference = reference(&dts);
        let mut dec = DtsDecoder::new();
        let ours = decode_all(&mut dec, &packets);
        assert_eq!((ours.rate, ours.channels), (48000, 2));
        assert_eq!(ours.frames, packets.len());
        assert_matches("stereo 48k", &ours, &reference);

        // The same stream as 16-bit little endian and as 14-bit big / little
        // endian decodes bit-identically.
        let le: Vec<Vec<u8>> = packets
            .iter()
            .map(|p| p.chunks(2).flat_map(|w| [w[1], w[0]]).collect())
            .collect();
        let be14: Vec<Vec<u8>> = packets.iter().map(|p| pack14(p, false)).collect();
        let le14: Vec<Vec<u8>> = packets.iter().map(|p| pack14(p, true)).collect();
        for (name, variant) in [("16-bit LE", le), ("14-bit BE", be14), ("14-bit LE", le14)] {
            let got = decode_all(&mut DtsDecoder::new(), &variant);
            assert_eq!(got.samples, ours.samples, "{name} differs from 16-bit BE");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Repack a 16-bit BE frame as 14 bits in 16-bit words (sign extended).
    fn pack14(frame: &[u8], le: bool) -> Vec<u8> {
        let mut bits = Bits::new(frame);
        let mut out = Vec::new();
        while bits.pos < frame.len() * 8 {
            let v = bits.get(14) as u16;
            let w = if v & 0x2000 != 0 { v | 0xC000 } else { v };
            out.extend_from_slice(&if le { w.to_le_bytes() } else { w.to_be_bytes() });
        }
        out
    }

    #[test]
    fn surround_5_1_matches_ffmpeg_and_maps_channels() {
        if !ffmpeg_ok() {
            eprintln!("skipping: {FFMPEG} with the dca encoder is not available");
            return;
        }
        let dir = tmp_dir("51");
        // FL FR FC LFE SL SR, each with its own tone.
        let freqs = [500.0, 1100.0, 1700.0, 60.0, 2300.0, 2900.0];
        let exprs: Vec<String> = freqs
            .iter()
            .map(|f| format!("0.4*sin(2*PI*{f}*t)"))
            .collect();
        let exprs: Vec<&str> = exprs.iter().map(String::as_str).collect();
        let dts = encode(&dir, &exprs, "5.1(side)", 48000, 2.0, &["-dca_adpcm", "1"]);
        let data = std::fs::read(&dts).unwrap();
        let packets: Vec<Vec<u8>> = split_frames(&data)
            .into_iter()
            .map(<[u8]>::to_vec)
            .collect();
        let h = parse_frame_header(&mut Bits::new(&packets[0])).unwrap();
        assert_eq!((h.amode, h.lfe), (9, 2), "3/2 + LFE stream expected");
        let reference = reference(&dts);
        let ours = decode_all(&mut DtsDecoder::new(), &packets);
        assert_eq!((ours.rate, ours.channels), (48000, 6));
        assert_eq!(ours.frames, packets.len());
        assert_matches("5.1 48k", &ours, &reference);

        // Every output channel carries its own tone, well above the others.
        for (ch, &f) in freqs.iter().enumerate() {
            let own = tone_level(&ours.samples, 6, ch, 48000, f);
            for (other, &g) in freqs.iter().enumerate() {
                if other != ch {
                    let leak = tone_level(&ours.samples, 6, ch, 48000, g);
                    assert!(
                        own > 20.0 * leak,
                        "channel {ch}: {f} Hz {own} vs {g} Hz {leak}"
                    );
                }
            }
            println!("5.1: channel {ch} carries {f} Hz at amplitude {own:.3}");
            // The LFE channel (3) is band-limited by the encoder, and how much
            // of the 60 Hz tone it keeps differs between FFmpeg releases (6.1:
            // 0.13, 9.x: above 0.2); the decode itself matches FFmpeg above.
            let floor = if ch == 3 { 0.1 } else { 0.2 };
            assert!(own > floor, "channel {ch}: {f} Hz amplitude {own}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hd_extension_44k_and_reset() {
        if !ffmpeg_ok() {
            eprintln!("skipping: {FFMPEG} with the dca encoder is not available");
            return;
        }
        let dir = tmp_dir("hd");
        let dts = encode(
            &dir,
            &[
                "0.35*sin(2*PI*1000*t)",
                "0.25*sin(2*PI*1500*t)+0.2*sin(2*PI*5000*t)",
            ],
            "stereo",
            44100,
            2.0,
            &[],
        );
        let data = std::fs::read(&dts).unwrap();
        let reference = reference(&dts);
        // Each packet: core frame + a dummy DTS-HD extension substream.
        let packets: Vec<Vec<u8>> = split_frames(&data)
            .into_iter()
            .map(|f| {
                let mut p = f.to_vec();
                p.extend_from_slice(&[0x64, 0x58, 0x20, 0x25]);
                p.extend((0..252u32).map(|i| (i * 37 + 11) as u8));
                p
            })
            .collect();
        let mut dec = DtsDecoder::new();
        let ours = decode_all(&mut dec, &packets);
        assert_eq!((ours.rate, ours.channels), (44100, 2));
        assert_eq!(ours.frames, packets.len());
        assert_matches("44.1k + DTS-HD extension", &ours, &reference);

        // After reset() the decoder is back to its initial state ...
        dec.reset();
        let again = decode_all(&mut dec, &packets[..3]);
        let fresh = decode_all(&mut DtsDecoder::new(), &packets[..3]);
        assert_eq!(again.samples, fresh.samples);

        // ... and a seek (reset, then continue mid-stream) converges back to
        // the reference within a frame of history.
        let mut dec = DtsDecoder::new();
        let _ = decode_all(&mut dec, &packets[..10]);
        dec.reset();
        let tail = decode_all(&mut dec, &packets[20..]);
        let per_frame = tail.samples.len() / tail.frames;
        let skip = 2 * per_frame;
        let start = 20 * per_frame;
        let tail_ours = Decoded {
            samples: tail.samples[skip..].to_vec(),
            ..tail
        };
        assert_matches("after seek", &tail_ours, &reference[start + skip..]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn vq_start_past_the_active_subbands_is_read() {
        // A silent mono frame of eight blocks: 10 active subbands, and bit
        // allocations (none) for 11.
        let fields = [
            (SYNC_CORE_BE, 32u32),
            (1, 1),
            (31, 5),
            (0, 1),
            (7, 7),
            (95, 14), // 96 bytes
            (0, 6),   // mono
            (13, 4),  // 48 kHz
            (10, 5),
            (0, 1 + 1 + 1 + 1 + 1 + 3 + 1 + 1 + 2 + 1), // up to the predictor's history
            (1, 1),
            (7, 4),
            (0, 2 + 3 + 1 + 1 + 4),
            (0, 4),  // one subframe
            (0, 3),  // one channel
            (8, 5),  // 10 subbands
            (10, 5), // VQ from 11 on
            (0, 3 + 2),
            (5, 3), // scale factors of 6 bits
            (5, 3), // allocations of 4 bits
        ];
        let bits: Vec<u8> = fields
            .iter()
            .flat_map(|&(v, n)| (0..n).rev().map(move |i| (v >> i & 1) as u8))
            .collect();
        let mut frame = vec![0u8; 96];
        for (i, bit) in bits.iter().enumerate() {
            frame[i / 8] |= bit << (7 - i % 8);
        }
        // The rest is zeros, but for the sync word after the samples.
        let mut r = Bits::new(&frame);
        let h = parse_frame_header(&mut r).unwrap();
        let mut side = Side::new();
        parse_coding_header(&mut r, &h, &mut side).unwrap();
        assert_eq!((side.nsubbands[0], side.vq_start[0]), (10, 11));
        parse_subframe_header(&mut r, &h, &mut side).unwrap();
        for i in r.pos..r.pos + 16 {
            frame[i / 8] |= 1 << (7 - i % 8);
        }
        let mut dec = DtsDecoder::new();
        let out = dec.decode(&frame, 0.0).unwrap();
        assert!(!dec.concealed());
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].samples, vec![0.0; 256]);
    }

    #[test]
    fn a_lost_frame_rings_out_and_keeps_its_time() {
        if !ffmpeg_ok() {
            eprintln!("skipping: {FFMPEG} with the dca encoder is not available");
            return;
        }
        let dir = tmp_dir("lost");
        let dts = encode(
            &dir,
            &["0.6*cos(2*PI*60*t)", "0.6*sin(2*PI*50*t)"],
            "stereo",
            48000,
            0.5,
            &[],
        );
        let data = std::fs::read(&dts).unwrap();
        let _ = std::fs::remove_dir_all(dir);
        let packets = split_frames(&data);
        for damage in ["the samples", "the length", "the head"] {
            let mut dec = DtsDecoder::new();
            assert!(dec.decode(&[1; 200], 0.0).unwrap().is_empty());
            let mut before = Vec::new();
            for p in &packets[..20] {
                before = dec.decode(p, 0.0).unwrap()[0].samples.clone();
                assert!(!dec.concealed());
            }
            let mut bad = packets[20].to_vec();
            match damage {
                "the samples" => {
                    let half = bad.len() / 2;
                    bad[half..].fill(0);
                }
                "the length" => bad.truncate(40),
                _ => bad[0] = 0,
            }
            let out = dec.decode(&bad, 3.0).unwrap();
            assert!(dec.concealed(), "{damage}");
            assert_eq!(out.len(), 1, "{damage}");
            assert_eq!((out[0].channels, out[0].pts_secs), (2, 3.0));
            let faded = &out[0].samples;
            assert_eq!(faded.len(), before.len(), "{damage}");
            for ch in 0..2 {
                let step = faded[ch] - before[before.len() - 2 + ch];
                assert!(step.abs() < 0.03, "{damage}: a step of {step}");
            }
            assert!(!dec.decode(packets[21], 4.0).unwrap().is_empty());
            assert!(!dec.concealed(), "{damage}");
        }
    }

    #[test]
    fn corrupt_and_truncated_packets_never_panic() {
        // Not necessarily an ffmpeg stream: a hand-made header is enough to
        // drive the parser into every error path.
        let mut dec = DtsDecoder::new();
        assert!(dec.decode(&[], 0.0).unwrap().is_empty());
        assert!(dec.decode(&[0x7F, 0xFE, 0x80], 0.0).unwrap().is_empty());
        assert!(dec
            .decode(&[0x64, 0x58, 0x20, 0x25, 0, 0, 0, 0], 0.0)
            .unwrap()
            .is_empty());

        let packets: Vec<Vec<u8>> = if ffmpeg_ok() {
            let dir = tmp_dir("corrupt");
            let dts = encode(
                &dir,
                &["0.3*sin(2*PI*440*t)", "0.3*sin(2*PI*880*t)"],
                "stereo",
                48000,
                0.3,
                &[],
            );
            let data = std::fs::read(&dts).unwrap();
            let _ = std::fs::remove_dir_all(dir);
            split_frames(&data)
                .into_iter()
                .map(<[u8]>::to_vec)
                .collect()
        } else {
            vec![vec![
                0x7F, 0xFE, 0x80, 0x01, 0xFC, 0x3C, 0x75, 0xB0, 0xB6, 0xC0, 0x01, 0x38,
            ]]
        };
        let mut seed = 0x1234_5678u32;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        for p in &packets {
            for cut in (0..p.len()).step_by(7) {
                let _ = dec.decode(&p[..cut], 0.0).unwrap();
            }
            for _ in 0..200 {
                let mut q = p.clone();
                for _ in 0..1 + rnd() % 8 {
                    let i = rnd() as usize % q.len();
                    q[i] ^= 1 << (rnd() % 8);
                }
                for f in dec.decode(&q, 0.0).unwrap() {
                    assert!(f.samples.iter().all(|v| v.is_finite()));
                }
            }
        }
        // Random bytes behind a valid sync word.
        for _ in 0..500 {
            let mut q = vec![0x7F, 0xFE, 0x80, 0x01];
            q.extend((0..2048).map(|_| rnd() as u8));
            let _ = dec.decode(&q, 0.0).unwrap();
        }
    }
}
