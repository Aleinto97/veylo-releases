//! The CELT layer of Opus (RFC 6716 section 4.3): band energies, bit
//! allocation, PVQ band shapes ([`super::celt_bands`]), the inverse MDCT
//! ([`super::mdct`]), the pitch post-filter and de-emphasis, for the
//! 48 kHz mode with 2.5 / 5 / 10 / 20 ms frames.
//!
//! The decoder follows the reference implementation's float build
//! operation for operation, so its output matches libopus to within
//! rounding. Packet loss uses pitch-based concealment when a reliable
//! periodic pitch is present in the decoded history, falling back to the
//! reference's noise-based concealment otherwise. All state and scratch is
//! allocated in [`CeltDecoder::new`]; decoding allocates nothing.

// The band loops mirror the reference's indexing.
#![allow(clippy::needless_range_loop)]

use super::celt_bands::{
    anti_collapse, denormalise_bands, quant_all_bands, renormalise_vector, BandCtx, BandScratch,
};
pub(crate) use super::celt_tables::EBANDS;
use super::celt_tables::WINDOW120;
use super::celt_tables::{BAND_ALLOCATION, CACHE_CAPS50, E_PROB_MODEL, LOG2_FRAC_TABLE, LOGN400};
use super::mdct::{self, Cpx, MAX_FFT};
use super::range::{RangeDecoder, BITRES};

/// Bands of the 48 kHz mode.
pub(crate) const NB_EBANDS: usize = 21;
/// MDCT overlap (samples).
pub(crate) const OVERLAP: usize = 120;
const SHORT_MDCT: usize = 120;
const MAX_LM: usize = 3;
const NB_ALLOC_VECTORS: usize = 11;
const DECODE_BUFFER_SIZE: usize = 2048;
const BUF_LEN: usize = DECODE_BUFFER_SIZE + OVERLAP;
const PREEMPH: f32 = 0.850_006_1;
const COMBFILTER_MINPERIOD: i32 = 15;
const MAX_FINE_BITS: i32 = 8;
const FINE_OFFSET: i32 = 21;
/// Longest frame: 20 ms.
pub(crate) const MAX_FRAME: usize = 960;
const SPREAD_NORMAL: i32 = 2;
const PLC_MIN_PITCH: usize = COMBFILTER_MINPERIOD as usize;
const PLC_MAX_PITCH: usize = 768;
const PLC_PITCH_CORR_LEN: usize = 240;
const PLC_MIN_PITCH_CORR: f32 = 0.55;
const PLC_MIN_ENERGY: f32 = 1e-4;
const PLC_MAX_PITCH_MS: f32 = 240.0;

const TRIM_ICDF: [u8; 11] = [126, 124, 119, 109, 87, 41, 19, 9, 4, 2, 0];
const SPREAD_ICDF: [u8; 4] = [25, 23, 2, 0];
const TAPSET_ICDF: [u8; 3] = [2, 1, 0];
const SMALL_ENERGY_ICDF: [u8; 3] = [2, 1, 0];
const TF_SELECT_TABLE: [[i8; 8]; 4] = [
    [0, -1, 0, -1, 0, -1, 0, -1],
    [0, -1, 0, -2, 1, 0, 1, -1],
    [0, -2, 0, -3, 2, 0, 1, -1],
    [0, -2, 0, -3, 3, 0, 1, -1],
];
const PRED_COEF: [f32; 4] = [
    29440.0 / 32768.0,
    26112.0 / 32768.0,
    21248.0 / 32768.0,
    16384.0 / 32768.0,
];
const BETA_COEF: [f32; 4] = [
    30147.0 / 32768.0,
    22282.0 / 32768.0,
    12124.0 / 32768.0,
    6554.0 / 32768.0,
];
const BETA_INTRA: f32 = 4915.0 / 32768.0;
#[allow(clippy::excessive_precision)]
const COMB_GAINS: [[f32; 3]; 3] = [
    [0.306_640_625_0, 0.217_041_015_6, 0.129_638_671_9],
    [0.463_867_187_5, 0.268_066_406_2, 0.0],
    [0.799_804_687_5, 0.100_097_656_2, 0.0],
];

/// `celt_lcg_rand`.
#[inline]
pub(crate) fn lcg_rand(seed: u32) -> u32 {
    1_664_525u32.wrapping_mul(seed).wrapping_add(1_013_904_223)
}

/// `celt_exp2` of the float build: `exp(ln 2 * x)` in double precision.
#[inline]
pub(crate) fn celt_exp2(x: f32) -> f32 {
    (std::f64::consts::LN_2 * f64::from(x)).exp() as f32
}

/// A frame the CELT layer could not decode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CeltError {
    /// Not 2.5, 5, 10 or 20 ms, or longer than 1275 bytes.
    BadArgument,
    /// The frame used more bits than it has (corrupt).
    Overrun,
}

/// One CELT decoder (1 or 2 output channels).
pub(crate) struct CeltDecoder {
    channels: usize,
    stream_channels: usize,
    start: usize,
    end: usize,
    disable_inv: bool,
    rng: u32,
    loss_duration: i32,
    plc_duration: i32,
    plc_pitch: i32,
    postfilter_period: i32,
    postfilter_period_old: i32,
    postfilter_gain: f32,
    postfilter_gain_old: f32,
    postfilter_tapset: usize,
    postfilter_tapset_old: usize,
    preemph_mem: [f32; 2],
    /// Per channel: `BUF_LEN` samples of history plus the MDCT overlap.
    decode_mem: Vec<f32>,
    old_band_e: [f32; 2 * NB_EBANDS],
    old_log_e: [f32; 2 * NB_EBANDS],
    old_log_e2: [f32; 2 * NB_EBANDS],
    background_log_e: [f32; 2 * NB_EBANDS],
    // Scratch.
    x: Vec<f32>,
    freq: Vec<f32>,
    fft: Vec<Cpx>,
    bands: BandScratch,
}

impl std::fmt::Debug for CeltDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CeltDecoder")
            .field("channels", &self.channels)
            .field("start", &self.start)
            .field("end", &self.end)
            .finish()
    }
}

impl CeltDecoder {
    pub fn new(channels: usize) -> Self {
        let channels = channels.clamp(1, 2);
        let mut d = Self {
            channels,
            stream_channels: channels,
            start: 0,
            end: NB_EBANDS,
            disable_inv: channels == 1,
            rng: 0,
            loss_duration: 0,
            plc_duration: 0,
            plc_pitch: 0,
            postfilter_period: 0,
            postfilter_period_old: 0,
            postfilter_gain: 0.0,
            postfilter_gain_old: 0.0,
            postfilter_tapset: 0,
            postfilter_tapset_old: 0,
            preemph_mem: [0.0; 2],
            decode_mem: vec![0.0; 2 * BUF_LEN],
            old_band_e: [0.0; 2 * NB_EBANDS],
            old_log_e: [0.0; 2 * NB_EBANDS],
            old_log_e2: [0.0; 2 * NB_EBANDS],
            background_log_e: [0.0; 2 * NB_EBANDS],
            x: vec![0.0; 2 * MAX_FRAME],
            freq: vec![0.0; MAX_FRAME],
            fft: vec![Cpx::default(); MAX_FFT],
            bands: BandScratch::new(),
        };
        d.reset();
        d
    }

