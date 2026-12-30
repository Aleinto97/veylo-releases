//! Pure-Rust MLP (Meridian Lossless Packing) and Dolby TrueHD decoder.
//!
//! The decoder takes whole access units (one or more per packet, the way
//! Matroska, MP4 and MPEG-TS carry them) and produces interleaved `f32` PCM
//! in WAV / SMPTE channel order (`FL FR FC LFE BL BR FLC FRC BC SL SR ...`,
//! the WAVE_FORMAT_EXTENSIBLE bit order), widened with silent channels where
//! the [`crate::audio::mix::Remixer`] would take the count for another set of
//! speakers. Output is bit-exact with FFmpeg's
//! `mlp` / `truehd` decoders: samples are 24-bit integers scaled so that
//! `1.0` is full scale, exactly as FFmpeg's `s32` -> `flt` conversion does.
//!
//! Decoding chain per access unit:
//! major sync (optional) -> substream directory -> per substream: restart
//! header, decoding parameters, Huffman / raw residuals, FIR + IIR
//! prediction -> primitive rematrixing of the highest decodable substream
//! (with the pseudo-random noise channels) -> output shift -> lossless check
//! -> channel assignment.
//!
//! Dolby Atmos streams carry a fourth substream with object data; only the
//! first three (up to the 7.1 bed) are decoded.

use super::mix::{layout, Pos};
use crate::{AudioFrame, PlayerError, Result};
use veylo_base::log;

/// Coded channels in one substream.
const MAX_CHANNELS: usize = 8;
/// Sample-buffer row width: coded channels plus the two noise channels.
const BUF_CH: usize = MAX_CHANNELS + 2;
const MAX_MATRICES_MLP: usize = 6;
const MAX_MATRICES_TRUEHD: usize = 8;
const MAX_MATRIX_CHANNEL_MLP: usize = 5;
const MAX_MATRIX_CHANNEL_TRUEHD: usize = 7;
const MAX_SUBSTREAMS: usize = 4;
/// The fourth TrueHD substream is Atmos object data, never PCM we play.
const MAX_DECODED_SUBSTREAMS: usize = 3;
const MAX_SAMPLERATE: u32 = 192_000;
/// Samples per access unit at 192 kHz.
const MAX_BLOCKSIZE: usize = 160;
const MAX_BLOCKSIZE_POW2: usize = 256;
const MAX_FIR_ORDER: usize = 8;
const MAX_IIR_ORDER: usize = 4;

const SYNC_MLP: u8 = 0xBB;
const SYNC_TRUEHD: u8 = 0xBA;
/// Restart header sync word without the noise-type bit (`0x31EA >> 1`).
const RESTART_SYNC: u32 = 0x31EA >> 1;
/// End-of-stream marker after the last block of a substream.
const END_OF_STREAM: u32 = 0xD234;

const PARAM_BLOCKSIZE: u8 = 1 << 7;
const PARAM_MATRIX: u8 = 1 << 6;
const PARAM_OUTSHIFT: u8 = 1 << 5;
const PARAM_QUANTSTEP: u8 = 1 << 4;
const PARAM_FIR: u8 = 1 << 3;
const PARAM_IIR: u8 = 1 << 2;
const PARAM_HUFFOFFSET: u8 = 1 << 1;
const PARAM_PRESENCE: u8 = 1 << 0;

// Speaker bits in WAVE_FORMAT_EXTENSIBLE order (FFmpeg's native order).
const FL: u64 = 1 << 0;
const FR: u64 = 1 << 1;
const FC: u64 = 1 << 2;
const LFE: u64 = 1 << 3;
const BL: u64 = 1 << 4;
const BR: u64 = 1 << 5;
const FLC: u64 = 1 << 6;
const FRC: u64 = 1 << 7;
const BC: u64 = 1 << 8;
const SL: u64 = 1 << 9;
const SR: u64 = 1 << 10;
const TC: u64 = 1 << 11;
const TFL: u64 = 1 << 12;
const TFC: u64 = 1 << 13;
const TFR: u64 = 1 << 14;
const WL: u64 = 1 << 31;
const WR: u64 = 1 << 32;
const SDL: u64 = 1 << 33;
const SDR: u64 = 1 << 34;
const LFE2: u64 = 1 << 35;

const STEREO: u64 = FL | FR;
const SURROUND: u64 = FL | FR | FC;
const QUAD: u64 = FL | FR | BL | BR;
const L2_1: u64 = FL | FR | BC;
const L4_0: u64 = FL | FR | FC | BC;
const L5_0_BACK: u64 = FL | FR | FC | BL | BR;
const L5_1_BACK: u64 = L5_0_BACK | LFE;

/// Bits per sample of channel group 1/2 in an MLP major sync.
const MLP_QUANTS: [u32; 16] = [16, 20, 24, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

/// MLP `channel_arrangement` -> speaker mask.
const MLP_LAYOUT: [u64; 21] = [
    FC,
    STEREO,
    L2_1,
    QUAD,
    STEREO | LFE,
    L2_1 | LFE,
    QUAD | LFE,
    SURROUND,
    L4_0,
    L5_0_BACK,
    SURROUND | LFE,
    L4_0 | LFE,
    L5_1_BACK,
    L4_0,
    L5_0_BACK,
    SURROUND | LFE,
    L4_0 | LFE,
    L5_1_BACK,
    QUAD | LFE,
    L5_0_BACK,
    L5_1_BACK,
];

/// TrueHD channel-map bits (LR, C, LFE, LRs, LRvh, LRc, LRrs, Cs, Ts, LRsd,
/// LRw, Cvh, LFE2) -> speakers.
const THD_LAYOUT: [u64; 13] = [
    FL | FR,
    FC,
    LFE,
    SL | SR,
    TFL | TFR,
    FLC | FRC,
    BL | BR,
    BC,
    TC,
    SDL | SDR,
    WL | WR,
    TFC,
    LFE2,
];

/// The order TrueHD `ch_assign` values count speakers in.
const THD_CHANNEL_ORDER: [u64; 20] = [
    FL, FR, FC, LFE, SL, SR, TFL, TFR, FLC, FRC, BL, BR, BC, TC, SDL, SDR, WL, WR, TFC, LFE2,
];

/// Huffman codes `(code, length)` of the three residual codebooks; the
/// symbol is the index (offset by -7 through `sign_huff_offset`).
const HUFF_CODES: [[(u16, u8); 18]; 3] = [
    [
        (0x01, 9),
        (0x01, 8),
        (0x01, 7),
        (0x01, 6),
        (0x01, 5),
        (0x01, 4),
        (0x01, 3),
        (0x04, 3),
        (0x05, 3),
        (0x06, 3),
        (0x07, 3),
        (0x03, 3),
        (0x05, 4),
        (0x09, 5),
        (0x11, 6),
        (0x21, 7),
        (0x41, 8),
        (0x81, 9),
    ],
    [
        (0x01, 9),
        (0x01, 8),
        (0x01, 7),
        (0x01, 6),
        (0x01, 5),
        (0x01, 4),
        (0x01, 3),
        (0x02, 2),
        (0x03, 2),
        (0x03, 3),
        (0x05, 4),
        (0x09, 5),
        (0x11, 6),
        (0x21, 7),
        (0x41, 8),
        (0x81, 9),
        (0, 0),
        (0, 0),
    ],
    [
        (0x01, 9),
        (0x01, 8),
        (0x01, 7),
        (0x01, 6),
        (0x01, 5),
        (0x01, 4),
        (0x01, 3),
        (0x01, 1),
        (0x03, 3),
        (0x05, 4),
        (0x09, 5),
        (0x11, 6),
        (0x21, 7),
        (0x41, 8),
        (0x81, 9),
        (0, 0),
        (0, 0),
        (0, 0),
    ],
];
const HUFF_BITS: u32 = 9;

/// 9-bit lookup: `(symbol, code length)`, length 0 for an invalid code.
const fn build_huff_lut() -> [[(u8, u8); 1 << HUFF_BITS]; 3] {
    let mut lut = [[(0u8, 0u8); 1 << HUFF_BITS]; 3];
    let mut t = 0;
    while t < 3 {
        let mut sym = 0;
        while sym < 18 {
            let (code, len) = HUFF_CODES[t][sym];
            if len > 0 {
                let fill = HUFF_BITS - len as u32;
                let base = (code as usize) << fill;
                let mut i = 0;
                while i < (1 << fill) {
                    lut[t][base + i] = (sym as u8, len);
                    i += 1;
                }
            }
            sym += 1;
        }
        t += 1;
    }
    lut
}
static HUFF_LUT: [[(u8, u8); 1 << HUFF_BITS]; 3] = build_huff_lut();

/// TrueHD (`noise_type` 1) matrix-noise lookup.
#[rustfmt::skip]
const NOISE_TABLE: [i8; 256] = [
     30,  51,  22,  54,   3,   7,  -4,  38,  14,  55,  46,  81,  22,  58,  -3,   2,
     52,  31,  -7,  51,  15,  44,  74,  30,  85, -17,  10,  33,  18,  80,  28,  62,
     10,  32,  23,  69,  72,  26,  35,  17,  73,  60,   8,  56,   2,   6,  -2,  -5,
     51,   4,  11,  50,  66,  76,  21,  44,  33,  47,   1,  26,  64,  48,  57,  40,
     38,  16, -10, -28,  92,  22, -18,  29, -10,   5, -13,  49,  19,  24,  70,  34,
     61,  48,  30,  14,  -6,  25,  58,  33,  42,  60,  67,  17,  54,  17,  22,  30,
     67,  44,  -9,  50, -11,  43,  40,  32,  59,  82,  13,  49, -14,  55,  60,  36,
     48,  49,  31,  47,  15,  12,   4,  65,   1,  23,  29,  39,  45,  -2,  84,  69,
      0,  72,  37,  57,  27,  41, -15, -16,  35,  31,  14,  61,  24,   0,  27,  24,
     16,  41,  55,  34,  53,   9,  56,  12,  25,  29,  53,   5,  20, -20,  -8,  20,
     13,  28,  -3,  78,  38,  16,  11,  62,  46,  29,  21,  24,  46,  65,  43, -23,
     89,  18,  74,  21,  38, -12,  19,  12, -19,   8,  15,  33,   4,  57,   9,  -8,
     36,  35,  26,  28,   7,  83,  63,  79,  75,  11,   3,  87,  37,  47,  34,  40,
     39,  19,  20,  42,  27,  34,  39,  77,  13,  42,  59,  64,  45,  -1,  32,  37,
     45,  -5,  53,  -6,   7,  36,  50,  23,   6,  32,   9, -21,  18,  71,  27,  52,
    -25,  31,  35,  42,  -1,  68,  63,  52,  26,  43,  66,  37,  41,  25,  40,  70,
];

/// MSB-first CRC table in the byte-swapped register layout FFmpeg's
/// `av_crc` uses for non-reflected CRCs (so results compare like-for-like).
const fn crc_table(bits: u32, poly: u32) -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut j = 0;
        while j < 8 {
            let top = if c & 0x8000_0000 != 0 { u32::MAX } else { 0 };
            c = (c << 1) ^ ((poly << (32 - bits)) & top);
            j += 1;
        }
        table[i] = c.swap_bytes();
        i += 1;
    }
    table
}
static CRC16_2D: [u32; 256] = crc_table(16, 0x002D);
static CRC8_63: [u32; 256] = crc_table(8, 0x63);

fn crc(table: &[u32; 256], mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = table[((crc as u8) ^ b) as usize] ^ (crc >> 8);
    }
    crc
}

/// Major-sync checksum over `buf[..len]`: CRC-16 (0x2D) of all but the last
/// two bytes, XORed with those two bytes read little-endian.
fn checksum16(buf: &[u8], len: usize) -> u16 {
    let c = crc(&CRC16_2D, 0, &buf[..len - 2]) as u16;
    c ^ u16::from_le_bytes([buf[len - 2], buf[len - 1]])
}

/// Substream checksum: CRC-8 (0x63, initial 0x3C) of all but the last
/// byte, XORed with the last byte.
fn checksum8(buf: &[u8]) -> u8 {
    let n = buf.len();
    let c = crc(&CRC8_63, 0x3C, &buf[..n - 1]) as u8;
    c ^ buf[n - 1]
}

/// Restart-header checksum: the bit string `[start, start + nbits)` reduced
/// modulo the CRC-8 polynomial 0x11D.
fn restart_checksum(buf: &[u8], start: usize, nbits: usize) -> u8 {
    let mut reg: u32 = 0;
    for p in start..start + nbits {
        let bit = (buf.get(p >> 3).copied().unwrap_or(0) >> (7 - (p & 7))) & 1;
        reg = (reg << 1) | bit as u32;
        if reg & 0x100 != 0 {
            reg ^= 0x11D;
        }
    }
    reg as u8
}

fn parity(buf: &[u8]) -> u8 {
    buf.iter().fold(0, |a, b| a ^ b)
}

fn xor_32_to_8(v: u32) -> u8 {
    let v = v ^ (v >> 16);
    (v ^ (v >> 8)) as u8
}

/// `-(1 << bits)`: clears the low `bits` bits.
fn msb_mask(bits: u32) -> i32 {
    (-1i32).wrapping_shl(bits)
}

fn bad(msg: impl Into<String>) -> PlayerError {
    PlayerError::Audio(format!("MLP/TrueHD: {}", msg.into()))
}

/// MSB-first bit reader; reads past the end return zeros and are caught by
/// the explicit length checks of the substream syntax.
struct Bits<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Bits<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn len_bits(&self) -> usize {
        self.buf.len() * 8
    }

    fn overread(&self) -> bool {
        self.pos > self.len_bits()
    }

    fn peek(&self, n: u32) -> u32 {
        debug_assert!(n <= 32);
        if n == 0 {
            return 0;
        }
        let byte = self.pos >> 3;
        // The common case: one 64-bit big-endian load covers the 39 bits
        // (7 of offset, 32 of field) any read can need.
        if let Some(w) = self.buf.get(byte..byte + 8) {
            let v = u64::from_be_bytes([w[0], w[1], w[2], w[3], w[4], w[5], w[6], w[7]]);
            return ((v << (self.pos & 7)) >> (64 - n)) as u32;
        }
        // Near the end of the buffer: zero padding.
        let mut v: u64 = 0;
        for i in 0..5 {
            v = (v << 8) | u64::from(self.buf.get(byte + i).copied().unwrap_or(0));
        }
        let shift = 40 - (self.pos & 7) as u32 - n;
        ((v >> shift) & ((1u64 << n) - 1)) as u32
    }

    fn get(&mut self, n: u32) -> u32 {
        let v = self.peek(n);
        self.pos += n as usize;
        v
    }

    fn bit(&mut self) -> bool {
        self.get(1) != 0
    }

    fn sget(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        let v = self.get(n);
        ((v << (32 - n)) as i32) >> (32 - n)
    }

    fn skip(&mut self, n: usize) {
        self.pos += n;
    }
}

/// What a major sync says about the stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StreamInfo {
    truehd: bool,
    sample_rate: u32,
    /// Bits per sample of channel group 1 (24 for TrueHD).
    bits: u32,
    access_unit_size: usize,
    access_unit_size_pow2: usize,
    num_substreams: usize,
    substream_info: u8,
    header_size: usize,
    /// MLP layout, or the TrueHD 6-channel presentation layout.
    layout1: u64,
    /// TrueHD 8-channel presentation layout (0 for MLP).
    layout2: u64,
    /// MLP arrangements 18..=20 code their channels in a different order.
    needs_reordering: bool,
}

#[derive(Debug, Clone, Copy, Default)]
struct Filter {
    order: usize,
    shift: u32,
    coeff: [i32; MAX_FIR_ORDER],
    /// Most recent value first.
    state: [i32; MAX_FIR_ORDER],
}

#[derive(Debug, Clone, Copy, Default)]
struct Channel {
    fir: Filter,
    iir: Filter,
    huff_offset: i32,
    sign_huff_offset: i32,
    codebook: u8,
    huff_lsbs: u32,
}

#[derive(Debug, Clone, Default)]
struct Substream {
    restart_seen: bool,
    min_channel: usize,
    max_channel: usize,
    max_matrix_channel: usize,
    coded_channels: u32,
    noise_type: bool,
    noise_shift: u32,
    noisegen_seed: u32,
    data_check_present: bool,
    /// Output position -> matrix channel.
    ch_assign: [usize; MAX_CHANNELS],
    /// Speaker mask of the presentation this substream completes.
    mask: u64,
    param_presence: u8,
    blocksize: usize,
    num_matrices: usize,
    matrix_out_ch: [usize; MAX_MATRICES_TRUEHD],
    lsb_bypass: [bool; MAX_MATRICES_TRUEHD],
    matrix_coeff: [[i32; BUF_CH]; MAX_MATRICES_TRUEHD],
    matrix_noise_shift: [u32; MAX_MATRICES_TRUEHD],
    quant_step: [u32; MAX_CHANNELS],
    output_shift: [u32; MAX_CHANNELS],
    channels: [Channel; MAX_CHANNELS],
    blockpos: usize,
    /// `None` until a full restart interval has been decoded.
    lossless_check: Option<u32>,
    end_of_stream: bool,
}

/// MLP / Dolby TrueHD access-unit decoder.
pub struct MlpDecoder {
    info: Option<StreamInfo>,
    params_valid: bool,
    max_decoded_substream: usize,
    subs: [Substream; MAX_DECODED_SUBSTREAMS],
    samples: Vec<[i32; BUF_CH]>,
    bypassed_lsbs: Vec<[u8; MAX_MATRICES_TRUEHD]>,
    noise: [i8; MAX_BLOCKSIZE_POW2],
    matrix_changed: u32,
    filter_changed: [[u32; 2]; MAX_CHANNELS],
    out_mask: u64,
    /// Where the speakers of `out_mask` go, if not one after the other.
    columns: Option<Columns>,
    /// Scratch: the PCM of the access unit being decoded, reused from unit
    /// to unit.
    au_buf: Vec<f32>,
    /// Integrity failures seen (checksums and lossless checks); decoding
    /// continues past them, like FFmpeg, but tests assert they stay zero.
    checks_failed: u64,
    access_units: u64,
}

impl Default for MlpDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MlpDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MlpDecoder")
            .field(
                "codec",
                &self.info.map(|i| if i.truehd { "truehd" } else { "mlp" }),
            )
            .field("sample_rate", &self.info.map(|i| i.sample_rate))
            .field("bits", &self.info.map(|i| i.bits))
            .field("substreams", &self.info.map(|i| i.num_substreams))
            .field("params_valid", &self.params_valid)
            .field("channel_mask", &format_args!("{:#x}", self.out_mask))
            .field("access_units", &self.access_units)
            .field("checks_failed", &self.checks_failed)
            .finish()
    }
}

impl MlpDecoder {
    pub fn new() -> Self {
        Self {
            info: None,
            params_valid: false,
            max_decoded_substream: 0,
            subs: Default::default(),
            samples: vec![[0; BUF_CH]; MAX_BLOCKSIZE],
            bypassed_lsbs: vec![[0; MAX_MATRICES_TRUEHD]; MAX_BLOCKSIZE],
            noise: [0; MAX_BLOCKSIZE_POW2],
            matrix_changed: 0,
            filter_changed: [[0; 2]; MAX_CHANNELS],
            out_mask: 0,
            columns: None,
            au_buf: Vec::new(),
            checks_failed: 0,
            access_units: 0,
        }
    }

    /// Reset sync, substream, filter and matrix state (on seek). Output
    /// resumes at the next access unit carrying a major sync.
    pub fn reset(&mut self) {
        self.params_valid = false;
        self.subs = Default::default();
        self.matrix_changed = 0;
        self.filter_changed = [[0; 2]; MAX_CHANNELS];
        self.samples.fill([0; BUF_CH]);
    }

    /// Number of failed checksums / lossless checks seen so far.
    pub fn checks_failed(&self) -> u64 {
        self.checks_failed
    }