    /// `OPUS_RESET_STATE`.
    pub fn reset(&mut self) {
        self.rng = 0;
        self.loss_duration = 0;
        self.plc_duration = 0;
        self.plc_pitch = 0;
        self.postfilter_period = 0;
        self.postfilter_period_old = 0;
        self.postfilter_gain = 0.0;
        self.postfilter_gain_old = 0.0;
        self.postfilter_tapset = 0;
        self.postfilter_tapset_old = 0;
        self.preemph_mem = [0.0; 2];
        self.decode_mem.fill(0.0);
        self.old_band_e = [0.0; 2 * NB_EBANDS];
        self.old_log_e = [-28.0; 2 * NB_EBANDS];
        self.old_log_e2 = [-28.0; 2 * NB_EBANDS];
        self.background_log_e = [0.0; 2 * NB_EBANDS];
    }

    /// First coded band (17 in hybrid frames, else 0).
    pub fn set_start_band(&mut self, start: usize) {
        self.start = start.min(NB_EBANDS - 1);
    }

    /// Last coded band + 1, from the TOC bandwidth.
    pub fn set_end_band(&mut self, end: usize) {
        self.end = end.clamp(1, NB_EBANDS);
    }

    /// Channels coded in the frames that follow (the TOC stereo flag).
    pub fn set_stream_channels(&mut self, channels: usize) {
        self.stream_channels = channels.clamp(1, 2);
    }

    /// The final range coder state of the last frame (for testing).
    pub fn final_range(&self) -> u32 {
        self.rng
    }