    /// Decode one packet holding one or more MLP or TrueHD access units into
    /// interleaved f32 frames in WAV/SMPTE channel order. Access units before
    /// the first major sync (after `new()` or `reset()`) produce nothing;
    /// corrupt ones are dropped with a warning and decoding resumes at the
    /// next major sync.
    pub fn decode(&mut self, data: &[u8], pts_secs: f64) -> Result<Vec<AudioFrame>> {
        let mut frames: Vec<AudioFrame> = Vec::new();
        let mut off = 0;
        let mut produced: u64 = 0;
        let mut scratch = std::mem::take(&mut self.au_buf);
        while data.len() - off >= 4 {
            let rest = &data[off..];
            // Blu-ray TrueHD streams interleave an AC-3 core in the same PID.
            if rest[0] == 0x0B && rest[1] == 0x77 {
                if let Some(n) = ac3_frame_len(rest) {
                    off += n.min(rest.len());
                    continue;
                }
            }
            let len = (usize::from(u16::from_be_bytes([rest[0], rest[1]])) & 0xFFF) * 2;
            if len < 4 || len > rest.len() {
                log::warn!(
                    "MLP/TrueHD: bad access unit length {len} ({} bytes left)",
                    rest.len()
                );
                self.params_valid = false;
                break;
            }
            off += len;
            self.access_units += 1;
            match self.decode_access_unit(&rest[..len], &mut scratch) {
                Ok(true) => {
                    let samples = &scratch;
                    let info = self.info.expect("output implies a major sync");
                    let channels = match &self.columns {
                        Some(columns) => columns.count as u16,
                        None => (self.out_mask.count_ones() as u16).max(1),
                    };
                    let n = samples.len() as u64 / u64::from(channels);
                    // The access units of one packet are contiguous: merge
                    // them into one frame (the first one's PTS) so the audio
                    // queue is locked once per packet, not once per unit.
                    match frames.last_mut() {
                        Some(last)
                            if last.sample_rate == info.sample_rate
                                && last.channels == channels =>
                        {
                            last.samples.extend_from_slice(samples);
                        }
                        _ => frames.push(AudioFrame {
                            pts_secs: pts_secs + produced as f64 / f64::from(info.sample_rate),
                            sample_rate: info.sample_rate,
                            channels,
                            samples: samples.to_vec(),
                        }),
                    }
                    produced += n;
                }
                Ok(false) => {}
                Err(e) => {
                    log::warn!("{e}; resyncing at the next major sync");
                    self.params_valid = false;
                }
            }
        }
        self.au_buf = scratch;
        Ok(frames)
    }

    /// Decodes one access unit; `Ok(true)` when it produced PCM, left in
    /// `out`.
    fn decode_access_unit(&mut self, au: &[u8], out: &mut Vec<f32>) -> Result<bool> {
        let mut header_size = 4;
        let major = au.len() >= 8
            && u32::from_be_bytes([au[4], au[5], au[6], au[7]]) >> 1 == 0xF872_6FBA >> 1;
        if major {
            self.read_major_sync(&au[4..])?;
            header_size += self.info.map_or(0, |i| i.header_size);
        }
        if !self.params_valid {
            return Ok(false);
        }
        let info = self.info.expect("params_valid implies a major sync");
        let length = au.len();

        // Substream directory.
        let mut dir = Bits::new(&au[header_size.min(length)..]);
        let mut dir_size = 0;
        let mut start = 0;
        let mut data_len = [0usize; MAX_SUBSTREAMS];
        let mut check_present = [false; MAX_SUBSTREAMS];
        for ss in 0..info.num_substreams {
            let extra_word = dir.bit();
            let restart_absent = dir.bit();
            let checkdata = dir.bit();
            dir.skip(1);
            let mut end = dir.get(12) as usize * 2;
            dir_size += 2;
            if extra_word {
                if !info.truehd {
                    return Err(bad("extra substream word in MLP"));
                }
                dir.skip(16);
                dir_size += 2;
            }
            if length < header_size + dir_size {
                return Err(bad("access unit too short for its headers"));
            }
            if restart_absent == major {
                return Err(bad("restart flag disagrees with the major sync"));
            }
            if end + header_size + dir_size > length {
                log::debug!("MLP/TrueHD: substream {ss} runs off the access unit");
                end = length - header_size - dir_size;
            }
            if end < start {
                return Err(bad(format!("substream {ss} ends before it starts")));
            }
            if ss > self.max_decoded_substream {
                continue;
            }
            check_present[ss] = checkdata;
            data_len[ss] = end - start;
            start = end;
        }

        let p = parity(&au[..4]) ^ parity(&au[header_size..header_size + dir_size]);
        if ((p >> 4) ^ p) & 0xF != 0xF {
            return Err(bad("access unit header parity check failed"));
        }

        let mut pos = header_size + dir_size;
        for ss in 0..=self.max_decoded_substream {
            let buf = &au[pos..pos + data_len[ss]];
            pos += data_len[ss];
            let top = &self.subs[self.max_decoded_substream];
            if ss != self.max_decoded_substream
                && top.restart_seen
                && top.min_channel == 0
                && top.max_channel == top.max_matrix_channel
            {
                continue;
            }
            if let Err(e) = self.decode_substream(ss, buf, check_present[ss]) {
                if ss == self.max_decoded_substream {
                    return Err(e);
                }
                log::warn!("{e} (substream {ss})");
            }
        }

        let produced = self.output(self.max_decoded_substream, out);

        for s in self.subs.iter_mut().take(self.max_decoded_substream + 1) {
            if s.end_of_stream {
                s.lossless_check = None;
                s.end_of_stream = false;
                self.params_valid = false;
            }
        }
        produced
    }

    fn read_major_sync(&mut self, buf: &[u8]) -> Result<()> {
        let mut size = 28;
        if buf.len() < size {
            return Err(bad("major sync truncated"));
        }
        if buf[3] == SYNC_TRUEHD && buf[25] & 1 != 0 {
            size += 2 + usize::from(buf[26] >> 4) * 2;
        }
        if buf.len() < size {
            return Err(bad("major sync truncated"));
        }
        if checksum16(buf, size - 2) != u16::from_le_bytes([buf[size - 2], buf[size - 1]]) {
            self.checks_failed += 1;
            return Err(bad("major sync checksum mismatch"));
        }

        let mut b = Bits::new(&buf[..size]);
        b.skip(24);
        let stream_type = b.get(8) as u8;
        let samplerate = |code: u32| -> u32 {
            if code == 0xF {
                0
            } else {
                (if code & 8 != 0 { 44_100 } else { 48_000 }) << (code & 7)
            }
        };
        let (bits, bits2, ratebits, rate2, layout1, layout2, arrangement, truehd);
        match stream_type {
            SYNC_MLP => {
                bits = MLP_QUANTS[b.get(4) as usize];
                bits2 = MLP_QUANTS[b.get(4) as usize];
                ratebits = b.get(4);
                rate2 = samplerate(b.get(4));
                b.skip(11);
                arrangement = b.get(5) as usize;
                layout1 = MLP_LAYOUT.get(arrangement).copied().unwrap_or(0);
                layout2 = 0;
                truehd = false;
            }
            SYNC_TRUEHD => {
                bits = 24;
                bits2 = 0;
                ratebits = b.get(4);
                rate2 = 0;
                b.skip(4);
                b.skip(4); // stream 0/1 channel modifiers
                arrangement = b.get(5) as usize;
                layout1 = thd_layout(arrangement as u32);
                b.skip(2); // stream 2 channel modifier
                layout2 = thd_layout(b.get(13));
                truehd = true;
            }
            _ => return Err(bad(format!("unknown stream type {stream_type:#04x}"))),
        }
        let rate = samplerate(ratebits);
        let access_unit_size = 40usize << (ratebits & 7);
        let access_unit_size_pow2 = 64usize << (ratebits & 7);
        b.skip(48); // signature, flags, reserved
        b.skip(16); // is_vbr + peak bitrate
        let num_substreams = b.get(4) as usize;
        b.skip(4); // reserved + extended substream info
        let substream_info = b.get(8) as u8;

        if bits == 0 {
            return Err(bad("unknown bits per sample"));
        }
        if bits2 > bits {
            return Err(bad("channel group 2 has more bits than group 1"));
        }
        if rate2 != 0 && rate2 != rate {
            return Err(bad("channel groups with different sample rates"));
        }
        if rate == 0 || rate > MAX_SAMPLERATE {
            return Err(bad(format!("unsupported sample rate code {ratebits}")));
        }
        if access_unit_size > MAX_BLOCKSIZE || access_unit_size_pow2 > MAX_BLOCKSIZE_POW2 {
            return Err(bad("access unit too large"));
        }
        if num_substreams == 0 || num_substreams > MAX_SUBSTREAMS || (!truehd && num_substreams > 2)
        {
            return Err(bad(format!("{num_substreams} substreams")));
        }

        let info = StreamInfo {
            truehd,
            sample_rate: rate,
            bits,
            access_unit_size,
            access_unit_size_pow2,
            num_substreams,
            substream_info,
            header_size: size,
            layout1,
            layout2,
            needs_reordering: !truehd && (18..=20).contains(&arrangement),
        };
        if self.info.is_some_and(|old| old != info) {
            log::debug!("MLP/TrueHD: stream parameters changed: {info:?}");
        }
        self.info = Some(info);
        self.max_decoded_substream = (num_substreams - 1).min(MAX_DECODED_SUBSTREAMS - 1);
        self.params_valid = true;
        for s in &mut self.subs {
            s.restart_seen = false;
        }
        Ok(())
    }

    /// Speaker mask for substream `ss` once it is known to carry `n`
    /// channels: the layout the major sync assigns it if that fits, else the
    /// first presentation of that size.
    fn substream_mask(&self, ss: usize, n: usize) -> u64 {
        let Some(info) = self.info else {
            return default_mask(n);
        };
        let designated = if info.truehd {
            match ss {
                0 if info.num_substreams > 1 => STEREO,
                0 | 1 => info.layout1,
                _ if info.layout2 != 0 => info.layout2,
                _ => info.layout1,
            }
        } else if ss == 0 && info.num_substreams > 1 {
            STEREO
        } else {
            info.layout1
        };
        [designated, info.layout2, info.layout1, STEREO, FC]
            .into_iter()
            .find(|m| *m != 0 && m.count_ones() as usize == n)
            .unwrap_or_else(|| default_mask(n))
    }

    fn read_restart_header(&mut self, ss: usize, b: &mut Bits, buf: &[u8]) -> Result<()> {
        let info = self.info.expect("restart after major sync");
        let start = b.pos;
        if b.get(13) != RESTART_SYNC {
            return Err(bad("restart header sync incorrect"));
        }
        let noise_type = b.bit();
        if !info.truehd && noise_type {
            return Err(bad("MLP must use the 0x31EA restart sync"));
        }
        b.skip(16); // output timestamp
        let min_channel = b.get(4) as usize;
        let max_channel = b.get(4) as usize;
        let max_matrix_channel = b.get(4) as usize;
        let std_max = if info.truehd {
            MAX_MATRIX_CHANNEL_TRUEHD
        } else {
            MAX_MATRIX_CHANNEL_MLP
        };
        if max_matrix_channel > std_max {
            return Err(bad(format!("max matrix channel {max_matrix_channel}")));
        }
        if max_matrix_channel > MAX_MATRIX_CHANNEL_MLP && !noise_type {
            return Err(bad("more than 6 channels need TrueHD noise"));
        }
        if max_channel + 1 > MAX_CHANNELS || max_channel + 1 < min_channel {
            return Err(bad("invalid channel range"));
        }
        let mask = self.substream_mask(ss, max_matrix_channel + 1);

        let s = &mut self.subs[ss];
        s.min_channel = min_channel;
        s.max_channel = max_channel;
        // None at all in the second substream of a mono track, which only
        // mixes the two of the first.
        s.coded_channels = ((1u32 << (max_channel + 1 - min_channel)) - 1) << min_channel;
        s.max_matrix_channel = max_matrix_channel;
        s.noise_type = noise_type;
        s.noise_shift = b.get(4);
        s.noisegen_seed = b.get(23);
        b.skip(19);
        s.data_check_present = b.bit();
        let lossless = b.get(8) as u8;
        if ss == self.max_decoded_substream {
            if let Some(check) = s.lossless_check {
                if xor_32_to_8(check) != lossless {
                    self.checks_failed += 1;
                    log::warn!(
                        "MLP/TrueHD: lossless check failed (expected {lossless:02x}, got {:02x})",
                        xor_32_to_8(check)
                    );
                }
            }
        }
        b.skip(16);

        s.mask = mask;
        s.ch_assign = [0; MAX_CHANNELS];
        for ch in 0..=max_matrix_channel {
            let raw = b.get(6) as usize;
            let out = if info.truehd {
                thd_output_index(mask, raw)
            } else {
                Some(raw)
            };
            match out {
                Some(o) if o <= max_matrix_channel => s.ch_assign[o] = ch,
                _ => return Err(bad(format!("matrix channel {ch} assigned to output {raw}"))),
            }
        }

        let sum = restart_checksum(buf, start, b.pos - start);
        if sum != b.get(8) as u8 {
            self.checks_failed += 1;
            log::warn!("MLP/TrueHD: restart header checksum mismatch");
        }
        if b.overread() {
            return Err(bad("restart header truncated"));
        }

        s.param_presence = 0xFF;
        s.num_matrices = 0;
        s.blocksize = 8;
        s.lossless_check = Some(0);
        s.output_shift = [0; MAX_CHANNELS];
        s.quant_step = [0; MAX_CHANNELS];
        for cp in &mut s.channels[min_channel..max_channel + 1] {
            cp.fir.order = 0;
            cp.iir.order = 0;
            cp.fir.shift = 0;
            cp.iir.shift = 0;
            // Default coding: 24-bit raw PCM.
            cp.huff_offset = 0;
            cp.sign_huff_offset = -(1 << 23);
            cp.codebook = 0;
            cp.huff_lsbs = 24;
        }

        if ss == self.max_decoded_substream && info.needs_reordering {
            if mask == QUAD | LFE || mask == L5_0_BACK {
                let i = s.ch_assign[4];
                s.ch_assign[4] = s.ch_assign[3];
                s.ch_assign[3] = s.ch_assign[2];
                s.ch_assign[2] = i;
            } else if mask == L5_1_BACK {
                s.ch_assign.swap(2, 4);
                s.ch_assign.swap(3, 5);
            }
        }
        Ok(())
    }

    fn read_matrix_params(&mut self, ss: usize, b: &mut Bits) -> Result<()> {
        let truehd = self.info.is_some_and(|i| i.truehd);
        let max_matrices = if truehd {
            MAX_MATRICES_TRUEHD
        } else {
            MAX_MATRICES_MLP
        };
        self.matrix_changed += 1;
        if self.matrix_changed > 2 {
            return Err(bad("matrices changed more than once in an access unit"));
        }
        let s = &mut self.subs[ss];
        let n = b.get(4) as usize;
        if n > max_matrices {
            s.num_matrices = 0;
            return Err(bad(format!("{n} primitive matrices")));
        }
        s.num_matrices = n;
        for mat in 0..n {
            let out_ch = b.get(4) as usize;
            let frac_bits = b.get(4);
            s.lsb_bypass[mat] = b.bit();
            if out_ch > s.max_matrix_channel || frac_bits > 14 {
                s.num_matrices = 0;
                s.matrix_out_ch = [0; MAX_MATRICES_TRUEHD];
                return Err(bad("invalid matrix output channel or precision"));
            }
            s.matrix_out_ch[mat] = out_ch;
            let max_chan = s.max_matrix_channel + if s.noise_type { 0 } else { 2 };
            s.matrix_coeff[mat] = [0; BUF_CH];
            for c in &mut s.matrix_coeff[mat][..=max_chan] {
                let coeff = if b.bit() { b.sget(frac_bits + 2) } else { 0 };
                *c = coeff << (14 - frac_bits);
            }
            s.matrix_noise_shift[mat] = if s.noise_type { b.get(4) } else { 0 };
        }
        Ok(())
    }

    fn read_filter_params(&mut self, ss: usize, b: &mut Bits, ch: usize, iir: bool) -> Result<()> {
        let fi = usize::from(iir);
        self.filter_changed[ch][fi] += 1;
        if self.filter_changed[ch][fi] > 2 {
            return Err(bad("filter changed more than once in an access unit"));
        }
        let max_order = if iir { MAX_IIR_ORDER } else { MAX_FIR_ORDER };
        let cp = &mut self.subs[ss].channels[ch];
        let fp = if iir { &mut cp.iir } else { &mut cp.fir };
        let order = b.get(4) as usize;
        if order > max_order {
            return Err(bad(format!("filter order {order}")));
        }
        fp.order = order;
        if order > 0 {
            fp.shift = b.get(4);
            let coeff_bits = b.get(5);
            let coeff_shift = b.get(3);
            if !(1..=16).contains(&coeff_bits) || coeff_bits + coeff_shift > 16 {
                return Err(bad("invalid filter coefficient precision"));
            }
            for c in &mut fp.coeff[..order] {
                *c = b.sget(coeff_bits) << coeff_shift;
            }
            if b.bit() {
                if !iir {
                    return Err(bad("FIR filter with state data"));
                }
                let state_bits = b.get(4);
                let state_shift = b.get(4);
                for st in &mut fp.state[..order] {
                    *st = if state_bits > 0 {
                        b.sget(state_bits) << state_shift
                    } else {
                        0
                    };
                }
            }
        }
        Ok(())
    }

    fn read_channel_params(&mut self, ss: usize, b: &mut Bits, ch: usize) -> Result<()> {
        let presence = self.subs[ss].param_presence;
        if presence & PARAM_FIR != 0 && b.bit() {
            self.read_filter_params(ss, b, ch, false)?;
        }
        if presence & PARAM_IIR != 0 && b.bit() {
            self.read_filter_params(ss, b, ch, true)?;
        }
        let cp = &mut self.subs[ss].channels[ch];
        if cp.fir.order + cp.iir.order > 8 {
            return Err(bad("total filter order too high"));
        }
        if cp.fir.order > 0 && cp.iir.order > 0 && cp.fir.shift != cp.iir.shift {
            return Err(bad("FIR and IIR filters with different precision"));
        }
        // Filtering only looks at the FIR shift.
        if cp.fir.order == 0 && cp.iir.order > 0 {
            cp.fir.shift = cp.iir.shift;
        }
        if presence & PARAM_HUFFOFFSET != 0 && b.bit() {
            cp.huff_offset = b.sget(15);
        }
        cp.codebook = b.get(2) as u8;
        cp.huff_lsbs = b.get(5);
        if cp.codebook > 0 && cp.huff_lsbs > 24 {
            return Err(bad("invalid huff_lsbs"));
        }
        Ok(())
    }

    fn read_decoding_params(&mut self, ss: usize, b: &mut Bits) -> Result<()> {
        let au_size = self.info.map_or(0, |i| i.access_unit_size);
        {
            let s = &mut self.subs[ss];
            if s.param_presence & PARAM_PRESENCE != 0 && b.bit() {
                s.param_presence = b.get(8) as u8;
            }
            if s.param_presence & PARAM_BLOCKSIZE != 0 && b.bit() {
                s.blocksize = b.get(9) as usize;
                if s.blocksize < 8 || s.blocksize > au_size {
                    s.blocksize = 0;
                    return Err(bad("invalid block size"));
                }
            }
        }
        if self.subs[ss].param_presence & PARAM_MATRIX != 0 && b.bit() {
            self.read_matrix_params(ss, b)?;
        }
        let mut recompute: u32 = 0;
        {
            let s = &mut self.subs[ss];
            if s.param_presence & PARAM_OUTSHIFT != 0 && b.bit() {
                for ch in 0..=s.max_matrix_channel {
                    // Negative shifts are not expected; treat them as none.
                    s.output_shift[ch] = b.sget(4).max(0) as u32;
                }
            }
            if s.param_presence & PARAM_QUANTSTEP != 0 && b.bit() {
                for ch in 0..=s.max_channel {
                    s.quant_step[ch] = b.get(4);
                    recompute |= 1 << ch;
                }
            }
        }
        let (min_ch, max_ch) = (self.subs[ss].min_channel, self.subs[ss].max_channel);
        let mut ret = Ok(());
        for ch in min_ch..=max_ch {
            if b.bit() {
                recompute |= 1 << ch;
                if let Err(e) = self.read_channel_params(ss, b, ch) {
                    ret = Err(e);
                    break;
                }
            }
        }
        let s = &mut self.subs[ss];
        for ch in 0..=s.max_channel {
            if recompute & (1 << ch) == 0 {
                continue;
            }
            let cp = &mut s.channels[ch];
            if cp.codebook > 0 && cp.huff_lsbs < s.quant_step[ch] {
                if ret.is_ok() {
                    ret = Err(bad("quant step larger than huff_lsbs"));
                }
                s.quant_step[ch] = 0;
            }
            cp.sign_huff_offset = sign_huff_offset(cp, s.quant_step[ch]);
        }
        if ret.is_ok() && b.overread() {
            return Err(bad("decoding parameters truncated"));
        }
        ret
    }