    /// Decode one frame of `frame_size` samples per channel into `pcm`
    /// (interleaved, `channels` wide), adding to it when `accum`. `data`
    /// is the frame's bytes (`None` or 1 byte: conceal a lost frame); with
    /// `rd` the frame continues that range decoder (hybrid / CELT-only
    /// Opus frames), otherwise a decoder is started on `data`.
    pub fn decode(
        &mut self,
        data: Option<&[u8]>,
        rd: Option<&mut RangeDecoder<'_>>,
        pcm: &mut [f32],
        frame_size: usize,
        accum: bool,
    ) -> Result<usize, CeltError> {
        let lm = match (0..=MAX_LM).find(|&lm| SHORT_MDCT << lm == frame_size) {
            Some(lm) => lm,
            None => return Err(CeltError::BadArgument),
        };
        let n = frame_size;
        if pcm.len() < n * self.channels {
            return Err(CeltError::BadArgument);
        }
        let data = match data {
            Some(d) if d.len() > 1 => d,
            _ => {
                self.decode_lost(n, lm);
                self.deemphasis(pcm, n, accum);
                return Ok(n);
            }
        };
        if data.len() > 1275 {
            return Err(CeltError::BadArgument);
        }
        match rd {
            Some(rd) => self.decode_frame(data.len(), rd, pcm, n, lm, accum),
            None => {
                let mut local = RangeDecoder::new(data);
                self.decode_frame(data.len(), &mut local, pcm, n, lm, accum)
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn decode_frame(
        &mut self,
        len: usize,
        dec: &mut RangeDecoder<'_>,
        pcm: &mut [f32],
        n: usize,
        lm: usize,
        accum: bool,
    ) -> Result<usize, CeltError> {
        let cc = self.channels;
        let c = self.stream_channels;
        let start = self.start;
        let end = self.end.max(start + 1);
        let eff_end = end.min(NB_EBANDS);
        let m = 1usize << lm;
        let lm_i = lm as i32;

        if c == 1 {
            for i in 0..NB_EBANDS {
                self.old_band_e[i] = self.old_band_e[i].max(self.old_band_e[NB_EBANDS + i]);
            }
        }

        let mut total_bits = (len * 8) as i32;
        let mut tell = dec.tell();
        let silence = if tell >= total_bits {
            true
        } else if tell == 1 {
            dec.decode_bit_logp(15)
        } else {
            false
        };
        if silence {
            tell = (len * 8) as i32;
            dec.pretend_used(tell);
        }

        let mut postfilter_gain = 0f32;
        let mut postfilter_pitch = 0i32;
        let mut postfilter_tapset = 0usize;
        if start == 0 && tell + 16 <= total_bits {
            if dec.decode_bit_logp(1) {
                let octave = dec.decode_uint(6) as i32;
                postfilter_pitch = (16 << octave) + dec.decode_bits((4 + octave) as u32) as i32 - 1;
                let qg = dec.decode_bits(3) as i32;
                if dec.tell() + 2 <= total_bits {
                    postfilter_tapset = dec.decode_icdf(&TAPSET_ICDF, 2);
                }
                postfilter_gain = 0.093_75 * (qg + 1) as f32;
            }
            tell = dec.tell();
        }

        let is_transient = if lm > 0 && tell + 3 <= total_bits {
            let t = dec.decode_bit_logp(3);
            tell = dec.tell();
            t
        } else {
            false
        };
        let short_blocks = is_transient;

        let intra_ener = if tell + 3 <= total_bits {
            dec.decode_bit_logp(3)
        } else {
            false
        };
        if !intra_ener && self.loss_duration != 0 {
            self.safe_energy_after_loss(start, end, lm);
        }
        unquant_coarse_energy(start, end, &mut self.old_band_e, intra_ener, dec, c, lm);

        let mut tf_res = [0i32; NB_EBANDS];
        tf_decode(start, end, is_transient, &mut tf_res, lm, dec);

        tell = dec.tell();
        let spread_decision = if tell + 4 <= total_bits {
            dec.decode_icdf(&SPREAD_ICDF, 5) as i32
        } else {
            SPREAD_NORMAL
        };

        let mut cap = [0i32; NB_EBANDS];
        init_caps(&mut cap, lm, c);

        let mut offsets = [0i32; NB_EBANDS];
        let mut dynalloc_logp = 6;
        total_bits <<= BITRES;
        let mut tell_frac = dec.tell_frac() as i32;
        for i in start..end {
            let width = ((c * (EBANDS[i + 1] - EBANDS[i]) as usize) << lm) as i32;
            let quanta = (width << BITRES).min((6 << BITRES).max(width));
            let mut dynalloc_loop_logp = dynalloc_logp;
            let mut boost = 0;
            while tell_frac + (dynalloc_loop_logp << BITRES) < total_bits && boost < cap[i] {
                let flag = dec.decode_bit_logp(dynalloc_loop_logp as u32);
                tell_frac = dec.tell_frac() as i32;
                if !flag {
                    break;
                }
                boost += quanta;
                total_bits -= quanta;
                dynalloc_loop_logp = 1;
            }
            offsets[i] = boost;
            if boost > 0 {
                dynalloc_logp = 2.max(dynalloc_logp - 1);
            }
        }

        let alloc_trim = if tell_frac + (6 << BITRES) <= total_bits {
            dec.decode_icdf(&TRIM_ICDF, 7) as i32
        } else {
            5
        };

        let mut bits = (((len * 8) as i32) << BITRES) - dec.tell_frac() as i32 - 1;
        let anti_collapse_rsv = if is_transient && lm >= 2 && bits >= ((lm as i32 + 2) << BITRES) {
            1 << BITRES
        } else {
            0
        };
        bits -= anti_collapse_rsv;

        let mut pulses = [0i32; NB_EBANDS];
        let mut fine_quant = [0i32; NB_EBANDS];
        let mut fine_priority = [0i32; NB_EBANDS];
        let mut intensity = 0i32;
        let mut dual_stereo = false;
        let mut balance = 0i32;
        let coded_bands = compute_allocation(
            start,
            end,
            &offsets,
            &cap,
            alloc_trim,
            &mut intensity,
            &mut dual_stereo,
            bits,
            &mut balance,
            &mut pulses,
            &mut fine_quant,
            &mut fine_priority,
            c,
            lm,
            dec,
        );

        unquant_fine_energy(start, end, &mut self.old_band_e, &fine_quant, dec, c);

        for ch in 0..cc {
            let mem = &mut self.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
            mem.copy_within(n.., 0);
        }

        let mut collapse_masks = [0u8; 2 * NB_EBANDS];
        let x = &mut self.x[..c * n];
        {
            let mut ctx = BandCtx::new(dec, self.rng);
            ctx.intensity = intensity;
            ctx.spread = spread_decision;
            ctx.disable_inv = self.disable_inv;
            quant_all_bands(
                &mut ctx,
                &mut self.bands,
                start,
                end,
                x,
                c,
                n,
                &mut collapse_masks[..c * NB_EBANDS],
                &pulses,
                short_blocks,
                dual_stereo,
                &tf_res,
                ((len * 8) << BITRES) as i32 - anti_collapse_rsv,
                balance,
                lm_i,
                coded_bands,
            );
            self.rng = ctx.seed;
        }

        let mut anti_collapse_on = false;
        if anti_collapse_rsv > 0 {
            anti_collapse_on = dec.decode_bits(1) != 0;
        }
        let bits_left = (len * 8) as i32 - dec.tell();
        unquant_energy_finalise(
            start,
            end,
            &mut self.old_band_e,
            &fine_quant,
            &fine_priority,
            bits_left,
            dec,
            c,
        );
        if anti_collapse_on {
            anti_collapse(
                x,
                &collapse_masks,
                lm_i,
                c,
                n,
                start,
                end,
                &self.old_band_e,
                &self.old_log_e,
                &self.old_log_e2,
                &pulses,
                self.rng,
            );
        }

        if silence {
            for v in self.old_band_e[..c * NB_EBANDS].iter_mut() {
                *v = -28.0;
            }
        }

        self.synthesis(n, start, eff_end, c, is_transient, lm, silence);

        let out_off = DECODE_BUFFER_SIZE - n;
        for ch in 0..cc {
            self.postfilter_period = self.postfilter_period.max(COMBFILTER_MINPERIOD);
            self.postfilter_period_old = self.postfilter_period_old.max(COMBFILTER_MINPERIOD);
            let mem = &mut self.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
            comb_filter(
                mem,
                out_off,
                self.postfilter_period_old,
                self.postfilter_period,
                SHORT_MDCT,
                self.postfilter_gain_old,
                self.postfilter_gain,
                self.postfilter_tapset_old,
                self.postfilter_tapset,
                OVERLAP,
            );
            if lm != 0 {
                comb_filter(
                    mem,
                    out_off + SHORT_MDCT,
                    self.postfilter_period,
                    postfilter_pitch,
                    n - SHORT_MDCT,
                    self.postfilter_gain,
                    postfilter_gain,
                    self.postfilter_tapset,
                    postfilter_tapset,
                    OVERLAP,
                );
            }
        }
        self.postfilter_period_old = self.postfilter_period;
        self.postfilter_gain_old = self.postfilter_gain;
        self.postfilter_tapset_old = self.postfilter_tapset;
        self.postfilter_period = postfilter_pitch;
        self.postfilter_gain = postfilter_gain;
        self.postfilter_tapset = postfilter_tapset;
        if lm != 0 {
            self.postfilter_period_old = self.postfilter_period;
            self.postfilter_gain_old = self.postfilter_gain;
            self.postfilter_tapset_old = self.postfilter_tapset;
        }

        if c == 1 {
            let (a, b) = self.old_band_e.split_at_mut(NB_EBANDS);
            b.copy_from_slice(a);
        }
        if !is_transient {
            self.old_log_e2 = self.old_log_e;
            self.old_log_e = self.old_band_e;
        } else {
            for i in 0..2 * NB_EBANDS {
                self.old_log_e[i] = self.old_log_e[i].min(self.old_band_e[i]);
            }
        }
        let max_background_increase = 160.min(self.loss_duration + m as i32) as f32 * 0.001;
        for i in 0..2 * NB_EBANDS {
            self.background_log_e[i] =
                (self.background_log_e[i] + max_background_increase).min(self.old_band_e[i]);
        }
        for ch in 0..2 {
            for i in (0..start).chain(end..NB_EBANDS) {
                self.old_band_e[ch * NB_EBANDS + i] = 0.0;
                self.old_log_e[ch * NB_EBANDS + i] = -28.0;
                self.old_log_e2[ch * NB_EBANDS + i] = -28.0;
            }
        }
        self.rng = dec.rng();

        self.deemphasis(pcm, n, accum);
        self.loss_duration = 0;
        self.plc_duration = 0;
        self.plc_pitch = 0;
        if dec.tell() > (8 * len) as i32 {
            return Err(CeltError::Overrun);
        }
        Ok(n)
    }

    /// After a loss, keep the energy prediction from overshooting.
    fn safe_energy_after_loss(&mut self, start: usize, end: usize, lm: usize) {
        let missing = 10.min(self.loss_duration >> lm);
        let safety = match lm {
            0 => 1.5,
            1 => 0.5,
            _ => 0.0,
        };
        for ch in 0..2 {
            for i in start..end {
                let k = ch * NB_EBANDS + i;
                if self.old_band_e[k] < self.old_log_e[k].max(self.old_log_e2[k]) {
                    let e0 = self.old_band_e[k];
                    let e1 = self.old_log_e[k];
                    let e2 = self.old_log_e2[k];
                    let mut slope = (e1 - e0).max(0.5 * (e2 - e0));
                    slope = slope.min(2.0);
                    let e0 = e0 - (0f32).max((1 + missing) as f32 * slope);
                    self.old_band_e[k] = (-20f32).max(e0);
                } else {
                    self.old_band_e[k] = self.old_band_e[k]
                        .min(self.old_log_e[k])
                        .min(self.old_log_e2[k]);
                }
                self.old_band_e[k] -= safety;
            }
        }
    }

    /// `celt_synthesis`: denormalise the bands in `self.x` and run the
    /// inverse MDCTs into the decode buffers.
    #[allow(clippy::too_many_arguments)]
    fn synthesis(
        &mut self,
        n: usize,
        start: usize,
        eff_end: usize,
        c: usize,
        is_transient: bool,
        lm: usize,
        silence: bool,
    ) {
        let cc = self.channels;
        let m = 1usize << lm;
        let (b_count, nb, shift) = if is_transient {
            (m, SHORT_MDCT, MAX_LM)
        } else {
            (1, SHORT_MDCT << lm, MAX_LM - lm)
        };
        let out_off = DECODE_BUFFER_SIZE - n;
        let freq = &mut self.freq[..n];
        if cc == 2 && c == 1 {
            denormalise_bands(
                &self.x[..n],
                freq,
                &self.old_band_e,
                start,
                eff_end,
                m,
                silence,
            );
            for ch in 0..2 {
                let mem = &mut self.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
                for b in 0..b_count {
                    mdct::backward(
                        &freq[b..],
                        &mut mem[out_off + nb * b..],
                        &WINDOW120,
                        OVERLAP,
                        shift,
                        b_count,
                        &mut self.fft,
                    );
                }
            }
        } else if cc == 1 && c == 2 {
            denormalise_bands(
                &self.x[..n],
                freq,
                &self.old_band_e,
                start,
                eff_end,
                m,
                silence,
            );
            // The second channel goes through the head of the output
            // buffer, as the reference does (it is overwritten below).
            let mem = &mut self.decode_mem[..BUF_LEN];
            {
                let freq2 = &mut mem[out_off + OVERLAP / 2..out_off + OVERLAP / 2 + n];
                denormalise_bands(
                    &self.x[n..2 * n],
                    freq2,
                    &self.old_band_e[NB_EBANDS..],
                    start,
                    eff_end,
                    m,
                    silence,
                );
            }
            for i in 0..n {
                freq[i] = 0.5 * freq[i] + 0.5 * mem[out_off + OVERLAP / 2 + i];
            }
            for b in 0..b_count {
                mdct::backward(
                    &freq[b..],
                    &mut mem[out_off + nb * b..],
                    &WINDOW120,
                    OVERLAP,
                    shift,
                    b_count,
                    &mut self.fft,
                );
            }
        } else {
            for ch in 0..cc {
                denormalise_bands(
                    &self.x[ch * n..(ch + 1) * n],
                    freq,
                    &self.old_band_e[ch * NB_EBANDS..],
                    start,
                    eff_end,
                    m,
                    silence,
                );
                let mem = &mut self.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
                for b in 0..b_count {
                    mdct::backward(
                        &freq[b..],
                        &mut mem[out_off + nb * b..],
                        &WINDOW120,
                        OVERLAP,
                        shift,
                        b_count,
                        &mut self.fft,
                    );
                }
            }
        }
    }

    /// `deemphasis`, writing (or adding) `n` samples per channel of the
    /// decode buffers' output region into `pcm`.
    fn deemphasis(&mut self, pcm: &mut [f32], n: usize, accum: bool) {
        let cc = self.channels;
        let out_off = DECODE_BUFFER_SIZE - n;
        const SCALE: f32 = 1.0 / 32768.0;
        for ch in 0..cc {
            let x = &self.decode_mem[ch * BUF_LEN + out_off..ch * BUF_LEN + out_off + n];
            let mut m = self.preemph_mem[ch];
            if accum {
                for (j, &v) in x.iter().enumerate() {
                    let tmp = v + m + 1e-30;
                    m = PREEMPH * tmp;
                    pcm[j * cc + ch] += SCALE * tmp;
                }
            } else {
                for (j, &v) in x.iter().enumerate() {
                    let tmp = v + 1e-30 + m;
                    m = PREEMPH * tmp;
                    pcm[j * cc + ch] = SCALE * tmp;
                }
            }
            self.preemph_mem[ch] = m;
        }
    }

    /// Conceal a lost frame using pitch repetition when a reliable periodic
    /// pitch is present in the decoded history, falling back to the
    /// reference's noise-based concealment (`celt_decode_lost`,
    /// `FRAME_PLC_NOISE`).
    fn decode_lost(&mut self, n: usize, lm: usize) {
        let c = self.channels;
        for ch in 0..c {
            let mem = &mut self.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
            mem.copy_within(n.., 0);
        }
        let out_off = DECODE_BUFFER_SIZE - n;
        let loss_ms = self.loss_duration as f32 * 2.5;
        if self.start == 0 && loss_ms < PLC_MAX_PITCH_MS {
            if self.plc_duration == 0 {
                self.plc_pitch = self.find_plc_pitch(out_off).unwrap_or(0) as i32;
            }
            if self.plc_pitch > 0 {
                let period = (self.plc_pitch as usize).clamp(PLC_MIN_PITCH, out_off.min(MAX_FRAME));
                self.decode_lost_pitch(n, lm, out_off, period);
                return;
            }
        }
        self.plc_pitch = 0;
        self.decode_lost_noise(n, lm, out_off);
    }

    /// Pitch-based concealment for voiced lost frames: repeats the last
    /// detected pitch cycle with a smooth per-sample amplitude fade. It joins
    /// the frame before and the next one the way two inverse MDCTs do.
    fn decode_lost_pitch(&mut self, n: usize, lm: usize, out_off: usize, period: usize) {
        let c = self.channels;
        let start = self.start;
        let end = self.end.max(start + 1);
        let decay = if self.loss_duration == 0 { 1.0 } else { 0.5 };
        for ch in 0..c {
            for i in start..end {
                let k = ch * NB_EBANDS + i;
                self.old_band_e[k] = self.background_log_e[k].max(self.old_band_e[k] - decay);
            }
        }

        let start_ms = self.loss_duration as f32 * 2.5;
        let end_ms = start_ms + (1 << lm) as f32 * 2.5;
        let g_start = plc_pitch_gain(start_ms);
        let g_end = plc_pitch_gain(end_ms);
        // `mem[out_off - period .. out_off]` already carries `g_start` on
        // consecutive lost frames, so ramp by the relative gain ratio.
        let g_rel = if g_start > 1e-6 { g_end / g_start } else { 0.0 };
        let inv_n = 1.0 / n as f32;
        debug_assert!(n >= OVERLAP);

        for ch in 0..c {
            let mem = &mut self.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
            // Copy one pitch cycle into pre-allocated scratch (`self.freq`).
            let cycle = &mut self.freq[..period];
            cycle.copy_from_slice(&mem[out_off - period..out_off]);
            // How the sound goes on.
            let goes_on = |i: usize| {
                let g = 1.0 + (g_rel - 1.0) * (i.min(n) as f32 * inv_n);
                g * cycle[i % period]
            };
            // The end of the frame before lies there folded in half, as an
            // inverse MDCT leaves it: it only adds up with what goes on when
            // that is folded too.
            for i in 0..OVERLAP / 2 {
                let j = OVERLAP - 1 - i;
                let (w1, w2) = (WINDOW120[i], WINDOW120[j]);
                let before = mem[out_off + i];
                let now = w2 * goes_on(j) - w1 * goes_on(i);
                mem[out_off + i] = before * w2 - now * w1;
                mem[out_off + j] = before * w1 + now * w2;
            }
            for i in OVERLAP..n {
                mem[out_off + i] = goes_on(i);
            }
            // The same for the frame that comes next.
            for i in 0..OVERLAP / 2 {
                let j = OVERLAP - 1 - i;
                let (w1, w2) = (WINDOW120[i], WINDOW120[j]);
                mem[out_off + n + i] = w2 * goes_on(n + i) + w1 * goes_on(n + j);
                mem[out_off + n + j] = 0.0;
            }
        }

        self.loss_duration = 10_000.min(self.loss_duration + (1 << lm));
        self.plc_duration = 10_000.min(self.plc_duration + (1 << lm));
    }

    /// Find the fundamental pitch period in `decode_mem[..out_off]` using
    /// normalized autocorrelation across active channels. Returns `None` if
    /// the history is too short, silent, or insufficiently periodic.
    fn find_plc_pitch(&self, out_off: usize) -> Option<usize> {
        let max_pitch = out_off
            .saturating_sub(PLC_PITCH_CORR_LEN)
            .min(PLC_MAX_PITCH);
        if max_pitch < PLC_MIN_PITCH {
            return None;
        }
        let c = self.channels;
        let win_start = out_off - PLC_PITCH_CORR_LEN;
        let mut e0 = 0.0f32;
        for ch in 0..c {
            let mem = &self.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
            for &v in &mem[win_start..out_off] {
                e0 += v * v;
            }
        }
        if !e0.is_finite() || e0 < PLC_MIN_ENERGY {
            return None;
        }

        let mut best_lag = 0usize;
        let mut best_corr = 0.0f32;
        // Prefer the bitstream postfilter period if it is strong and valid.
        if self.postfilter_gain > 0.0 {
            let pf = self.postfilter_period;
            if pf >= PLC_MIN_PITCH as i32 && (pf as usize) <= max_pitch {
                let lag = pf as usize;
                let corr = self.plc_nacf(win_start, lag, e0);
                if corr >= PLC_MIN_PITCH_CORR {
                    best_lag = lag;
                    best_corr = corr;
                }
            }
        }

        // Coarse search (step 2) over the full range, then refine around peak.
        let mut coarse_best = 0usize;
        let mut coarse_corr = 0.0f32;
        let mut lag = PLC_MIN_PITCH;
        while lag <= max_pitch {
            let corr = self.plc_nacf(win_start, lag, e0);
            if corr > coarse_corr + 0.01 {
                coarse_corr = corr;
                coarse_best = lag;
            }
            lag += 2;
        }
        if coarse_best > 0 {
            let lo = coarse_best.saturating_sub(2).max(PLC_MIN_PITCH);
            let hi = (coarse_best + 2).min(max_pitch);
            for cand in lo..=hi {
                let corr = self.plc_nacf(win_start, cand, e0);
                if corr > best_corr {
                    best_corr = corr;
                    best_lag = cand;
                }
            }
        }

        if best_lag == 0 || best_corr < PLC_MIN_PITCH_CORR {
            return None;
        }

        // Guard against octave doubling by checking sub-multiples (T/2, T/3).
        let mut fundamental = best_lag;
        for div in [3usize, 2usize] {
            let sub = best_lag / div;
            if sub >= PLC_MIN_PITCH {
                let lo = sub.saturating_sub(1).max(PLC_MIN_PITCH);
                let hi = (sub + 1).min(max_pitch);
                for cand in lo..=hi {
                    if self.plc_nacf(win_start, cand, e0) >= best_corr * 0.96 {
                        fundamental = cand;
                        break;
                    }
                }
                if fundamental != best_lag {
                    break;
                }
            }
        }
        Some(fundamental)
    }

    /// Normalized autocorrelation at `lag` over `PLC_PITCH_CORR_LEN` samples
    /// starting at `win_start`, summed across all output channels.
    fn plc_nacf(&self, win_start: usize, lag: usize, e0: f32) -> f32 {
        let c = self.channels;
        let mut num = 0.0f32;
        let mut e1 = 0.0f32;
        for ch in 0..c {
            let mem = &self.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
            for i in 0..PLC_PITCH_CORR_LEN {
                let a = mem[win_start + i];
                let b = mem[win_start + i - lag];
                num += a * b;
                e1 += b * b;
            }
        }
        if !e1.is_finite() || e1 < PLC_MIN_ENERGY {
            return 0.0;
        }
        let denom = (e0 * e1).sqrt();
        if denom > 0.0 && denom.is_finite() {
            (num / denom).clamp(-1.0, 1.0)
        } else {
            0.0
        }
    }

    /// Noise-based concealment of a lost frame (`celt_decode_lost`,
    /// `FRAME_PLC_NOISE`).
    fn decode_lost_noise(&mut self, n: usize, lm: usize, out_off: usize) {
        let c = self.channels;
        let start = self.start;
        let end = self.end.max(start + 1);
        let eff_end = start.max(end.min(NB_EBANDS));
        let decay = if self.loss_duration == 0 { 1.5 } else { 0.5 };
        for ch in 0..c {
            for i in start..end {
                let k = ch * NB_EBANDS + i;
                self.old_band_e[k] = self.background_log_e[k].max(self.old_band_e[k] - decay);
            }
        }
        let mut seed = self.rng;
        for ch in 0..c {
            for i in start..eff_end {
                let boffs = n * ch + ((EBANDS[i] as usize) << lm);
                let blen = ((EBANDS[i + 1] - EBANDS[i]) as usize) << lm;
                let band = &mut self.x[boffs..boffs + blen];
                for v in band.iter_mut() {
                    seed = lcg_rand(seed);
                    *v = ((seed as i32) >> 20) as f32;
                }
                renormalise_vector(band, 1.0);
            }
        }
        self.rng = seed;
        self.synthesis(n, start, eff_end, c, false, lm, false);
        for ch in 0..c {
            self.postfilter_period = self.postfilter_period.max(COMBFILTER_MINPERIOD);
            self.postfilter_period_old = self.postfilter_period_old.max(COMBFILTER_MINPERIOD);
            let mem = &mut self.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
            comb_filter(
                mem,
                out_off,
                self.postfilter_period_old,
                self.postfilter_period,
                SHORT_MDCT,
                self.postfilter_gain_old,
                self.postfilter_gain,
                self.postfilter_tapset_old,
                self.postfilter_tapset,
                OVERLAP,
            );
            if lm != 0 {
                comb_filter(
                    mem,
                    out_off + SHORT_MDCT,
                    self.postfilter_period,
                    self.postfilter_period,
                    n - SHORT_MDCT,
                    self.postfilter_gain,
                    self.postfilter_gain,
                    self.postfilter_tapset,
                    self.postfilter_tapset,
                    OVERLAP,
                );
            }
        }
        self.postfilter_period_old = self.postfilter_period;
        self.postfilter_gain_old = self.postfilter_gain;
        self.postfilter_tapset_old = self.postfilter_tapset;
        self.loss_duration = 10_000.min(self.loss_duration + (1 << lm));
        self.plc_duration = 10_000.min(self.plc_duration + (1 << lm));
    }
}

/// Target linear gain for pitch-based PLC at `loss_ms` milliseconds of
/// consecutive packet loss.
fn plc_pitch_gain(loss_ms: f32) -> f32 {
    if loss_ms <= 20.0 {
        1.0 - 0.005 * loss_ms
    } else {
        0.90 * 0.72_f32.powf((loss_ms - 20.0) / 20.0)
    }
}

/// `comb_filter`, in place on `buf[at..at + n]` (reading up to
/// `max(t0, t1) + 2` samples before `at`).
#[allow(clippy::too_many_arguments)]
fn comb_filter(
    buf: &mut [f32],
    at: usize,
    t0: i32,
    t1: i32,
    n: usize,
    g0: f32,
    g1: f32,
    tapset0: usize,
    tapset1: usize,
    mut overlap: usize,
) {
    if g0 == 0.0 && g1 == 0.0 {
        return;
    }
    let t0 = t0.max(COMBFILTER_MINPERIOD) as usize;
    let t1 = t1.max(COMBFILTER_MINPERIOD) as usize;
    // Periods come from at most 10 coded bits: always inside the history.
    if at < t0.max(t1) + 2 {
        return;
    }
    let tg0 = COMB_GAINS[tapset0.min(2)];
    let tg1 = COMB_GAINS[tapset1.min(2)];
    let (g00, g01, g02) = (g0 * tg0[0], g0 * tg0[1], g0 * tg0[2]);
    let (g10, g11, g12) = (g1 * tg1[0], g1 * tg1[1], g1 * tg1[2]);
    if g0 == g1 && t0 == t1 && tapset0 == tapset1 {
        overlap = 0;
    }
    let overlap = overlap.min(n);
    for i in 0..overlap {
        let p = at + i;
        let x0 = buf[p - t1 + 2];
        let x1 = buf[p - t1 + 1];
        let x2 = buf[p - t1];
        let x3 = buf[p - t1 - 1];
        let x4 = buf[p - t1 - 2];
        let f = WINDOW120[i] * WINDOW120[i];
        buf[p] = buf[p]
            + ((1.0 - f) * g00) * buf[p - t0]
            + ((1.0 - f) * g01) * (buf[p - t0 + 1] + buf[p - t0 - 1])
            + ((1.0 - f) * g02) * (buf[p - t0 + 2] + buf[p - t0 - 2])
            + (f * g10) * x2
            + (f * g11) * (x1 + x3)
            + (f * g12) * (x0 + x4);
    }
    if g1 == 0.0 {
        return;
    }
    for i in overlap..n {
        let p = at + i;
        let x0 = buf[p - t1 + 2];
        let x1 = buf[p - t1 + 1];
        let x2 = buf[p - t1];
        let x3 = buf[p - t1 - 1];
        let x4 = buf[p - t1 - 2];
        buf[p] = buf[p] + g10 * x2 + g11 * (x1 + x3) + g12 * (x0 + x4);
    }
}

/// `tf_decode`.
fn tf_decode(
    start: usize,
    end: usize,
    is_transient: bool,
    tf_res: &mut [i32; NB_EBANDS],
    lm: usize,
    dec: &mut RangeDecoder,
) {
    let mut budget = dec.storage() * 8;
    let mut tell = dec.tell() as u32;
    let mut logp: u32 = if is_transient { 2 } else { 4 };
    let tf_select_rsv = lm > 0 && tell + logp < budget;
    if tf_select_rsv {
        budget -= 1;
    }
    let mut tf_changed = 0;
    let mut curr = 0;
    for r in tf_res.iter_mut().take(end).skip(start) {
        if tell + logp <= budget {
            curr ^= i32::from(dec.decode_bit_logp(logp));
            tell = dec.tell() as u32;
            tf_changed |= curr;
        }
        *r = curr;
        logp = if is_transient { 4 } else { 5 };
    }
    let row = &TF_SELECT_TABLE[lm];
    let t = 4 * usize::from(is_transient);
    let mut tf_select = 0;
    if tf_select_rsv && row[t + tf_changed as usize] != row[t + 2 + tf_changed as usize] {
        tf_select = usize::from(dec.decode_bit_logp(1));
    }
    for r in tf_res.iter_mut().take(end).skip(start) {
        *r = i32::from(row[t + 2 * tf_select + *r as usize]);
    }
}

/// `init_caps`.
fn init_caps(cap: &mut [i32; NB_EBANDS], lm: usize, c: usize) {
    for (i, v) in cap.iter_mut().enumerate() {
        let n = ((EBANDS[i + 1] - EBANDS[i]) as i32) << lm;
        let caps = i32::from(CACHE_CAPS50[NB_EBANDS * (2 * lm + c - 1) + i]);
        *v = ((caps + 64) * c as i32 * n) >> 2;
    }
}

/// `ec_laplace_decode`.
fn laplace_decode(dec: &mut RangeDecoder, fs0: u32, decay: i32) -> i32 {
    const MINP: u32 = 1;
    const NMIN: u32 = 16;
    let mut val = 0i32;
    let mut fl = 0u32;
    let mut fs = fs0;
    let fm = dec.decode_bin(15);
    if fm >= fs {
        val += 1;
        fl = fs;
        let ft = 32768 - MINP * (2 * NMIN) - fs0;
        fs = ((ft as i64 * i64::from(16384 - decay)) >> 15) as u32 + MINP;
        while fs > MINP && fm >= fl + 2 * fs {
            fs *= 2;
            fl += fs;
            fs = (((fs - 2 * MINP) as i64 * i64::from(decay)) >> 15) as u32;
            fs += MINP;
            val += 1;
        }
        if fs <= MINP {
            let di = (fm - fl) >> 1;
            val += di as i32;
            fl += 2 * di * MINP;
        }
        if fm < fl + fs {
            val = -val;
        } else {
            fl += fs;
        }
    }
    let fl = fl.min(32767);
    let fh = (fl + fs).min(32768).max(fl + 1);
    dec.update(fl, fh, 32768);
    val
}

/// `unquant_coarse_energy`.
fn unquant_coarse_energy(
    start: usize,
    end: usize,
    old: &mut [f32; 2 * NB_EBANDS],
    intra: bool,
    dec: &mut RangeDecoder,
    c: usize,
    lm: usize,
) {
    let model = &E_PROB_MODEL[(lm * 2 + usize::from(intra)) * 42..][..42];
    let mut prev = [0f32; 2];
    let (coef, beta) = if intra {
        (0.0, BETA_INTRA)
    } else {
        (PRED_COEF[lm], BETA_COEF[lm])
    };
    let budget = (dec.storage() * 8) as i32;
    for i in start..end {
        for ch in 0..c {
            let tell = dec.tell();
            let qi = if budget - tell >= 15 {
                let pi = 2 * i.min(20);
                laplace_decode(
                    dec,
                    u32::from(model[pi]) << 7,
                    i32::from(model[pi + 1]) << 6,
                )
            } else if budget - tell >= 2 {
                let q = dec.decode_icdf(&SMALL_ENERGY_ICDF, 2) as i32;
                (q >> 1) ^ -(q & 1)
            } else if budget - tell >= 1 {
                -i32::from(dec.decode_bit_logp(1))
            } else {
                -1
            };
            let q = qi as f32;
            let k = i + ch * NB_EBANDS;
            old[k] = old[k].max(-9.0);
            let tmp = coef * old[k] + prev[ch] + q;
            old[k] = tmp;
            prev[ch] = prev[ch] + q - beta * q;
        }
    }
}

/// `unquant_fine_energy`.
fn unquant_fine_energy(
    start: usize,
    end: usize,
    old: &mut [f32; 2 * NB_EBANDS],
    fine_quant: &[i32; NB_EBANDS],
    dec: &mut RangeDecoder,
    c: usize,
) {
    for i in start..end {
        let extra = fine_quant[i];
        if extra <= 0 {
            continue;
        }
        if dec.tell() + c as i32 * extra > (dec.storage() * 8) as i32 {
            continue;
        }
        for ch in 0..c {
            let q2 = dec.decode_bits(extra as u32);
            let mut offset =
                (q2 as f32 + 0.5) * (1 << (14 - extra.min(14))) as f32 * (1.0 / 16384.0) - 0.5;
            offset *= (1 << 14) as f32 * (1.0 / 16384.0);
            old[i + ch * NB_EBANDS] += offset;
        }
    }
}

/// `unquant_energy_finalise`.
#[allow(clippy::too_many_arguments)]
fn unquant_energy_finalise(
    start: usize,
    end: usize,
    old: &mut [f32; 2 * NB_EBANDS],
    fine_quant: &[i32; NB_EBANDS],
    fine_priority: &[i32; NB_EBANDS],
    mut bits_left: i32,
    dec: &mut RangeDecoder,
    c: usize,
) {
    for prio in 0..2 {
        let mut i = start;
        while i < end && bits_left >= c as i32 {
            if fine_quant[i] >= MAX_FINE_BITS || fine_priority[i] != prio {
                i += 1;
                continue;
            }
            for ch in 0..c {
                let q2 = dec.decode_bits(1);
                let offset = (q2 as f32 - 0.5)
                    * (1 << (14 - fine_quant[i] - 1).clamp(0, 14)) as f32
                    * (1.0 / 16384.0);
                old[i + ch * NB_EBANDS] += offset;
                bits_left -= 1;
            }
            i += 1;
        }
    }
}

/// `clt_compute_allocation` + `interp_bits2pulses` (decoder side).
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn compute_allocation(
    start: usize,
    end: usize,
    offsets: &[i32; NB_EBANDS],
    cap: &[i32; NB_EBANDS],
    alloc_trim: i32,
    intensity: &mut i32,
    dual_stereo: &mut bool,
    total: i32,
    balance_out: &mut i32,
    bits: &mut [i32; NB_EBANDS],
    ebits: &mut [i32; NB_EBANDS],
    fine_priority: &mut [i32; NB_EBANDS],
    c: usize,
    lm: usize,
    dec: &mut RangeDecoder,
) -> usize {
    let ci = c as i32;
    let mut total = total.max(0);
    let len = NB_EBANDS;
    let mut skip_start = start;
    let skip_rsv = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
    total -= skip_rsv;
    let mut intensity_rsv = 0;
    let mut dual_stereo_rsv = 0;
    if c == 2 {
        intensity_rsv = i32::from(LOG2_FRAC_TABLE[end - start]);
        if intensity_rsv > total {
            intensity_rsv = 0;
        } else {
            total -= intensity_rsv;
            dual_stereo_rsv = if total >= 1 << BITRES { 1 << BITRES } else { 0 };
            total -= dual_stereo_rsv;
        }
    }
    let width = |j: usize| (EBANDS[j + 1] - EBANDS[j]) as i32;
    let mut bits1 = [0i32; NB_EBANDS];
    let mut bits2 = [0i32; NB_EBANDS];
    let mut thresh = [0i32; NB_EBANDS];
    let mut trim_offset = [0i32; NB_EBANDS];
    for j in start..end {
        thresh[j] = (ci << BITRES).max((3 * width(j)) << lm << BITRES >> 4);
        trim_offset[j] = (ci
            * width(j)
            * (alloc_trim - 5 - lm as i32)
            * (end - j - 1) as i32
            * (1 << (lm + BITRES as usize)))
            >> 6;
        if width(j) << lm == 1 {
            trim_offset[j] -= ci << BITRES;
        }
    }
    let alloc = |v: usize, j: usize| i32::from(BAND_ALLOCATION[v * len + j]);
    let mut lo = 1i32;
    let mut hi = NB_ALLOC_VECTORS as i32 - 1;
    loop {
        let mut done = false;
        let mut psum = 0;
        let mid = (lo + hi) >> 1;
        for j in (start..end).rev() {
            let mut bitsj = (ci * width(j) * alloc(mid as usize, j)) << lm >> 2;
            if bitsj > 0 {
                bitsj = 0.max(bitsj + trim_offset[j]);
            }
            bitsj += offsets[j];
            if bitsj >= thresh[j] || done {
                done = true;
                psum += bitsj.min(cap[j]);
            } else if bitsj >= ci << BITRES {
                psum += ci << BITRES;
            }
        }
        if psum > total {
            hi = mid - 1;
        } else {
            lo = mid + 1;
        }
        if lo > hi {
            break;
        }
    }
    hi = lo;
    lo -= 1;
    for j in start..end {
        let mut bits1j = (ci * width(j) * alloc(lo as usize, j)) << lm >> 2;
        let mut bits2j = if hi as usize >= NB_ALLOC_VECTORS {
            cap[j]
        } else {
            (ci * width(j) * alloc(hi as usize, j)) << lm >> 2
        };
        if bits1j > 0 {
            bits1j = 0.max(bits1j + trim_offset[j]);
        }
        if bits2j > 0 {
            bits2j = 0.max(bits2j + trim_offset[j]);
        }
        if lo > 0 {
            bits1j += offsets[j];
        }
        bits2j += offsets[j];
        if offsets[j] > 0 {
            skip_start = j;
        }
        bits2j = 0.max(bits2j - bits1j);
        bits1[j] = bits1j;
        bits2[j] = bits2j;
    }

    // interp_bits2pulses
    const ALLOC_STEPS: i32 = 6;
    let alloc_floor = ci << BITRES;
    let stereo = i32::from(c > 1);
    let log_m = (lm as i32) << BITRES;
    let mut lo = 0;
    let mut hi = 1 << ALLOC_STEPS;
    for _ in 0..ALLOC_STEPS {
        let mid = (lo + hi) >> 1;
        let mut psum = 0;
        let mut done = false;
        for j in (start..end).rev() {
            let tmp = bits1[j] + ((mid * bits2[j]) >> ALLOC_STEPS);
            if tmp >= thresh[j] || done {
                done = true;
                psum += tmp.min(cap[j]);
            } else if tmp >= alloc_floor {
                psum += alloc_floor;
            }
        }
        if psum > total {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let mut psum = 0;
    let mut done = false;
    for j in (start..end).rev() {
        let mut tmp = bits1[j] + ((lo * bits2[j]) >> ALLOC_STEPS);
        if tmp < thresh[j] && !done {
            tmp = if tmp >= alloc_floor { alloc_floor } else { 0 };
        } else {
            done = true;
        }
        tmp = tmp.min(cap[j]);
        bits[j] = tmp;
        psum += tmp;
    }
    let e = |j: usize| EBANDS[j] as i32;
    let mut coded_bands = end;
    loop {
        let j = coded_bands - 1;
        if j <= skip_start {
            total += skip_rsv;
            break;
        }
        let mut left = total - psum;
        let percoeff = left / (e(coded_bands) - e(start));
        left -= (e(coded_bands) - e(start)) * percoeff;
        let rem = (left - (e(j) - e(start))).max(0);
        let band_width = e(coded_bands) - e(j);
        let mut band_bits = bits[j] + percoeff * band_width + rem;
        if band_bits >= thresh[j].max(alloc_floor + (1 << BITRES)) {
            if dec.decode_bit_logp(1) {
                break;
            }
            psum += 1 << BITRES;
            band_bits -= 1 << BITRES;
        }
        psum -= bits[j] + intensity_rsv;
        if intensity_rsv > 0 {
            intensity_rsv = i32::from(LOG2_FRAC_TABLE[j - start]);
        }
        psum += intensity_rsv;
        if band_bits >= alloc_floor {
            psum += alloc_floor;
            bits[j] = alloc_floor;
        } else {
            bits[j] = 0;
        }
        coded_bands -= 1;
    }
    if intensity_rsv > 0 {
        *intensity = start as i32 + dec.decode_uint((coded_bands + 1 - start) as u32) as i32;
    } else {
        *intensity = 0;
    }
    if *intensity <= start as i32 {
        total += dual_stereo_rsv;
        dual_stereo_rsv = 0;
    }
    *dual_stereo = if dual_stereo_rsv > 0 {
        dec.decode_bit_logp(1)
    } else {
        false
    };
    let mut left = total - psum;
    let percoeff = left / (e(coded_bands) - e(start));
    left -= (e(coded_bands) - e(start)) * percoeff;
    for j in start..coded_bands {
        bits[j] += percoeff * width(j);
    }
    for j in start..coded_bands {
        let tmp = left.min(width(j));
        bits[j] += tmp;
        left -= tmp;
    }
    let mut balance = 0;
    for j in start..coded_bands {
        let n0 = width(j);
        let n = n0 << lm;
        let bit = bits[j] + balance;
        let mut excess;
        if n > 1 {
            excess = (bit - cap[j]).max(0);
            bits[j] = bit - excess;
            let den =
                ci * n + i32::from(c == 2 && n > 2 && !*dual_stereo && (j as i32) < *intensity);
            let nclogn = den * (i32::from(LOGN400[j]) + log_m);
            let mut offset = (nclogn >> 1) - den * FINE_OFFSET;
            if n == 2 {
                offset += den << BITRES >> 2;
            }
            if bits[j] + offset < (den * 2) << BITRES {
                offset += nclogn >> 2;
            } else if bits[j] + offset < (den * 3) << BITRES {
                offset += nclogn >> 3;
            }
            ebits[j] = 0.max(bits[j] + offset + (den << (BITRES - 1)));
            ebits[j] = ((ebits[j] as u32 / den as u32) >> BITRES) as i32;
            if ci * ebits[j] > (bits[j] >> BITRES) {
                ebits[j] = bits[j] >> stereo >> BITRES;
            }
            ebits[j] = ebits[j].min(MAX_FINE_BITS);
            fine_priority[j] = i32::from(ebits[j] * (den << BITRES) >= bits[j] + offset);
            bits[j] -= (ci * ebits[j]) << BITRES;
        } else {
            excess = 0.max(bit - (ci << BITRES));
            bits[j] = bit - excess;
            ebits[j] = 0;
            fine_priority[j] = 1;
        }
        if excess > 0 {
            let extra_fine = (excess >> (stereo + BITRES as i32)).min(MAX_FINE_BITS - ebits[j]);
            ebits[j] += extra_fine;
            let extra_bits = (extra_fine * ci) << BITRES;
            fine_priority[j] = i32::from(extra_bits >= excess - balance);
            excess -= extra_bits;
        }
        balance = excess;
    }
    *balance_out = balance;
    for j in coded_bands..end {
        ebits[j] = bits[j] >> stereo >> BITRES;
        bits[j] = 0;
        fine_priority[j] = i32::from(ebits[j] < 1);
    }
    coded_bands
}

#[cfg(test)]
mod plc_tests {
    use super::*;

    fn rms(buf: &[f32]) -> f32 {
        let sum: f32 = buf.iter().map(|&v| v * v).sum();
        (sum / buf.len().max(1) as f32).sqrt()
    }

    fn prime_sine(dec: &mut CeltDecoder, freq_hz: f32, amp: f32) -> (f32, f32) {
        let omega = std::f32::consts::TAU * freq_hz / 48_000.0;
        let mut prev_s = 0.0f32;
        for ch in 0..dec.channels {
            let mem = &mut dec.decode_mem[ch * BUF_LEN..(ch + 1) * BUF_LEN];
            let mut prev = 0.0f32;
            for i in 0..DECODE_BUFFER_SIZE {
                let s = amp * (omega * i as f32).sin();
                mem[i] = s - PREEMPH * prev;
                prev = s;
            }
            // The overlap, folded as the inverse MDCT leaves it.
            let mut next = [0.0f32; OVERLAP];
            for (i, pre) in next.iter_mut().enumerate() {
                let s = amp * (omega * (DECODE_BUFFER_SIZE + i) as f32).sin();
                *pre = s - PREEMPH * prev;
                prev = s;
            }
            for i in 0..OVERLAP / 2 {
                let j = OVERLAP - 1 - i;
                mem[DECODE_BUFFER_SIZE + i] = WINDOW120[j] * next[i] + WINDOW120[i] * next[j];
            }
            if ch == 0 {
                prev_s = amp * (omega * (DECODE_BUFFER_SIZE - 1) as f32).sin();
            }
            dec.preemph_mem[ch] = PREEMPH * prev_s;
        }
        (prev_s, omega)
    }

    #[test]
    fn pitch_plc_retains_periodic_energy_and_continuity() {
        let mut dec = CeltDecoder::new(1);
        let freq = 400.0f32; // exact period = 120 samples at 48 kHz
        let amp = 8_000.0f32;
        let (last_s, omega) = prime_sine(&mut dec, freq, amp);
        let expected_rms = (amp / 32_768.0) * std::f32::consts::FRAC_1_SQRT_2;

        let mut pcm = vec![0.0f32; MAX_FRAME];
        let got = dec.decode(None, None, &mut pcm, MAX_FRAME, false).unwrap();
        assert_eq!(got, MAX_FRAME);
        assert_eq!(
            dec.plc_pitch, 120,
            "should detect exact 400 Hz pitch period"
        );
        assert!(pcm.iter().all(|v| v.is_finite()));

        // Energy retention on the first lost 20 ms frame.
        let out_rms = rms(&pcm);
        assert!(
            out_rms > expected_rms * 0.85,
            "expected voiced RMS retention, got {out_rms} vs {expected_rms}"
        );

        // Continuity at the frame boundary.
        let last_norm = last_s / 32_768.0;
        let max_step = (amp / 32_768.0) * omega * 2.0;
        let boundary_delta = (pcm[0] - last_norm).abs();
        assert!(
            boundary_delta < max_step,
            "boundary discontinuity {boundary_delta} >= {max_step}"
        );

        // Regression: the join was a click, up to half the level off.
        let tone = |i: usize| (amp / 32_768.0) * (omega * (DECODE_BUFFER_SIZE + i) as f32).sin();
        for (i, v) in pcm.iter().enumerate().take(240) {
            let off = (v - tone(i)).abs() / (amp / 32_768.0);
            assert!(off < 0.05, "sample {i}: {off}");
        }

        // High correlation with the expected sine continuation.
        let mut num = 0.0f32;
        let mut den_a = 0.0f32;
        let mut den_b = 0.0f32;
        for (i, &v) in pcm.iter().enumerate() {
            let ref_s = (omega * (DECODE_BUFFER_SIZE + i) as f32).sin();
            num += v * ref_s;
            den_a += v * v;
            den_b += ref_s * ref_s;
        }
        let corr = num / (den_a * den_b).sqrt();
        assert!(
            corr > 0.95,
            "expected harmonic phase continuity, got corr={corr}"
        );
    }

    #[test]
    fn pitch_plc_fades_smoothly_on_consecutive_losses() {
        let mut dec = CeltDecoder::new(2);
        let freq = 200.0f32; // exact period = 240 samples at 48 kHz
        let amp = 8_000.0f32;
        let (_last_s, omega) = prime_sine(&mut dec, freq, amp);
        let max_step = (amp / 32_768.0) * omega * 3.0;

        let mut pcm = vec![0.0f32; MAX_FRAME * 2];
        let mut frame_rms = Vec::new();
        let mut prev_tail = None::<f32>;

        for frame in 0..10 {
            dec.decode(None, None, &mut pcm, MAX_FRAME, false).unwrap();
            assert!(
                pcm.iter().all(|v| v.is_finite()),
                "NaN/Inf in frame {frame}"
            );
            if let Some(last) = prev_tail {
                let jump = (pcm[0] - last).abs();
                assert!(
                    jump < max_step,
                    "large boundary jump {jump} at frame {frame} (limit {max_step})"
                );
            }
            prev_tail = Some(pcm[(MAX_FRAME - 1) * 2]);
            frame_rms.push(rms(&pcm));
        }

        for w in frame_rms.windows(2) {
            assert!(
                w[1] < w[0],
                "expected monotonic fade-out across consecutive losses: {frame_rms:?}"
            );
        }
        assert!(
            frame_rms[9] < frame_rms[0] * 0.15,
            "expected substantial attenuation by 200 ms: {frame_rms:?}"
        );
    }

    #[test]
    fn pitch_plc_falls_back_to_noise_for_unvoiced_signal() {
        let mut dec = CeltDecoder::new(1);
        let mut seed = 0x1234_5678u32;
        let mem = &mut dec.decode_mem[..DECODE_BUFFER_SIZE];
        for v in mem.iter_mut() {
            seed = lcg_rand(seed);
            *v = ((seed as i32) >> 16) as f32 * 0.25;
        }
        for k in 0..NB_EBANDS {
            dec.old_band_e[k] = 2.0;
        }
        let mut pcm = vec![0.0f32; MAX_FRAME];
        dec.decode(None, None, &mut pcm, MAX_FRAME, false).unwrap();
        assert_eq!(
            dec.plc_pitch, 0,
            "unvoiced noise must fall back to noise PLC"
        );
        assert!(pcm.iter().all(|v| v.is_finite()));
    }

    #[test]
    fn pitch_plc_empty_history_no_panic_no_nan() {
        for channels in [1usize, 2] {
            for &frame_size in &[120usize, 240, 480, 960] {
                let mut dec = CeltDecoder::new(channels);
                let mut pcm = vec![0.0f32; frame_size * channels];
                dec.decode(None, None, &mut pcm, frame_size, false).unwrap();
                assert_eq!(dec.plc_pitch, 0);
                assert!(pcm.iter().all(|v| v.is_finite()));
            }
        }
    }
}