    fn read_block_data(&mut self, ss: usize, b: &mut Bits) -> Result<()> {
        let au_size = self.info.map_or(0, |i| i.access_unit_size);
        let s = &mut self.subs[ss];
        let expected_end = if s.data_check_present {
            let here = b.pos;
            Some(here + b.get(16) as usize)
        } else {
            None
        };
        if s.blockpos + s.blocksize > au_size {
            return Err(bad("too many samples in access unit"));
        }
        let bp = s.blockpos;
        for row in &mut self.bypassed_lsbs[bp..bp + s.blocksize] {
            *row = [0; MAX_MATRICES_TRUEHD];
        }
        for i in 0..s.blocksize {
            let row = bp + i;
            for mat in 0..s.num_matrices {
                if s.lsb_bypass[mat] {
                    self.bypassed_lsbs[row][mat] = b.get(1) as u8;
                }
            }
            for ch in s.min_channel..=s.max_channel {
                let cp = &s.channels[ch];
                let quant = s.quant_step[ch];
                let lsb_bits = cp.huff_lsbs as i32 - quant as i32;
                let mut result: i32 = 0;
                if cp.codebook > 0 {
                    let (sym, len) =
                        HUFF_LUT[usize::from(cp.codebook) - 1][b.peek(HUFF_BITS) as usize];
                    if len == 0 {
                        return Err(bad("invalid Huffman code"));
                    }
                    b.skip(usize::from(len));
                    result = i32::from(sym);
                }
                if lsb_bits > 0 {
                    result = result
                        .wrapping_shl(lsb_bits as u32)
                        .wrapping_add(b.get(lsb_bits as u32) as i32);
                }
                result = result.wrapping_add(cp.sign_huff_offset).wrapping_shl(quant);
                self.samples[row][ch] = result;
            }
        }
        if b.overread() {
            return Err(bad("block data truncated"));
        }
        for ch in s.min_channel..=s.max_channel {
            let mask = msb_mask(s.quant_step[ch]);
            filter_channel(
                &mut s.channels[ch],
                &mut self.samples[bp..bp + s.blocksize],
                ch,
                mask,
            );
        }
        s.blockpos += s.blocksize;
        if let Some(end) = expected_end {
            if b.pos != end {
                self.checks_failed += 1;
                log::warn!("MLP/TrueHD: block data length mismatch");
            }
            b.skip(8);
        }
        Ok(())
    }

    fn decode_substream(&mut self, ss: usize, buf: &[u8], check_present: bool) -> Result<()> {
        let info = self.info.expect("substreams follow a major sync");
        let mut b = Bits::new(buf);
        let total = buf.len() * 8;
        self.matrix_changed = 0;
        self.filter_changed = [[0; 2]; MAX_CHANNELS];
        self.subs[ss].blockpos = 0;
        loop {
            if b.bit() {
                if b.bit() {
                    self.read_restart_header(ss, &mut b, buf)?;
                    self.subs[ss].restart_seen = true;
                }
                if !self.subs[ss].restart_seen {
                    return Ok(());
                }
                self.read_decoding_params(ss, &mut b)?;
            }
            if !self.subs[ss].restart_seen {
                return Ok(());
            }

            let top = &self.subs[self.max_decoded_substream];
            let s = &self.subs[ss];
            let nb = if top.restart_seen {
                top.max_matrix_channel + 1
            } else {
                0
            };
            let si = info.substream_info;
            if ((nb == 6 && (si >> 2) & 3 != 3) || (nb == 8 && !matches!((si >> 4) & 7, 7 | 6 | 3)))
                && ss > 0
                && ss < self.max_decoded_substream
                && s.min_channel <= self.subs[ss - 1].max_channel
            {
                return Ok(()); // overlaps the previous substream's channels
            }
            if ss != self.max_decoded_substream && s.coded_channels & top.coded_channels != 0 {
                return Ok(()); // the final substream recodes these channels
            }

            self.read_block_data(ss, &mut b)?;
            if b.pos >= total {
                return Err(bad("substream length mismatch"));
            }
            if b.bit() {
                break;
            }
        }
        b.skip((16 - (b.pos & 15)) & 15);

        let s = &mut self.subs[ss];
        if total.saturating_sub(b.pos) >= 32 {
            if b.get(16) != END_OF_STREAM {
                return Err(bad("garbage after the last block"));
            }
            let shorten_by = b.get(16);
            if info.truehd && shorten_by & 0x2000 != 0 {
                s.blockpos -= (shorten_by as usize & 0x1FFF).min(s.blockpos);
            } else if !info.truehd && shorten_by != END_OF_STREAM {
                return Err(bad("bad end-of-stream marker"));
            }
            s.end_of_stream = true;
        }
        if check_present {
            if total.saturating_sub(b.pos) != 16 {
                return Err(bad("substream length mismatch"));
            }
            let body = &buf[..buf.len() - 2];
            if (b.get(8) as u8 ^ parity(body)) != 0xA9 {
                self.checks_failed += 1;
                log::warn!("MLP/TrueHD: substream {ss} parity check failed");
            }
            if b.get(8) as u8 != checksum8(body) {
                self.checks_failed += 1;
                log::warn!("MLP/TrueHD: substream {ss} checksum failed");
            }
        }
        if b.pos != total {
            return Err(bad("substream length mismatch"));
        }
        Ok(())
    }

    /// Rematrix, shift and pack the final substream into interleaved f32 in
    /// `out` (cleared first). `Ok(false)` when there is nothing to output.
    fn output(&mut self, ss: usize, out: &mut Vec<f32>) -> Result<bool> {
        let info = self.info.expect("output after major sync");
        let s = &mut self.subs[ss];
        if !s.restart_seen || s.blockpos == 0 {
            return Ok(false);
        }
        let n = s.max_matrix_channel + 1;
        if s.mask.count_ones() as usize != n {
            return Err(bad("channel count mismatch"));
        }
        let blockpos = s.blockpos;
        let rows = &mut self.samples[..blockpos];

        // Noise channels / buffer.
        let mut maxchan = s.max_matrix_channel;
        if !s.noise_type {
            let mut seed = s.noisegen_seed;
            for row in rows.iter_mut() {
                let shr7 = (seed >> 7) as u16;
                row[maxchan + 1] = i32::from((seed >> 15) as u8 as i8) << s.noise_shift;
                row[maxchan + 2] = i32::from(shr7 as u8 as i8) << s.noise_shift;
                seed = (seed << 16) ^ u32::from(shr7) ^ (u32::from(shr7) << 5);
            }
            s.noisegen_seed = seed;
            maxchan += 2;
        } else {
            let mut seed = s.noisegen_seed;
            for v in &mut self.noise[..info.access_unit_size_pow2] {
                let shr15 = (seed >> 15) as u8;
                *v = NOISE_TABLE[usize::from(shr15)];
                seed = (seed << 8) ^ u32::from(shr15) ^ (u32::from(shr15) << 5);
            }
            s.noisegen_seed = seed;
        }

        for mat in 0..s.num_matrices {
            let dest = s.matrix_out_ch[mat];
            let noise_shift = s.matrix_noise_shift[mat];
            let mask = msb_mask(s.quant_step[dest]);
            let mut index = s.num_matrices - mat;
            let index2 = 2 * index + 1;
            // Matrices are mostly sparse: keep only the non-zero terms
            // (a zero coefficient adds nothing).
            let mut terms = [(0usize, 0i64); BUF_CH];
            let mut count = 0;
            for (src, &c) in s.matrix_coeff[mat][..=maxchan].iter().enumerate() {
                if c != 0 {
                    terms[count] = (src, i64::from(c));
                    count += 1;
                }
            }
            let terms = &terms[..count];
            let lsbs = &self.bypassed_lsbs[..blockpos];
            if noise_shift == 0 {
                for (row, lsb) in rows.iter_mut().zip(lsbs) {
                    let mut acc: i64 = 0;
                    for &(src, c) in terms {
                        acc += i64::from(row[src]) * c;
                    }
                    row[dest] = ((acc >> 14) as i32 & mask).wrapping_add(i32::from(lsb[mat]));
                }
            } else {
                for (row, lsb) in rows.iter_mut().zip(lsbs) {
                    let mut acc: i64 = 0;
                    for &(src, c) in terms {
                        acc += i64::from(row[src]) * c;
                    }
                    index &= info.access_unit_size_pow2 - 1;
                    acc += i64::from(self.noise[index]) << (noise_shift + 7);
                    index += index2;
                    row[dest] = ((acc >> 14) as i32 & mask).wrapping_add(i32::from(lsb[mat]));
                }
            }
        }

        out.clear();
        out.resize(blockpos * n, 0.0);
        let mut assign = [0usize; MAX_CHANNELS];
        let mut shift = [0u32; MAX_CHANNELS];
        for o in 0..n {
            assign[o] = s.ch_assign[o];
            shift[o] = s.output_shift[assign[o]];
        }
        let (assign, shift) = (&assign[..n], &shift[..n]);
        let wide = info.bits > 16;
        match (wide, s.lossless_check) {
            (true, Some(c)) => {
                s.lossless_check = Some(pack::<true, true>(rows, assign, shift, c, out))
            }
            (true, None) => {
                pack::<true, false>(rows, assign, shift, 0, out);
            }
            (false, Some(c)) => {
                s.lossless_check = Some(pack::<false, true>(rows, assign, shift, c, out))
            }
            (false, None) => {
                pack::<false, false>(rows, assign, shift, 0, out);
            }
        }
        if std::mem::replace(&mut self.out_mask, s.mask) != s.mask {
            self.columns = Columns::of(s.mask);
        }
        if let Some(columns) = &self.columns {
            columns.spread(out, n);
        }
        Ok(true)
    }
}

/// The way of a set of speakers into the layout the mixer assumes for a
/// channel count, where a count alone would mean other ones: of `L R C Cs`
/// it would play the centre at the left and the surround at the right.
struct Columns {
    count: usize,
    /// For each speaker in the order of the mask: up to two columns, each
    /// with its gain.
    of: Vec<[(usize, f32); 2]>,
}

impl Columns {
    fn of(mask: u64) -> Option<Self> {
        const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
        const PAIRS: [u64; 6] = [BL | BR, SL | SR, FLC | FRC, TFL | TFR, WL | WR, SDL | SDR];
        let has = |speakers: u64| mask & speakers != 0;
        let pairs: Vec<u64> = PAIRS.into_iter().filter(|&p| has(p)).collect();
        let count = match (pairs.len(), has(FC), has(LFE), has(BC)) {
            (0, true, false, false) if !has(STEREO) => 1,
            (0, false, false, false) => 2,
            (0, true, false, false) => 3,
            (0, false, false, true) | (1, false, false, false) => 4,
            (0, true, false, true) | (1, true, false, false) => 5,
            (0, _, true, _) | (1, _, true, false) => 6,
            (1, _, _, true) => 7,
            _ => 8,
        };
        let column = |pos: Pos| layout(count).iter().position(|&p| p == pos);
        // Where a pair goes, and the back centre with it.
        let sides = match count {
            7 => [(Pos::SideLeft, Pos::SideRight); 2],
            _ => [
                (Pos::RearLeft, Pos::RearRight),
                (Pos::SideLeft, Pos::SideRight),
            ],
        };
        let of: Vec<[(usize, f32); 2]> = (0..64)
            .map(|bit| 1u64 << bit)
            .filter(|&s| has(s))
            .map(|speaker| {
                let both = |(l, r): (Pos, Pos)| [(l, K), (r, K)];
                let ways = match speaker {
                    FL => [(Pos::FrontLeft, 1.0), (Pos::FrontLeft, 0.0)],
                    FR => [(Pos::FrontRight, 1.0), (Pos::FrontRight, 0.0)],
                    FC => [(Pos::FrontCentre, 1.0), (Pos::FrontCentre, 0.0)],
                    LFE => [(Pos::Lfe, 1.0), (Pos::Lfe, 0.0)],
                    BC if count == 7 => [(Pos::RearCentre, 1.0), (Pos::RearCentre, 0.0)],
                    BC => both(sides[0]),
                    // Overhead in the middle: from the front; the second bass
                    // channel with the first.
                    TC | TFC => both((Pos::FrontLeft, Pos::FrontRight)),
                    LFE2 => [(Pos::Lfe, 1.0), (Pos::Lfe, 0.0)],
                    _ => {
                        let pair = pairs.iter().position(|p| p & speaker != 0).unwrap_or(0);
                        let (l, r) = sides[pair.min(1)];
                        // (The left one of a pair is its lower bit.)
                        let left = pairs[pair] & (speaker - 1) == 0;
                        let gain = if pair > 1 { K } else { 1.0 };
                        let pos = if left { l } else { r };
                        [(pos, gain), (pos, 0.0)]
                    }
                };
                ways.map(|(pos, gain)| column(pos).map_or((0, 0.0), |c| (c, gain)))
            })
            .collect();
        let as_they_are = of.len() == count
            && of
                .iter()
                .enumerate()
                .all(|(i, ways)| ways[0] == (i, 1.0) && ways[1].1 == 0.0);
        (!as_they_are).then_some(Self { count, of })
    }

    /// Puts frames of `n` channels, as the mask has them, into the columns.
    fn spread(&self, pcm: &mut Vec<f32>, n: usize) {
        let frames = pcm.len() / n;
        let mut wide = vec![0.0f32; frames * self.count];
        for (to, from) in wide.chunks_exact_mut(self.count).zip(pcm.chunks_exact(n)) {
            for (ways, &sample) in self.of.iter().zip(from) {
                for &(column, gain) in ways {
                    to[column] += sample * gain;
                }
            }
        }
        *pcm = wide;
    }
}

/// Shifts the decoded rows into the output channel order as `f32`. With
/// `CHECK` the lossless check word is folded in (returned); without it
/// nothing is computed for it.
#[inline(always)]
fn pack<const WIDE: bool, const CHECK: bool>(
    rows: &[[i32; BUF_CH]],
    assign: &[usize],
    shift: &[u32],
    mut check: u32,
    out: &mut [f32],
) -> u32 {
    let n = assign.len();
    for (row, dst) in rows.iter().zip(out.chunks_exact_mut(n)) {
        for (o, d) in dst.iter_mut().enumerate() {
            let m = assign[o];
            let sample = row[m].wrapping_shl(shift[o]);
            if CHECK {
                check ^= ((sample & 0xFF_FFFF) as u32) << m;
            }
            *d = if WIDE {
                sample.wrapping_mul(256) as f32 * (1.0 / 2_147_483_648.0)
            } else {
                f32::from((sample >> 8) as i16) * (1.0 / 32_768.0)
            };
        }
    }
    check
}

/// FIR + IIR prediction of one channel over a block, in place.
///
/// The filter histories are kept in flat arrays with the newest value last
/// (a window slides over them), so no per-sample state shifting is needed;
/// the coefficients are zero-padded to the fixed 8 / 4 taps, so the
/// multiply-accumulates are straight-line code.
fn filter_channel(cp: &mut Channel, rows: &mut [[i32; BUF_CH]], ch: usize, mask: i32) {
    const FIR: usize = MAX_FIR_ORDER;
    const IIR: usize = MAX_IIR_ORDER;
    const CHUNK: usize = MAX_BLOCKSIZE_POW2;
    let shift = cp.fir.shift;
    let (fo, io) = (cp.fir.order, cp.iir.order);
    // Oldest tap first, to line up with the history window.
    let mut fir_c = [0i64; FIR];
    for k in 0..fo {
        fir_c[FIR - 1 - k] = i64::from(cp.fir.coeff[k]);
    }
    let mut iir_c = [0i64; IIR];
    for k in 0..io {
        iir_c[IIR - 1 - k] = i64::from(cp.iir.coeff[k]);
    }
    let mut fir_h = [0i32; FIR + CHUNK];
    let mut iir_h = [0i32; IIR + CHUNK];
    for chunk in rows.chunks_mut(CHUNK) {
        for k in 0..FIR {
            fir_h[FIR - 1 - k] = cp.fir.state[k];
        }
        for k in 0..IIR {
            iir_h[IIR - 1 - k] = cp.iir.state[k];
        }
        for (n, row) in chunk.iter_mut().enumerate() {
            let residual = row[ch];
            let fw: &[i32; FIR] = fir_h[n..n + FIR].try_into().expect("window");
            let iw: &[i32; IIR] = iir_h[n..n + IIR].try_into().expect("window");
            let mut acc: i64 = 0;
            for k in 0..FIR {
                acc += i64::from(fw[k]) * fir_c[k];
            }
            for k in 0..IIR {
                acc += i64::from(iw[k]) * iir_c[k];
            }
            let acc = (acc >> shift) as i32;
            let result = acc.wrapping_add(residual) & mask;
            fir_h[n + FIR] = result;
            iir_h[n + IIR] = result.wrapping_sub(acc);
            row[ch] = result;
        }
        let len = chunk.len();
        for k in 0..FIR {
            cp.fir.state[k] = fir_h[len + FIR - 1 - k];
        }
        for k in 0..IIR {
            cp.iir.state[k] = iir_h[len + IIR - 1 - k];
        }
    }
}

fn sign_huff_offset(cp: &Channel, quant: u32) -> i32 {
    let lsb_bits = cp.huff_lsbs as i32 - quant as i32;
    let sign_shift = lsb_bits
        + if cp.codebook > 0 {
            2 - i32::from(cp.codebook)
        } else {
            -1
        };
    let mut off = cp.huff_offset;
    if cp.codebook > 0 {
        off = off.wrapping_sub(7i32.wrapping_shl(lsb_bits as u32));
    }
    if sign_shift >= 0 {
        off = off.wrapping_sub(1i32.wrapping_shl(sign_shift as u32));
    }
    off
}

fn thd_layout(chanmap: u32) -> u64 {
    THD_LAYOUT
        .iter()
        .enumerate()
        .filter(|(i, _)| (chanmap >> i) & 1 != 0)
        .fold(0, |acc, (_, m)| acc | m)
}

/// TrueHD `ch_assign` counts speakers of `mask` in TrueHD order; return that
/// speaker's position in WAVE order.
fn thd_output_index(mask: u64, raw: usize) -> Option<usize> {
    let speaker = THD_CHANNEL_ORDER
        .iter()
        .filter(|c| mask & **c != 0)
        .nth(raw)?;
    Some((mask & (speaker - 1)).count_ones() as usize)
}

/// First `n` speakers of the usual FL FR FC LFE BL BR SL SR order.
fn default_mask(n: usize) -> u64 {
    match n {
        1 => FC,
        _ => [FL, FR, FC, LFE, BL, BR, SL, SR]
            .iter()
            .take(n)
            .fold(0, |a, c| a | c),
    }
}

/// Length of an AC-3 / E-AC-3 frame starting at `buf` (sync word 0x0B77).
fn ac3_frame_len(buf: &[u8]) -> Option<usize> {
    const KBPS: [usize; 19] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
    ];
    if buf.len() < 6 {
        return None;
    }
    let bsid = buf[5] >> 3;
    if bsid <= 10 {
        let fscod = buf[4] >> 6;
        let code = usize::from(buf[4] & 0x3F);
        let kbps = *KBPS.get(code >> 1)?;
        match fscod {
            0 => Some(kbps * 4),
            1 => Some((kbps * 320 / 147 + (code & 1)) * 2),
            2 => Some(kbps * 6),
            _ => None,
        }
    } else if bsid <= 16 {
        Some(((usize::from(buf[2] & 7) << 8 | usize::from(buf[3])) + 1) * 2)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    const FFMPEG: &str = "/usr/bin/ffmpeg";

    fn have_ffmpeg() -> bool {
        let ok = Path::new(FFMPEG).exists();
        if !ok {
            eprintln!("skipping: {FFMPEG} not found");
        }
        ok
    }

    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("veylo-mlp-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn ffmpeg(args: &[&str]) {
        let out = Command::new(FFMPEG)
            .args(["-hide_banner", "-loglevel", "error", "-y"])
            .args(args)
            .output()
            .expect("run ffmpeg");
        assert!(
            out.status.success(),
            "ffmpeg {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn read_f32(path: &Path) -> Vec<f32> {
        std::fs::read(path)
            .unwrap()
            .chunks_exact(4)
            .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
            .collect()
    }

    /// A stream encoded by FFmpeg, FFmpeg's own decode of it, and the source.
    struct Fixture {
        dir: PathBuf,
        stream: Vec<u8>,
        reference: Vec<f32>,
        source: Vec<f32>,
        channels: usize,
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Per-channel test signal: a distinct tone, a weaker overtone, a sweep
    /// and some noise, so prediction, Huffman and LSB paths all get used.
    fn expr(i: usize) -> String {
        let f = [440, 620, 1000, 55, 1500, 2300, 3100, 4100][i];
        format!(
            "0.45*sin(2*PI*{f}*t)+0.12*sin(2*PI*{}*t)+0.08*sin(2*PI*(50+{}*t)*t)+0.02*(2*random(0)-1)",
            f * 37 / 10,
            1000 + 700 * i
        )
    }

    fn fixture(name: &str, codec: &str, layout: &str, channels: usize, fmt: &str) -> Fixture {
        let dir = scratch(name);
        let exprs: Vec<String> = (0..channels).map(expr).collect();
        let src = format!(
            "aevalsrc=exprs='{}':s=48000:d=1.5:c={layout}",
            exprs.join("|")
        );
        let ext = if codec == "truehd" { "thd" } else { "mlp" };
        let stream = dir.join(format!("s.{ext}"));
        let s = |p: &Path| p.to_str().unwrap().to_owned();
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &src,
            "-c:a",
            codec,
            "-strict",
            "-2",
            "-sample_fmt",
            fmt,
            "-f",
            codec,
            &s(&stream),
        ]);
        let reference = dir.join("ref.f32");
        ffmpeg(&[
            "-i",
            &s(&stream),
            "-f",
            "f32le",
            "-c:a",
            "pcm_f32le",
            &s(&reference),
        ]);
        let source = dir.join("src.f32");
        let packed = fmt.trim_end_matches('p');
        ffmpeg(&[
            "-f",
            "lavfi",
            "-i",
            &src,
            "-af",
            &format!("aformat=sample_fmts={packed}"),
            "-f",
            "f32le",
            "-c:a",
            "pcm_f32le",
            &s(&source),
        ]);
        Fixture {
            stream: std::fs::read(&stream).unwrap(),
            reference: read_f32(&reference),
            source: read_f32(&source),
            channels,
            dir,
        }
    }

    fn split_access_units(mut data: &[u8]) -> Vec<&[u8]> {
        let mut aus = Vec::new();
        while data.len() >= 4 {
            let len = (usize::from(u16::from_be_bytes([data[0], data[1]])) & 0xFFF) * 2;
            assert!(
                len >= 4 && len <= data.len(),
                "bad access unit in test stream"
            );
            aus.push(&data[..len]);
            data = &data[len..];
        }
        aus
    }

    fn is_major_sync(au: &[u8]) -> bool {
        au.len() >= 8 && u32::from_be_bytes([au[4], au[5], au[6], au[7]]) >> 1 == 0xF872_6FBA >> 1
    }

    /// Decode access units one by one; returns samples and per-AU frame counts.
    fn decode_all(dec: &mut MlpDecoder, aus: &[&[u8]], channels: usize) -> (Vec<f32>, Vec<usize>) {
        let mut pcm = Vec::new();
        let mut counts = Vec::new();
        for (i, au) in aus.iter().enumerate() {
            let frames = dec.decode(au, i as f64).unwrap();
            let mut n = 0;
            for f in frames {
                assert_eq!(f.channels as usize, channels);
                assert_eq!(f.sample_rate, 48_000);
                n += f.samples.len() / channels;
                pcm.extend_from_slice(&f.samples);
            }
            counts.push(n);
        }
        (pcm, counts)
    }

    fn max_err(a: &[f32], b: &[f32]) -> f32 {
        a.iter()
            .zip(b)
            .map(|(x, y)| (x - y).abs())
            .fold(0.0, f32::max)
    }

    /// Strongest of the per-channel test tones in `ch`, by Goertzel power.
    fn dominant_tone(pcm: &[f32], channels: usize, ch: usize) -> usize {
        (0..channels)
            .max_by(|&a, &b| {
                let p = |i: usize| {
                    let f = [440.0, 620.0, 1000.0, 55.0, 1500.0, 2300.0, 3100.0, 4100.0][i];
                    let w = 2.0 * std::f64::consts::PI * f / 48_000.0;
                    let (mut s1, mut s2) = (0.0f64, 0.0f64);
                    for x in pcm.iter().skip(ch).step_by(channels) {
                        let s0 = f64::from(*x) + 2.0 * w.cos() * s1 - s2;
                        s2 = s1;
                        s1 = s0;
                    }
                    s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2
                };
                p(a).total_cmp(&p(b))
            })
            .unwrap()
    }

    fn check_stream(name: &str, codec: &str, layout: &str, channels: usize, fmt: &str) {
        if !have_ffmpeg() {
            return;
        }
        let fx = fixture(name, codec, layout, channels, fmt);
        let aus = split_access_units(&fx.stream);
        let mut dec = MlpDecoder::new();
        let (pcm, _) = decode_all(&mut dec, &aus, fx.channels);
        assert_eq!(
            pcm.len(),
            fx.reference.len(),
            "{name}: sample count vs FFmpeg"
        );
        let err = max_err(&pcm, &fx.reference);
        // Lossless: equal to the source up to its quantisation to 16/24 bits.
        let n = pcm.len().min(fx.source.len());
        let src_err = max_err(&pcm[..n], &fx.source[..n]);
        let lsb = if fmt.starts_with("s16") {
            1.0 / 32_768.0
        } else {
            1.0 / 8_388_608.0
        };
        println!(
            "{name}: {} access units, {} frames x {} ch, max |err| vs ffmpeg = {err:e}, vs source = {src_err:e} (lsb {lsb:e}), checks failed = {}, {dec:?}",
            aus.len(),
            pcm.len() / channels,
            channels,
            dec.checks_failed()
        );
        assert!(err < 1e-5, "{name}: max error {err} vs FFmpeg");
        assert_eq!(err, 0.0, "{name}: expected bit-exact output");
        assert!(src_err <= lsb, "{name}: not lossless vs source ({src_err})");
        assert_eq!(dec.checks_failed(), 0, "{name}: integrity checks failed");
        for ch in 0..channels {
            assert_eq!(
                dominant_tone(&pcm, channels, ch),
                ch,
                "{name}: channel {ch} out of place"
            );
        }
    }

    #[test]
    fn truehd_stereo_24bit() {
        check_stream("thd-2.0", "truehd", "stereo", 2, "s32p");
    }

    #[test]
    fn truehd_5_1_24bit_channel_order() {
        check_stream("thd-5.1", "truehd", "5.1(side)", 6, "s32p");
    }

    #[test]
    fn truehd_stereo_16bit() {
        check_stream("thd-2.0-16", "truehd", "stereo", 2, "s16p");
    }

    #[test]
    fn mlp_stereo_16bit() {
        check_stream("mlp-2.0-16", "mlp", "stereo", 2, "s16p");
    }

    #[test]
    fn mlp_stereo_24bit() {
        check_stream("mlp-2.0-24", "mlp", "stereo", 2, "s32p");
    }

    #[test]
    fn mlp_5_1() {
        check_stream("mlp-5.1", "mlp", "5.1", 6, "s32p");
    }

    #[test]
    fn multiple_access_units_per_packet() {
        if !have_ffmpeg() {
            return;
        }
        let fx = fixture("thd-multi", "truehd", "stereo", 2, "s32p");
        let aus = split_access_units(&fx.stream);
        let mut dec = MlpDecoder::new();
        let mut pcm = Vec::new();
        let mut last_pts = -1.0;
        let au_secs = 40.0 / 48_000.0;
        for (k, chunk) in aus.chunks(5).enumerate() {
            let packet: Vec<u8> = chunk.concat();
            for f in dec
                .decode(&packet, 10.0 + (k * 5) as f64 * au_secs)
                .unwrap()
            {
                assert!(f.pts_secs > last_pts);
                last_pts = f.pts_secs;
                pcm.extend_from_slice(&f.samples);
            }
        }
        assert_eq!(pcm, fx.reference);
        // The access units of one packet come out as one frame, stamped
        // with the first unit's time: the last frame starts with the last
        // packet.
        let last_packet_first_au = (aus.len() - 1) / 5 * 5;
        assert!((last_pts - (10.0 + last_packet_first_au as f64 * au_secs)).abs() < 1e-9);
    }

    #[test]
    fn reset_and_seek_recovery() {
        if !have_ffmpeg() {
            return;
        }
        let fx = fixture("thd-seek", "truehd", "5.1(side)", 6, "s32p");
        let aus = split_access_units(&fx.stream);
        let majors: Vec<usize> = (0..aus.len()).filter(|&i| is_major_sync(aus[i])).collect();
        assert!(
            majors.len() >= 3,
            "need several major syncs, got {majors:?}"
        );
        let seek_to = majors[majors.len() / 2];

        let mut dec = MlpDecoder::new();
        // Nothing before the first major sync.
        assert!(dec.decode(aus[1], 0.0).unwrap().is_empty());
        decode_all(&mut dec, &aus[..seek_to / 2], 6);

        // Seek: reset, then a mid-stream access unit decodes to nothing.
        dec.reset();
        assert!(!is_major_sync(aus[seek_to - 1]));
        assert!(dec.decode(aus[seek_to - 1], 0.0).unwrap().is_empty());
        // Garbage must not panic or produce output.
        assert!(dec.decode(&[0x12, 0x34, 0x56], 0.0).unwrap().is_empty());
        assert!(dec
            .decode(
                &[0xF0, 0x08, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12],
                0.0
            )
            .unwrap()
            .is_empty());

        let (pcm, _) = decode_all(&mut dec, &aus[seek_to..], 6);
        // FFmpeg decoding the stream cut at the same major sync.
        let cut = fx.dir.join("cut.thd");
        std::fs::write(&cut, aus[seek_to..].concat()).unwrap();
        let cut_ref = fx.dir.join("cut.f32");
        ffmpeg(&[
            "-i",
            cut.to_str().unwrap(),
            "-f",
            "f32le",
            "-c:a",
            "pcm_f32le",
            cut_ref.to_str().unwrap(),
        ]);
        let reference = read_f32(&cut_ref);
        assert_eq!(pcm.len(), reference.len());
        let err = max_err(&pcm, &reference);
        // And the continuous decode at the same position.
        let mut full = MlpDecoder::new();
        let (_, counts) = decode_all(&mut full, &aus, 6);
        let offset: usize = counts[..seek_to].iter().sum::<usize>() * 6;
        let cont_err = max_err(&pcm, &fx.reference[offset..]);
        println!("seek to AU {seek_to}: max |err| vs ffmpeg cut decode = {err:e}, vs continuous decode = {cont_err:e}");
        assert_eq!(err, 0.0);
        assert!(cont_err < 1e-5);
    }

    #[test]
    fn corrupt_access_unit_resyncs() {
        if !have_ffmpeg() {
            return;
        }
        let fx = fixture("mlp-corrupt", "mlp", "stereo", 2, "s16p");
        let aus = split_access_units(&fx.stream);
        let majors: Vec<usize> = (0..aus.len()).filter(|&i| is_major_sync(aus[i])).collect();
        let bad_at = majors[1] + 2;
        let mut dec = MlpDecoder::new();
        let mut pcm = Vec::new();
        for (i, au) in aus.iter().enumerate() {
            let mut au = au.to_vec();
            if i == bad_at {
                let mid = au.len() / 2;
                au[mid] ^= 0x5A;
                au[2] ^= 0xFF; // also break the header parity
            }
            for f in dec.decode(&au, 0.0).unwrap() {
                pcm.extend_from_slice(&f.samples);
            }
        }
        // Everything from the next major sync onwards is bit-exact again.
        let mut full = MlpDecoder::new();
        let (_, counts) = decode_all(&mut full, &aus, 2);
        let resume = majors[2];
        let tail: usize = counts[resume..].iter().sum::<usize>() * 2;
        assert_eq!(
            &pcm[pcm.len() - tail..],
            &fx.reference[fx.reference.len() - tail..]
        );
    }

    #[test]
    fn crc_and_huffman_tables() {
        // Every 9-bit prefix of codebook 3 that starts with 1 is symbol 7.
        assert_eq!(HUFF_LUT[2][0x100], (7, 1));
        assert_eq!(HUFF_LUT[0][0], (0, 0));
        assert_eq!(HUFF_LUT[0][1], (0, 9));
        assert_eq!(HUFF_LUT[1][0b10_0000000], (7, 2));
        // FFmpeg's ff_mlp_checksum8 seeds with crc_63[0xa2] == 0x3c.
        assert_eq!(CRC8_63[0xA2] as u8, 0x3C);
        assert_eq!(restart_checksum(&[0xFF], 0, 0), 0);
        assert_eq!(
            ac3_frame_len(&[0x0B, 0x77, 0, 0, 0x1E, 0x40]),
            Some(448 * 4)
        );
        assert_eq!(
            ac3_frame_len(&[0x0B, 0x77, 0, 0, 0x1C, 0x40]),
            Some(384 * 4)
        );
    }

    /// Real discs' streams (mono, 7.1, Atmos, ...): set `VEYLO_THD_SAMPLES`
    /// to a directory of `.thd` / `.mlp` files, e.g. FFmpeg's FATE suite's,
    /// to compare them against ffmpeg.
    #[test]
    fn real_samples_match_ffmpeg() {
        let Some(dir) = std::env::var_os("VEYLO_THD_SAMPLES") else {
            eprintln!("VEYLO_THD_SAMPLES not set; skipping real-sample comparison");
            return;
        };
        if !have_ffmpeg() {
            return;
        }
        let out = scratch("real");
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if !path.extension().is_some_and(|e| e == "thd" || e == "mlp") {
                continue;
            }
            let decoded = out.join("ref.f32");
            let s = |p: &Path| p.to_str().unwrap().to_owned();
            ffmpeg(&[
                "-i",
                &s(&path),
                "-f",
                "f32le",
                "-c:a",
                "pcm_f32le",
                &s(&decoded),
            ]);
            let reference = read_f32(&decoded);
            let data = std::fs::read(&path).unwrap();
            let mut dec = MlpDecoder::new();
            let mut ours = Vec::new();
            for f in dec.decode(&data, 0.0).unwrap() {
                ours.extend_from_slice(&f.samples);
            }
            println!(
                "{}: {} of {} samples, {dec:?}",
                s(&path),
                ours.len(),
                reference.len()
            );
            assert!(!ours.is_empty());
            let n = ours.len().min(reference.len());
            assert!(n + 4000 > reference.len(), "all of it");
            assert_eq!(max_err(&ours[..n], &reference[..n]), 0.0);
        }
        let _ = std::fs::remove_dir_all(out);
    }

    #[test]
    fn a_mono_track_has_a_substream_without_channels() {
        let mut dec = MlpDecoder::new();
        dec.info = Some(StreamInfo {
            truehd: true,
            sample_rate: 48_000,
            bits: 24,
            access_unit_size: 40,
            access_unit_size_pow2: 64,
            num_substreams: 2,
            substream_info: 0,
            header_size: 28,
            layout1: FC,
            layout2: FC,
            needs_reordering: false,
        });
        dec.max_decoded_substream = 1;
        // It mixes channels 0 and 1 of the first one into one.
        let fields = [
            (0x31EB, 14u32),
            (0, 16),
            (2, 4), // first channel
            (1, 4), // last one
            (0, 4), // last one after the matrix
            (0, 4 + 23),
            (0, 19 + 1 + 8 + 16),
            (0, 6),
        ];
        let mut bits: Vec<u8> = fields
            .iter()
            .flat_map(|&(v, n)| (0..n).rev().map(move |i| (v as u64 >> i & 1) as u8))
            .collect();
        let bytes = |bits: &[u8]| -> Vec<u8> {
            bits.chunks(8)
                .map(|b| (0..8).fold(0, |v, i| v << 1 | b.get(i).copied().unwrap_or(0)))
                .collect()
        };
        let sum = restart_checksum(&bytes(&bits), 0, bits.len());
        bits.extend((0..8).rev().map(|i| sum >> i & 1));
        bits.extend([0; 16]);
        let buf = bytes(&bits);
        dec.read_restart_header(1, &mut Bits::new(&buf), &buf)
            .unwrap();
        assert_eq!(dec.checks_failed(), 0);
        let s = &dec.subs[1];
        assert_eq!((s.coded_channels, s.mask), (0, FC));
        // Fewer still is damage.
        let mut worse = buf.clone();
        worse[4] &= 0xC3; // the last channel: 0
        assert!(dec
            .read_restart_header(1, &mut Bits::new(&worse), &worse)
            .is_err());
    }

    #[test]
    fn speakers_come_out_where_the_mixer_looks_for_them() {
        const K: f32 = std::f32::consts::FRAC_1_SQRT_2;
        // What a count says already.
        for mask in [
            FC,
            STEREO,
            SURROUND,
            QUAD,
            STEREO | SL | SR,
            L5_0_BACK,
            L5_1_BACK,
            SURROUND | LFE | SL | SR,
            SURROUND | LFE | BC | SL | SR,
            L5_1_BACK | SL | SR,
        ] {
            assert!(Columns::of(mask).is_none(), "{mask:#x}");
        }
        let spread = |mask: u64| {
            let columns = Columns::of(mask).unwrap();
            // The speaker's number in the mask, from one.
            let mut pcm: Vec<f32> = (1..=mask.count_ones()).map(|i| i as f32).collect();
            let n = pcm.len();
            columns.spread(&mut pcm, n);
            assert_eq!(pcm.len(), columns.count);
            pcm
        };
        assert_eq!(spread(L4_0), [1.0, 2.0, 3.0, 4.0 * K, 4.0 * K]);
        assert_eq!(spread(SURROUND | LFE), [1.0, 2.0, 3.0, 4.0, 0.0, 0.0]);
        assert_eq!(spread(L4_0 | LFE), [1.0, 2.0, 3.0, 4.0, 5.0 * K, 5.0 * K]);
        assert_eq!(spread(STEREO | LFE), [1.0, 2.0, 0.0, 3.0, 0.0, 0.0]);
        assert_eq!(spread(L2_1), [1.0, 2.0, 3.0 * K, 3.0 * K]);
        assert_eq!(spread(QUAD | LFE), [1.0, 2.0, 0.0, 3.0, 4.0, 5.0]);
        assert_eq!(
            spread(SURROUND | BC | SL | SR),
            [1.0, 2.0, 3.0, 0.0, 4.0, 5.0, 6.0]
        );
        assert_eq!(
            spread(L5_0_BACK | SL | SR),
            [1.0, 2.0, 3.0, 0.0, 4.0, 5.0, 6.0, 7.0]
        );
        // Heights beside the surrounds.
        assert_eq!(spread(SURROUND | SL | SR | TFL | TFR).len(), 8);
        let mut two = vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        Columns::of(L4_0).unwrap().spread(&mut two, 4);
        assert_eq!(two[5..8], [5.0, 6.0, 7.0]);
    }
}
