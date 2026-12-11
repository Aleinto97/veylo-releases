//! Pure-Rust SILK decoder: the linear-prediction layer of Opus (RFC 6716
//! section 4.2, with the RFC 8251 errata).
//!
//! Decoding chain for one Opus frame (10, 20, 40 or 60 ms, i.e. one to
//! three 10/20 ms SILK frames per channel):
//!
//! header bits (VAD flags, LBRR flag, per-frame LBRR flags) -> LBRR frames
//! (parsed and discarded, as the normative decoder does when they are not
//! used for FEC) -> per SILK frame: stereo prediction weights and mid-only
//! flag -> frame type and quantisation offset -> gains (independent /
//! delta) -> NLSF stage 1/2, stabilisation, interpolation, NLSF -> LPC with
//! the range limiter and stability check -> pitch lags, LTP filters and
//! scaling -> LCG seed -> excitation (rate level, pulse counts, shell
//! coding, LSBs, signs) -> LTP + LPC synthesis with rewhitening -> PLC
//! state update, comfort noise, loss/good-frame gluing -> stereo unmixing
//! -> resampling to 48 kHz.
//!
//! The arithmetic is the reference decoder's fixed-point arithmetic, so the
//! internal-rate output and (through the identical resampler, see
//! `silk_resampler.rs`) the 48 kHz output are bit-exact with libopus.
//! Lost frames (`rd == None`) get the reference packet loss concealment
//! (LTP/LPC extrapolation with fading gains plus comfort noise).
//!
//! Untrusted input never panics: every table index is bounded by the table
//! the symbol was decoded with, lags are clamped to the buffers, and
//! intermediate overflow (only possible on corrupt streams) wraps. Nothing
//! is allocated per frame.

// The synthesis loops walk several per-sample arrays in lockstep exactly
// as the reference does; indexing reads best.
#![allow(clippy::needless_range_loop)]

use super::range::RangeDecoder;

#[path = "silk_lpc.rs"]
mod lpc;
#[path = "silk_resampler.rs"]
mod resampler;
#[path = "silk_tables.rs"]
mod tables;
#[cfg(test)]
#[path = "silk_tests.rs"]
mod tests;

use lpc::{
    bwexpander, clz32, div32, div32_varq, inverse32_varq, lpc_analysis_filter,
    lpc_inverse_pred_gain, lshift, lshift_sat32, nlsf2a, nlsf_decode, nlsf_unpack, rshift_round,
    sat16, silk_rand, smlawb, smulbb, smultt, smulwb, smulww, sqrt_approx, sum_sqr_shift,
    MAX_LPC_ORDER,
};
use resampler::Resampler;
use tables::*;

/// `MAX_FRAME_LENGTH`: 20 ms at 16 kHz.
const MAX_FRAME_LENGTH: usize = 320;
/// `MAX_SUB_FRAME_LENGTH`: 5 ms at 16 kHz.
const MAX_SUB_FRAME_LENGTH: usize = 80;
/// Longest LTP memory: 20 ms at 16 kHz.
const MAX_LTP_MEM: usize = 320;
const MAX_NB_SUBFR: usize = 4;
const LTP_ORDER: usize = 5;
const MAX_FRAMES_PER_PACKET: usize = 3;
/// Samples per channel of one 20 ms SILK frame at 48 kHz.
const MAX_OUT_48K: usize = 960;

const TYPE_NO_VOICE_ACTIVITY: i32 = 0;
const TYPE_VOICED: i32 = 2;

const CODE_INDEPENDENTLY: i32 = 0;
const CODE_INDEPENDENTLY_NO_LTP_SCALING: i32 = 1;
const CODE_CONDITIONALLY: i32 = 2;

/// `BWE_AFTER_LOSS_Q16`
const BWE_AFTER_LOSS_Q16: i32 = 63570;

// PLC constants (`silk/PLC.h`, `silk/PLC.c`).
const BWE_COEF_Q16: i32 = 64881; // SILK_FIX_CONST(0.99, 16)
const V_PITCH_GAIN_START_MIN_Q14: i32 = 11469;
const V_PITCH_GAIN_START_MAX_Q14: i32 = 15565;
const MAX_PITCH_LAG_MS: i32 = 18;
const RAND_BUF_SIZE: usize = 128;
const RAND_BUF_MASK: i32 = RAND_BUF_SIZE as i32 - 1;
const LOG2_INV_LPC_GAIN_HIGH_THRES: u32 = 3;
const LOG2_INV_LPC_GAIN_LOW_THRES: u32 = 8;
const PITCH_DRIFT_FAC_Q16: i32 = 655;
const HARM_ATT_Q15: [i32; 2] = [32440, 31130];
const PLC_RAND_ATTENUATE_V_Q15: [i32; 2] = [31130, 26214];
const PLC_RAND_ATTENUATE_UV_Q15: [i32; 2] = [32440, 29491];

// CNG constants.
const CNG_BUF_MASK_MAX: i32 = 255;
const CNG_GAIN_SMTH_Q16: i32 = 4634;
const CNG_GAIN_SMTH_THRESHOLD_Q16: i32 = 46396;
const CNG_NLSF_SMTH_Q16: i32 = 16348;

/// Internal SILK bandwidth of an Opus frame (from its TOC; hybrid frames
/// always use `Wide`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SilkBandwidth {
    /// 8 kHz internal rate.
    Narrow,
    /// 12 kHz internal rate.
    Medium,
    /// 16 kHz internal rate.
    Wide,
}

impl SilkBandwidth {
    fn rate_hz(self) -> i32 {
        match self {
            Self::Narrow => 8000,
            Self::Medium => 12000,
            Self::Wide => 16000,
        }
    }
}

/// Invalid call parameters (bitstream errors are never reported: like the
/// reference decoder, a corrupt frame decodes to something bounded).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SilkError {
    /// The frame duration is not 10, 20, 40 or 60 ms.
    InvalidFrameSize,
    /// The output channel count is not 1 or 2.
    InvalidChannels,
    /// `out` is shorter than `frame_ms * 48 * out_channels`.
    OutputTooSmall,
}

impl std::fmt::Display for SilkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::InvalidFrameSize => "invalid SILK frame size",
            Self::InvalidChannels => "invalid SILK output channel count",
            Self::OutputTooSmall => "SILK output buffer too small",
        })
    }
}

impl std::error::Error for SilkError {}

/// `SideInfoIndices`
#[derive(Clone, Copy, Default)]
struct SideInfo {
    gains_indices: [i8; MAX_NB_SUBFR],
    ltp_index: [i8; MAX_NB_SUBFR],
    nlsf_indices: [i8; MAX_LPC_ORDER + 1],
    lag_index: i16,
    contour_index: i8,
    signal_type: i8,
    quant_offset_type: i8,
    nlsf_interp_coef_q2: i8,
    per_index: i8,
    ltp_scale_index: i8,
    seed: i8,
}

/// `silk_decoder_control`: per-frame parameters.
#[derive(Clone, Copy, Default)]
struct DecCtrl {
    pitch_l: [i32; MAX_NB_SUBFR],
    gains_q16: [i32; MAX_NB_SUBFR],
    pred_coef_q12: [[i16; MAX_LPC_ORDER]; 2],
    ltp_coef_q14: [i16; LTP_ORDER * MAX_NB_SUBFR],
    ltp_scale_q14: i32,
}

/// `silk_PLC_struct`
#[derive(Clone, Copy, Default)]
struct PlcState {
    pitch_l_q8: i32,
    ltp_coef_q14: [i16; LTP_ORDER],
    prev_lpc_q12: [i16; MAX_LPC_ORDER],
    last_frame_lost: bool,
    rand_seed: i32,
    rand_scale_q14: i16,
    conc_energy: i32,
    conc_energy_shift: i32,
    prev_ltp_scale_q14: i16,
    prev_gain_q16: [i32; 2],
    fs_khz: i32,
    nb_subfr: usize,
    subfr_length: usize,
}

/// `silk_CNG_struct`
#[derive(Clone, Copy)]
struct CngState {
    exc_buf_q14: [i32; MAX_FRAME_LENGTH],
    smth_nlsf_q15: [i16; MAX_LPC_ORDER],
    synth_state: [i32; MAX_LPC_ORDER],
    smth_gain_q16: i32,
    rand_seed: i32,
    fs_khz: i32,
}

impl Default for CngState {
    fn default() -> Self {
        Self {
            exc_buf_q14: [0; MAX_FRAME_LENGTH],
            smth_nlsf_q15: [0; MAX_LPC_ORDER],
            synth_state: [0; MAX_LPC_ORDER],
            smth_gain_q16: 0,
            rand_seed: 0,
            fs_khz: 0,
        }
    }
}

/// `silk_decoder_state`: one channel (mid or side).
#[derive(Clone)]
struct ChannelState {
    prev_gain_q16: i32,
    exc_q14: [i32; MAX_FRAME_LENGTH],
    s_lpc_q14_buf: [i32; MAX_LPC_ORDER],
    out_buf: [i16; MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH],
    lag_prev: i32,
    last_gain_index: i8,
    fs_khz: i32,
    fs_api_hz: i32,
    nb_subfr: usize,
    frame_length: usize,
    subfr_length: usize,
    ltp_mem_length: usize,
    lpc_order: usize,
    prev_nlsf_q15: [i16; MAX_LPC_ORDER],
    first_frame_after_reset: bool,
    pitch_lag_low_bits_icdf: &'static [u8],
    pitch_contour_icdf: &'static [u8],
    n_frames_decoded: usize,
    n_frames_per_packet: usize,
    ec_prev_signal_type: i32,
    ec_prev_lag_index: i16,
    vad_flags: [bool; MAX_FRAMES_PER_PACKET],
    lbrr_flag: bool,
    lbrr_flags: [bool; MAX_FRAMES_PER_PACKET],
    resampler: Resampler,
    nlsf_cb: &'static NlsfCb,
    indices: SideInfo,
    cng: CngState,
    loss_cnt: i32,
    prev_signal_type: i32,
    plc: PlcState,
}

impl ChannelState {
    fn new() -> Self {
        let mut s = Self {
            prev_gain_q16: 0,
            exc_q14: [0; MAX_FRAME_LENGTH],
            s_lpc_q14_buf: [0; MAX_LPC_ORDER],
            out_buf: [0; MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH],
            lag_prev: 0,
            last_gain_index: 0,
            fs_khz: 0,
            fs_api_hz: 0,
            nb_subfr: 0,
            frame_length: 0,
            subfr_length: 0,
            ltp_mem_length: 0,
            lpc_order: 0,
            prev_nlsf_q15: [0; MAX_LPC_ORDER],
            first_frame_after_reset: false,
            pitch_lag_low_bits_icdf: &UNIFORM4_ICDF,
            pitch_contour_icdf: &PITCH_CONTOUR_NB_ICDF,
            n_frames_decoded: 0,
            n_frames_per_packet: 0,
            ec_prev_signal_type: 0,
            ec_prev_lag_index: 0,
            vad_flags: [false; MAX_FRAMES_PER_PACKET],
            lbrr_flag: false,
            lbrr_flags: [false; MAX_FRAMES_PER_PACKET],
            resampler: Resampler::default(),
            nlsf_cb: &NLSF_CB_NB_MB,
            indices: SideInfo::default(),
            cng: CngState::default(),
            loss_cnt: 0,
            prev_signal_type: 0,
            plc: PlcState::default(),
        };
        s.reset();
        s
    }

    /// `silk_reset_decoder` (equivalently `silk_init_decoder`): clear the
    /// whole state; the next frame reconfigures the sample rate.
    fn reset(&mut self) {
        self.prev_gain_q16 = 65536;
        self.exc_q14 = [0; MAX_FRAME_LENGTH];
        self.s_lpc_q14_buf = [0; MAX_LPC_ORDER];
        self.out_buf = [0; MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH];
        self.lag_prev = 0;
        self.last_gain_index = 0;
        self.fs_khz = 0;
        self.fs_api_hz = 0;
        self.nb_subfr = 0;
        self.frame_length = 0;
        self.subfr_length = 0;
        self.ltp_mem_length = 0;
        self.lpc_order = 0;
        self.prev_nlsf_q15 = [0; MAX_LPC_ORDER];
        self.first_frame_after_reset = true;
        self.pitch_lag_low_bits_icdf = &UNIFORM4_ICDF;
        self.pitch_contour_icdf = &PITCH_CONTOUR_NB_ICDF;
        self.n_frames_decoded = 0;
        self.n_frames_per_packet = 0;
        self.ec_prev_signal_type = 0;
        self.ec_prev_lag_index = 0;
        self.vad_flags = [false; MAX_FRAMES_PER_PACKET];
        self.lbrr_flag = false;
        self.lbrr_flags = [false; MAX_FRAMES_PER_PACKET];
        self.resampler = Resampler::default();
        self.nlsf_cb = &NLSF_CB_NB_MB;
        self.indices = SideInfo::default();
        self.cng = CngState::default();
        self.loss_cnt = 0;
        self.prev_signal_type = 0;
        self.plc = PlcState::default();
        self.cng_reset();
        self.plc_reset();
    }

    /// `silk_decoder_set_fs`
    fn set_fs(&mut self, fs_khz: i32, fs_api_hz: i32) {
        self.subfr_length = 5 * fs_khz as usize;
        let frame_length = self.nb_subfr * self.subfr_length;
        if self.fs_khz != fs_khz || self.fs_api_hz != fs_api_hz {
            self.resampler = Resampler::new_to_48k(fs_khz * 1000);
            self.fs_api_hz = fs_api_hz;
        }
        if self.fs_khz != fs_khz || frame_length != self.frame_length {
            self.pitch_contour_icdf = match (fs_khz == 8, self.nb_subfr == MAX_NB_SUBFR) {
                (true, true) => &PITCH_CONTOUR_NB_ICDF,
                (true, false) => &PITCH_CONTOUR_10_MS_NB_ICDF,
                (false, true) => &PITCH_CONTOUR_ICDF,
                (false, false) => &PITCH_CONTOUR_10_MS_ICDF,
            };
            if self.fs_khz != fs_khz {
                self.ltp_mem_length = 20 * fs_khz as usize;
                if fs_khz == 16 {
                    self.lpc_order = 16;
                    self.nlsf_cb = &NLSF_CB_WB;
                    self.pitch_lag_low_bits_icdf = &UNIFORM8_ICDF;
                } else {
                    self.lpc_order = 10;
                    self.nlsf_cb = &NLSF_CB_NB_MB;
                    self.pitch_lag_low_bits_icdf = if fs_khz == 12 {
                        &UNIFORM6_ICDF
                    } else {
                        &UNIFORM4_ICDF
                    };
                }
                self.first_frame_after_reset = true;
                self.lag_prev = 100;
                self.last_gain_index = 10;
                self.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
                self.out_buf = [0; MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH];
                self.s_lpc_q14_buf = [0; MAX_LPC_ORDER];
            }
            self.fs_khz = fs_khz;
            self.frame_length = frame_length;
        }
    }

    /// Clamp a pitch lag so every LTP buffer access stays in range (a no-op
    /// for lags a valid stream can produce).
    #[inline]
    fn safe_lag(&self, lag: i32) -> usize {
        let max = self
            .ltp_mem_length
            .saturating_sub(self.lpc_order + LTP_ORDER / 2 + 1)
            .max(LTP_ORDER);
        (lag.max(LTP_ORDER as i32) as usize).min(max)
    }

    // -----------------------------------------------------------------------
    // Side information (RFC 6716 sections 4.2.7.3 - 4.2.7.7)
    // -----------------------------------------------------------------------

    /// `silk_decode_indices`
    fn decode_indices(
        &mut self,
        rd: &mut RangeDecoder<'_>,
        frame_index: usize,
        decode_lbrr: bool,
        cond_coding: i32,
    ) {
        let ix = if decode_lbrr || self.vad_flags[frame_index.min(MAX_FRAMES_PER_PACKET - 1)] {
            rd.decode_icdf(&TYPE_OFFSET_VAD_ICDF, 8) as i32 + 2
        } else {
            rd.decode_icdf(&TYPE_OFFSET_NO_VAD_ICDF, 8) as i32
        };
        let signal_type = ix >> 1;
        self.indices.signal_type = signal_type as i8;
        self.indices.quant_offset_type = (ix & 1) as i8;

        // Gains.
        if cond_coding == CODE_CONDITIONALLY {
            self.indices.gains_indices[0] = rd.decode_icdf(&DELTA_GAIN_ICDF, 8) as i8;
        } else {
            let msb = (rd.decode_icdf(&GAIN_ICDF[signal_type as usize], 8) << 3) as i8;
            self.indices.gains_indices[0] =
                msb.wrapping_add(rd.decode_icdf(&UNIFORM8_ICDF, 8) as i8);
        }
        for i in 1..self.nb_subfr {
            self.indices.gains_indices[i] = rd.decode_icdf(&DELTA_GAIN_ICDF, 8) as i8;
        }

        // NLSF indices.
        let cb = self.nlsf_cb;
        let cb1 = rd.decode_icdf(
            &cb.cb1_icdf[(signal_type as usize >> 1) * cb.n_vectors..],
            8,
        );
        self.indices.nlsf_indices[0] = cb1 as i8;
        let mut ec_ix = [0i16; MAX_LPC_ORDER];
        let mut pred_q8 = [0u8; MAX_LPC_ORDER];
        nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, cb1);
        for i in 0..cb.order {
            let mut ix = rd.decode_icdf(&cb.ec_icdf[ec_ix[i] as usize..], 8) as i32;
            if ix == 0 {
                ix -= rd.decode_icdf(&NLSF_EXT_ICDF, 8) as i32;
            } else if ix == 8 {
                ix += rd.decode_icdf(&NLSF_EXT_ICDF, 8) as i32;
            }
            self.indices.nlsf_indices[i + 1] = (ix - 4) as i8;
        }
        self.indices.nlsf_interp_coef_q2 = if self.nb_subfr == MAX_NB_SUBFR {
            rd.decode_icdf(&NLSF_INTERPOLATION_FACTOR_ICDF, 8) as i8
        } else {
            4
        };

        if signal_type == TYPE_VOICED {
            // Pitch lag.
            let mut absolute = true;
            if cond_coding == CODE_CONDITIONALLY && self.ec_prev_signal_type == TYPE_VOICED {
                let delta = rd.decode_icdf(&PITCH_DELTA_ICDF, 8) as i16;
                if delta > 0 {
                    self.indices.lag_index = self.ec_prev_lag_index.wrapping_add(delta - 9);
                    absolute = false;
                }
            }
            if absolute {
                let hi = rd.decode_icdf(&PITCH_LAG_ICDF, 8) as i32 * (self.fs_khz >> 1);
                let lo = rd.decode_icdf(self.pitch_lag_low_bits_icdf, 8) as i32;
                self.indices.lag_index = (hi + lo) as i16;
            }
            self.ec_prev_lag_index = self.indices.lag_index;
            self.indices.contour_index = rd.decode_icdf(self.pitch_contour_icdf, 8) as i8;

            // LTP filters.
            let per = rd.decode_icdf(&LTP_PER_INDEX_ICDF, 8);
            self.indices.per_index = per as i8;
            for k in 0..self.nb_subfr {
                self.indices.ltp_index[k] = rd.decode_icdf(LTP_GAIN_ICDF_PTRS[per.min(2)], 8) as i8;
            }
            self.indices.ltp_scale_index = if cond_coding == CODE_INDEPENDENTLY {
                rd.decode_icdf(&LTP_SCALE_ICDF, 8) as i8
            } else {
                0
            };
        }
        self.ec_prev_signal_type = signal_type;
        self.indices.seed = rd.decode_icdf(&UNIFORM4_ICDF, 8) as i8;
    }

    /// `silk_decode_parameters`
    fn decode_parameters(&mut self, ctrl: &mut DecCtrl, cond_coding: i32) {
        // Gains (silk_gains_dequant).
        let mut prev = i32::from(self.last_gain_index);
        for k in 0..self.nb_subfr {
            let ind = i32::from(self.indices.gains_indices[k]);
            if k == 0 && cond_coding != CODE_CONDITIONALLY {
                prev = ind.max(prev - 16);
            } else {
                let ind_tmp = ind - 4;
                let threshold = 2 * 36 - 64 + prev;
                if ind_tmp > threshold {
                    prev += (ind_tmp << 1) - threshold;
                } else {
                    prev += ind_tmp;
                }
            }
            prev = prev.clamp(0, 63);
            // INV_SCALE_Q16 = 1907825, OFFSET = 2090
            ctrl.gains_q16[k] = lpc::log2lin((smulwb(1_907_825, prev) + 2090).min(3967));
        }
        self.last_gain_index = prev as i8;

        // NLSFs and LPC coefficients.
        let order = self.lpc_order;
        let mut nlsf_q15 = [0i16; MAX_LPC_ORDER];
        nlsf_decode(&mut nlsf_q15, &self.indices.nlsf_indices, self.nlsf_cb);
        nlsf2a(&mut ctrl.pred_coef_q12[1], &nlsf_q15, order);
        if self.first_frame_after_reset {
            self.indices.nlsf_interp_coef_q2 = 4;
        }
        if self.indices.nlsf_interp_coef_q2 < 4 {
            let mut nlsf0_q15 = [0i16; MAX_LPC_ORDER];
            let c = i32::from(self.indices.nlsf_interp_coef_q2);
            for i in 0..order {
                let p = i32::from(self.prev_nlsf_q15[i]);
                nlsf0_q15[i] = (p + ((c * (i32::from(nlsf_q15[i]) - p)) >> 2)) as i16;
            }
            nlsf2a(&mut ctrl.pred_coef_q12[0], &nlsf0_q15, order);
        } else {
            ctrl.pred_coef_q12[0] = ctrl.pred_coef_q12[1];
        }
        self.prev_nlsf_q15[..order].copy_from_slice(&nlsf_q15[..order]);
        if self.loss_cnt != 0 {
            bwexpander(&mut ctrl.pred_coef_q12[0][..order], BWE_AFTER_LOSS_Q16);
            bwexpander(&mut ctrl.pred_coef_q12[1][..order], BWE_AFTER_LOSS_Q16);
        }

        if i32::from(self.indices.signal_type) == TYPE_VOICED {
            ctrl.pitch_l = decode_pitch(
                self.indices.lag_index,
                self.indices.contour_index,
                self.fs_khz,
                self.nb_subfr,
            );
            let cbk = LTP_VQ_PTRS_Q7[(self.indices.per_index.max(0) as usize).min(2)];
            for k in 0..self.nb_subfr {
                let row = cbk[(self.indices.ltp_index[k].max(0) as usize).min(cbk.len() - 1)];
                for i in 0..LTP_ORDER {
                    ctrl.ltp_coef_q14[k * LTP_ORDER + i] = i16::from(row[i]) << 7;
                }
            }
            ctrl.ltp_scale_q14 = i32::from(
                LTP_SCALES_TABLE_Q14[(self.indices.ltp_scale_index.max(0) as usize).min(2)],
            );
        } else {
            ctrl.pitch_l = [0; MAX_NB_SUBFR];
            ctrl.ltp_coef_q14 = [0; LTP_ORDER * MAX_NB_SUBFR];
            self.indices.per_index = 0;
            ctrl.ltp_scale_q14 = 0;
        }
    }

    // -----------------------------------------------------------------------
    // Synthesis (RFC 6716 sections 4.2.7.9)
    // -----------------------------------------------------------------------

    /// `silk_decode_core`: excitation reconstruction, LTP and LPC synthesis.
    fn decode_core(
        &mut self,
        ctrl: &mut DecCtrl,
        xq: &mut [i16],
        pulses: &[i16; MAX_FRAME_LENGTH],
    ) {
        let ltp_mem = self.ltp_mem_length;
        let order = self.lpc_order;
        let subfr = self.subfr_length;
        let mut s_ltp = [0i16; MAX_LTP_MEM];
        let mut s_ltp_q15 = [0i32; MAX_LTP_MEM + MAX_FRAME_LENGTH];
        let mut res_q14 = [0i32; MAX_SUB_FRAME_LENGTH];
        let mut s_lpc_q14 = [0i32; MAX_SUB_FRAME_LENGTH + MAX_LPC_ORDER];

        let signal_type0 = i32::from(self.indices.signal_type);
        let offset_q10 = i32::from(
            QUANTIZATION_OFFSETS_Q10[(signal_type0 >> 1) as usize & 1]
                [self.indices.quant_offset_type as usize & 1],
        );
        let nlsf_interpolation_flag = self.indices.nlsf_interp_coef_q2 < 4;

        // Excitation.
        let mut rand_seed = i32::from(self.indices.seed);
        for i in 0..self.frame_length {
            rand_seed = silk_rand(rand_seed);
            let p = i32::from(pulses[i]);
            let mut e = p << 14;
            if e > 0 {
                e -= 80 << 4;
            } else if e < 0 {
                e += 80 << 4;
            }
            e += offset_q10 << 4;
            if rand_seed < 0 {
                e = -e;
            }
            self.exc_q14[i] = e;
            rand_seed = rand_seed.wrapping_add(p);
        }

        s_lpc_q14[..MAX_LPC_ORDER].copy_from_slice(&self.s_lpc_q14_buf);
        let mut s_ltp_buf_idx = ltp_mem;
        for k in 0..self.nb_subfr {
            let a_q12 = ctrl.pred_coef_q12[k >> 1];
            let mut signal_type = signal_type0;
            let gain_q16 = ctrl.gains_q16[k];
            let gain_q10 = gain_q16 >> 6;
            let mut inv_gain_q31 = inverse32_varq(gain_q16, 47);

            let gain_adj_q16 = if gain_q16 != self.prev_gain_q16 {
                let adj = div32_varq(self.prev_gain_q16, gain_q16, 16);
                for v in s_lpc_q14.iter_mut().take(MAX_LPC_ORDER) {
                    *v = smulww(adj, *v);
                }
                adj
            } else {
                1 << 16
            };
            self.prev_gain_q16 = gain_q16;

            // Avoid an abrupt transition from voiced PLC to unvoiced decoding.
            if self.loss_cnt != 0
                && self.prev_signal_type == TYPE_VOICED
                && signal_type0 != TYPE_VOICED
                && k < MAX_NB_SUBFR / 2
            {
                let b = &mut ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER];
                b.fill(0);
                b[LTP_ORDER / 2] = 4096; // SILK_FIX_CONST(0.25, 14)
                signal_type = TYPE_VOICED;
                ctrl.pitch_l[k] = self.lag_prev;
            }

            let mut pres_from_exc = true;
            if signal_type == TYPE_VOICED {
                let lag = self.safe_lag(ctrl.pitch_l[k]);
                if k == 0 || (k == 2 && nlsf_interpolation_flag) {
                    // Rewhiten the LTP state with the current LPC filter.
                    let start_idx = ltp_mem - lag - order - LTP_ORDER / 2;
                    if k == 2 {
                        self.out_buf[ltp_mem..ltp_mem + 2 * subfr]
                            .copy_from_slice(&xq[..2 * subfr]);
                    }
                    let src = start_idx + k * subfr;
                    lpc_analysis_filter(
                        &mut s_ltp[start_idx..ltp_mem],
                        &self.out_buf[src..src + (ltp_mem - start_idx)],
                        &a_q12,
                        order,
                    );
                    if k == 0 {
                        // LTP downscaling to limit inter-packet dependency.
                        inv_gain_q31 = lshift(smulwb(inv_gain_q31, ctrl.ltp_scale_q14), 2);
                    }
                    for i in 0..lag + LTP_ORDER / 2 {
                        s_ltp_q15[s_ltp_buf_idx - i - 1] =
                            smulwb(inv_gain_q31, i32::from(s_ltp[ltp_mem - i - 1]));
                    }
                } else if gain_adj_q16 != 1 << 16 {
                    for i in 0..lag + LTP_ORDER / 2 {
                        let j = s_ltp_buf_idx - i - 1;
                        s_ltp_q15[j] = smulww(gain_adj_q16, s_ltp_q15[j]);
                    }
                }

                // Long-term prediction.
                let b = &ctrl.ltp_coef_q14[k * LTP_ORDER..(k + 1) * LTP_ORDER];
                for i in 0..subfr {
                    let p = s_ltp_buf_idx - lag + LTP_ORDER / 2;
                    let mut ltp_pred_q13 = 2;
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[p], i32::from(b[0]));
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[p - 1], i32::from(b[1]));
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[p - 2], i32::from(b[2]));
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[p - 3], i32::from(b[3]));
                    ltp_pred_q13 = smlawb(ltp_pred_q13, s_ltp_q15[p - 4], i32::from(b[4]));
                    res_q14[i] = self.exc_q14[k * subfr + i].wrapping_add(lshift(ltp_pred_q13, 1));
                    s_ltp_q15[s_ltp_buf_idx] = lshift(res_q14[i], 1);
                    s_ltp_buf_idx += 1;
                }
                pres_from_exc = false;
            }

            // Short-term prediction.
            let xo = k * subfr;
            for i in 0..subfr {
                let mut lpc_pred_q10 = (order >> 1) as i32;
                for j in 0..order {
                    lpc_pred_q10 = smlawb(
                        lpc_pred_q10,
                        s_lpc_q14[MAX_LPC_ORDER + i - 1 - j],
                        i32::from(a_q12[j]),
                    );
                }
                let pres = if pres_from_exc {
                    self.exc_q14[xo + i]
                } else {
                    res_q14[i]
                };
                let v = pres.saturating_add(lshift_sat32(lpc_pred_q10, 4));
                s_lpc_q14[MAX_LPC_ORDER + i] = v;
                xq[xo + i] = sat16(rshift_round(smulww(v, gain_q10), 8));
            }
            s_lpc_q14.copy_within(subfr..subfr + MAX_LPC_ORDER, 0);
        }
        self.s_lpc_q14_buf
            .copy_from_slice(&s_lpc_q14[..MAX_LPC_ORDER]);
    }

    /// `silk_decode_frame`: one SILK frame into `out` (`frame_length`
    /// samples at the internal rate). `rd == None` conceals a lost frame.
    fn decode_frame(
        &mut self,
        rd: Option<&mut RangeDecoder<'_>>,
        out: &mut [i16],
        cond_coding: i32,
    ) -> usize {
        let l = self.frame_length;
        let mut ctrl = DecCtrl::default();
        let out = &mut out[..l];
        if let Some(rd) = rd {
            let mut pulses = [0i16; MAX_FRAME_LENGTH];
            self.decode_indices(rd, self.n_frames_decoded, false, cond_coding);
            decode_pulses(
                rd,
                &mut pulses,
                i32::from(self.indices.signal_type),
                i32::from(self.indices.quant_offset_type),
                l,
            );
            self.decode_parameters(&mut ctrl, cond_coding);
            self.decode_core(&mut ctrl, out, &pulses);
            self.update_out_buf(out);
            self.plc(&mut ctrl, out, false);
            self.loss_cnt = 0;
            self.prev_signal_type = i32::from(self.indices.signal_type);
            self.first_frame_after_reset = false;
        } else {
            self.plc(&mut ctrl, out, true);
            self.update_out_buf(out);
        }
        self.cng(&ctrl, out);
        self.plc_glue_frames(out);
        self.lag_prev = ctrl.pitch_l[self.nb_subfr.clamp(1, MAX_NB_SUBFR) - 1];
        l
    }

    /// Shift the LTP history and append the new frame.
    fn update_out_buf(&mut self, frame: &[i16]) {
        let l = frame.len();
        let mv = self.ltp_mem_length - l;
        self.out_buf.copy_within(l..l + mv, 0);
        self.out_buf[mv..mv + l].copy_from_slice(frame);
    }

    // -----------------------------------------------------------------------
    // Packet loss concealment (`silk/PLC.c`)
    // -----------------------------------------------------------------------

    /// `silk_PLC_Reset`
    fn plc_reset(&mut self) {
        self.plc.pitch_l_q8 = lshift(self.frame_length as i32, 8 - 1);
        self.plc.prev_gain_q16 = [65536; 2];
        self.plc.subfr_length = 20;
        self.plc.nb_subfr = 2;
    }

    /// `silk_PLC`
    fn plc(&mut self, ctrl: &mut DecCtrl, frame: &mut [i16], lost: bool) {
        if self.fs_khz != self.plc.fs_khz {
            self.plc_reset();
            self.plc.fs_khz = self.fs_khz;
        }
        if lost {
            self.plc_conceal(ctrl, frame);
            self.loss_cnt += 1;
        } else {
            self.plc_update(ctrl);
        }
    }

    /// `silk_PLC_update`
    fn plc_update(&mut self, ctrl: &DecCtrl) {
        let nb = self.nb_subfr;
        self.prev_signal_type = i32::from(self.indices.signal_type);
        let mut ltp_gain_q14: i32 = 0;
        if i32::from(self.indices.signal_type) == TYPE_VOICED {
            let mut j = 0usize;
            while ((j * self.subfr_length) as i32) < ctrl.pitch_l[nb - 1] {
                if j == nb {
                    break;
                }
                let base = (nb - 1 - j) * LTP_ORDER;
                let temp: i32 = ctrl.ltp_coef_q14[base..base + LTP_ORDER]
                    .iter()
                    .map(|&c| i32::from(c))
                    .sum();
                if temp > ltp_gain_q14 {
                    ltp_gain_q14 = temp;
                    self.plc
                        .ltp_coef_q14
                        .copy_from_slice(&ctrl.ltp_coef_q14[base..base + LTP_ORDER]);
                    self.plc.pitch_l_q8 = lshift(ctrl.pitch_l[nb - 1 - j], 8);
                }
                j += 1;
            }
            self.plc.ltp_coef_q14 = [0; LTP_ORDER];
            self.plc.ltp_coef_q14[LTP_ORDER / 2] = ltp_gain_q14 as i16;
            if ltp_gain_q14 < V_PITCH_GAIN_START_MIN_Q14 {
                let scale_q10 = div32(V_PITCH_GAIN_START_MIN_Q14 << 10, ltp_gain_q14.max(1));
                for c in self.plc.ltp_coef_q14.iter_mut() {
                    *c = (smulbb(i32::from(*c), scale_q10) >> 10) as i16;
                }
            } else if ltp_gain_q14 > V_PITCH_GAIN_START_MAX_Q14 {
                let scale_q14 = div32(V_PITCH_GAIN_START_MAX_Q14 << 14, ltp_gain_q14.max(1));
                for c in self.plc.ltp_coef_q14.iter_mut() {
                    *c = (smulbb(i32::from(*c), scale_q14) >> 14) as i16;
                }
            }
        } else {
            self.plc.pitch_l_q8 = lshift(smulbb(self.fs_khz, 18), 8);
            self.plc.ltp_coef_q14 = [0; LTP_ORDER];
        }
        self.plc.prev_lpc_q12[..self.lpc_order]
            .copy_from_slice(&ctrl.pred_coef_q12[1][..self.lpc_order]);
        self.plc.prev_ltp_scale_q14 = ctrl.ltp_scale_q14 as i16;
        self.plc.prev_gain_q16 = [ctrl.gains_q16[nb - 2], ctrl.gains_q16[nb - 1]];
        self.plc.subfr_length = self.subfr_length;
        self.plc.nb_subfr = nb;
    }

    /// `silk_PLC_conceal`: extrapolate a lost frame from the last good one.
    fn plc_conceal(&mut self, ctrl: &mut DecCtrl, frame: &mut [i16]) {
        let ltp_mem = self.ltp_mem_length;
        let order = self.lpc_order;
        let subfr = self.subfr_length;
        let nb = self.nb_subfr;
        let mut s_ltp = [0i16; MAX_LTP_MEM];
        let mut s_ltp_q14 = [0i32; MAX_LTP_MEM + MAX_FRAME_LENGTH];

        let prev_gain_q10 = [
            self.plc.prev_gain_q16[0] >> 6,
            self.plc.prev_gain_q16[1] >> 6,
        ];
        if self.first_frame_after_reset {
            self.plc.prev_lpc_q12 = [0; MAX_LPC_ORDER];
        }

        // silk_PLC_energy: pick the quieter of the last two subframes as the
        // noise source.
        let mut exc_buf = [0i16; 2 * MAX_SUB_FRAME_LENGTH];
        for k in 0..2 {
            for i in 0..subfr {
                let src = (i + (k + nb - 2) * subfr).min(MAX_FRAME_LENGTH - 1);
                exc_buf[k * subfr + i] = sat16(smulww(self.exc_q14[src], prev_gain_q10[k]) >> 8);
            }
        }
        let (energy1, shift1) = sum_sqr_shift(&exc_buf[..subfr]);
        let (energy2, shift2) = sum_sqr_shift(&exc_buf[subfr..2 * subfr]);
        let rand_off = if (energy1 >> shift2.min(31)) < (energy2 >> shift1.min(31)) {
            ((self.plc.nb_subfr as i32 - 1) * self.plc.subfr_length as i32 - RAND_BUF_SIZE as i32)
                .max(0) as usize
        } else {
            (self.plc.nb_subfr as i32 * self.plc.subfr_length as i32 - RAND_BUF_SIZE as i32).max(0)
                as usize
        }
        .min(MAX_FRAME_LENGTH - RAND_BUF_SIZE);

        let mut rand_scale_q14 = self.plc.rand_scale_q14;
        let att = (self.loss_cnt.clamp(0, 1)) as usize;
        let harm_gain_q15 = HARM_ATT_Q15[att];
        let mut rand_gain_q15 = if self.prev_signal_type == TYPE_VOICED {
            PLC_RAND_ATTENUATE_V_Q15[att]
        } else {
            PLC_RAND_ATTENUATE_UV_Q15[att]
        };

        bwexpander(&mut self.plc.prev_lpc_q12[..order], BWE_COEF_Q16);
        let a_q12 = self.plc.prev_lpc_q12;

        if self.loss_cnt == 0 {
            rand_scale_q14 = 1 << 14;
            if self.prev_signal_type == TYPE_VOICED {
                for &b in &self.plc.ltp_coef_q14 {
                    rand_scale_q14 = rand_scale_q14.wrapping_sub(b);
                }
                rand_scale_q14 = rand_scale_q14.max(3277);
                rand_scale_q14 = (smulbb(
                    i32::from(rand_scale_q14),
                    i32::from(self.plc.prev_ltp_scale_q14),
                ) >> 14) as i16;
            } else {
                let inv_gain_q30 = lpc_inverse_pred_gain(&self.plc.prev_lpc_q12[..order]);
                let mut down = ((1i32 << 30) >> LOG2_INV_LPC_GAIN_HIGH_THRES).min(inv_gain_q30);
                down = ((1i32 << 30) >> LOG2_INV_LPC_GAIN_LOW_THRES).max(down);
                down = lshift(down, LOG2_INV_LPC_GAIN_HIGH_THRES);
                rand_gain_q15 = smulwb(down, rand_gain_q15) >> 14;
            }
        }

        let mut rand_seed = self.plc.rand_seed;
        let mut lag = self.safe_lag(rshift_round(self.plc.pitch_l_q8, 8));
        let mut s_ltp_buf_idx = ltp_mem;

        // Rewhiten the LTP state.
        let idx = ltp_mem - lag - order - LTP_ORDER / 2;
        lpc_analysis_filter(
            &mut s_ltp[idx..ltp_mem],
            &self.out_buf[idx..ltp_mem],
            &a_q12,
            order,
        );
        let inv_gain_q30 = inverse32_varq(self.plc.prev_gain_q16[1], 46).min(i32::MAX >> 1);
        for i in idx + order..ltp_mem {
            s_ltp_q14[i] = smulwb(inv_gain_q30, i32::from(s_ltp[i]));
        }

        // LTP synthesis.
        for _ in 0..nb {
            let b = self.plc.ltp_coef_q14;
            for _ in 0..subfr {
                let p = s_ltp_buf_idx - lag + LTP_ORDER / 2;
                let mut ltp_pred_q12 = 2;
                ltp_pred_q12 = smlawb(ltp_pred_q12, s_ltp_q14[p], i32::from(b[0]));
                ltp_pred_q12 = smlawb(ltp_pred_q12, s_ltp_q14[p - 1], i32::from(b[1]));
                ltp_pred_q12 = smlawb(ltp_pred_q12, s_ltp_q14[p - 2], i32::from(b[2]));
                ltp_pred_q12 = smlawb(ltp_pred_q12, s_ltp_q14[p - 3], i32::from(b[3]));
                ltp_pred_q12 = smlawb(ltp_pred_q12, s_ltp_q14[p - 4], i32::from(b[4]));
                rand_seed = silk_rand(rand_seed);
                let ridx = ((rand_seed >> 25) & RAND_BUF_MASK) as usize;
                s_ltp_q14[s_ltp_buf_idx] = lshift(
                    smlawb(
                        ltp_pred_q12,
                        self.exc_q14[rand_off + ridx],
                        i32::from(rand_scale_q14),
                    ),
                    2,
                );
                s_ltp_buf_idx += 1;
            }
            for c in self.plc.ltp_coef_q14.iter_mut() {
                *c = (smulbb(harm_gain_q15, i32::from(*c)) >> 15) as i16;
            }
            rand_scale_q14 = (smulbb(i32::from(rand_scale_q14), rand_gain_q15) >> 15) as i16;
            self.plc.pitch_l_q8 = smlawb(
                self.plc.pitch_l_q8,
                self.plc.pitch_l_q8,
                PITCH_DRIFT_FAC_Q16,
            );
            self.plc.pitch_l_q8 = self
                .plc
                .pitch_l_q8
                .min(lshift(smulbb(MAX_PITCH_LAG_MS, self.fs_khz), 8));
            lag = self.safe_lag(rshift_round(self.plc.pitch_l_q8, 8));
        }

        // LPC synthesis.
        let base = ltp_mem - MAX_LPC_ORDER;
        s_ltp_q14[base..ltp_mem].copy_from_slice(&self.s_lpc_q14_buf);
        for i in 0..self.frame_length {
            let mut lpc_pred_q10 = (order >> 1) as i32;
            for j in 0..order {
                lpc_pred_q10 = smlawb(
                    lpc_pred_q10,
                    s_ltp_q14[base + MAX_LPC_ORDER + i - j - 1],
                    i32::from(a_q12[j]),
                );
            }
            let v =
                s_ltp_q14[base + MAX_LPC_ORDER + i].saturating_add(lshift_sat32(lpc_pred_q10, 4));
            s_ltp_q14[base + MAX_LPC_ORDER + i] = v;
            frame[i] = sat16(rshift_round(smulww(v, prev_gain_q10[1]), 8));
        }
        let fl = self.frame_length;
        self.s_lpc_q14_buf
            .copy_from_slice(&s_ltp_q14[base + fl..base + fl + MAX_LPC_ORDER]);

        self.plc.rand_seed = rand_seed;
        self.plc.rand_scale_q14 = rand_scale_q14;
        ctrl.pitch_l = [lag as i32; MAX_NB_SUBFR];
    }

    /// `silk_PLC_glue_frames`: fade from a concealed frame into the next
    /// good one when the good one is louder.
    fn plc_glue_frames(&mut self, frame: &mut [i16]) {
        if self.loss_cnt != 0 {
            let (e, s) = sum_sqr_shift(frame);
            self.plc.conc_energy = e;
            self.plc.conc_energy_shift = s;
            self.plc.last_frame_lost = true;
        } else {
            if self.plc.last_frame_lost {
                let (mut energy, energy_shift) = sum_sqr_shift(frame);
                let conc_shift = self.plc.conc_energy_shift;
                if energy_shift > conc_shift {
                    self.plc.conc_energy >>= (energy_shift - conc_shift).min(31);
                } else if energy_shift < conc_shift {
                    energy >>= (conc_shift - energy_shift).min(31);
                }
                if energy > self.plc.conc_energy {
                    let lz = clz32(self.plc.conc_energy) - 1;
                    self.plc.conc_energy = lshift(self.plc.conc_energy, lz.clamp(0, 31) as u32);
                    energy >>= (24 - lz).clamp(0, 31);
                    let frac_q24 = div32(self.plc.conc_energy, energy.max(1));
                    let mut gain_q16 = lshift(sqrt_approx(frac_q24), 4);
                    let mut slope_q16 = div32((1 << 16) - gain_q16, frame.len() as i32);
                    slope_q16 = lshift(slope_q16, 2);
                    for s in frame.iter_mut() {
                        *s = smulwb(gain_q16, i32::from(*s)) as i16;
                        gain_q16 = gain_q16.wrapping_add(slope_q16);
                        if gain_q16 > 1 << 16 {
                            break;
                        }
                    }
                }
            }
            self.plc.last_frame_lost = false;
        }
    }

    // -----------------------------------------------------------------------
    // Comfort noise (`silk/CNG.c`)
    // -----------------------------------------------------------------------

    /// `silk_CNG_Reset`
    fn cng_reset(&mut self) {
        let step = div32(i32::from(i16::MAX), self.lpc_order as i32 + 1);
        let mut acc = 0i32;
        for i in 0..self.lpc_order {
            acc += step;
            self.cng.smth_nlsf_q15[i] = acc as i16;
        }
        self.cng.smth_gain_q16 = 0;
        self.cng.rand_seed = 3_176_576;
    }

    /// `silk_CNG`: track the background during inactive frames and add
    /// comfort noise to concealed ones.
    fn cng(&mut self, ctrl: &DecCtrl, frame: &mut [i16]) {
        if self.fs_khz != self.cng.fs_khz {
            self.cng_reset();
            self.cng.fs_khz = self.fs_khz;
        }
        let order = self.lpc_order;
        if self.loss_cnt == 0 && self.prev_signal_type == TYPE_NO_VOICE_ACTIVITY {
            for i in 0..order {
                let d = i32::from(self.prev_nlsf_q15[i]) - i32::from(self.cng.smth_nlsf_q15[i]);
                self.cng.smth_nlsf_q15[i] =
                    self.cng.smth_nlsf_q15[i].wrapping_add(smulwb(d, CNG_NLSF_SMTH_Q16) as i16);
            }
            let mut max_gain_q16 = 0;
            let mut subfr = 0;
            for i in 0..self.nb_subfr {
                if ctrl.gains_q16[i] > max_gain_q16 {
                    max_gain_q16 = ctrl.gains_q16[i];
                    subfr = i;
                }
            }
            let sl = self.subfr_length;
            let n_move = (self.nb_subfr - 1) * sl;
            self.cng.exc_buf_q14.copy_within(0..n_move, sl);
            self.cng.exc_buf_q14[..sl].copy_from_slice(&self.exc_q14[subfr * sl..(subfr + 1) * sl]);
            for i in 0..self.nb_subfr {
                self.cng.smth_gain_q16 = self.cng.smth_gain_q16.wrapping_add(smulwb(
                    ctrl.gains_q16[i].wrapping_sub(self.cng.smth_gain_q16),
                    CNG_GAIN_SMTH_Q16,
                ));
                if smulww(self.cng.smth_gain_q16, CNG_GAIN_SMTH_THRESHOLD_Q16) > ctrl.gains_q16[i] {
                    self.cng.smth_gain_q16 = ctrl.gains_q16[i];
                }
            }
        }

        if self.loss_cnt != 0 {
            let length = frame.len();
            let mut sig = [0i32; MAX_FRAME_LENGTH + MAX_LPC_ORDER];
            let mut gain_q16 = smulww(
                i32::from(self.plc.rand_scale_q14),
                self.plc.prev_gain_q16[1],
            );
            let smth = self.cng.smth_gain_q16;
            if gain_q16 >= (1 << 21) || smth > (1 << 23) {
                gain_q16 = smultt(gain_q16, gain_q16);
                gain_q16 = smultt(smth, smth).wrapping_sub(lshift(gain_q16, 5));
                gain_q16 = lshift(sqrt_approx(gain_q16), 16);
            } else {
                gain_q16 = smulww(gain_q16, gain_q16);
                gain_q16 = smulww(smth, smth).wrapping_sub(lshift(gain_q16, 5));
                gain_q16 = lshift(sqrt_approx(gain_q16), 8);
            }
            let gain_q10 = gain_q16 >> 6;

            // silk_CNG_exc
            let mut exc_mask = CNG_BUF_MASK_MAX;
            while exc_mask > length as i32 {
                exc_mask >>= 1;
            }
            let mut seed = self.cng.rand_seed;
            for i in 0..length {
                seed = silk_rand(seed);
                let idx = ((seed >> 24) & exc_mask) as usize;
                sig[MAX_LPC_ORDER + i] = self.cng.exc_buf_q14[idx];
            }
            self.cng.rand_seed = seed;

            let mut a_q12 = [0i16; MAX_LPC_ORDER];
            nlsf2a(&mut a_q12, &self.cng.smth_nlsf_q15, order);
            sig[..MAX_LPC_ORDER].copy_from_slice(&self.cng.synth_state);
            for i in 0..length {
                let mut lpc_pred_q10 = (order >> 1) as i32;
                for j in 0..order {
                    lpc_pred_q10 = smlawb(
                        lpc_pred_q10,
                        sig[MAX_LPC_ORDER + i - 1 - j],
                        i32::from(a_q12[j]),
                    );
                }
                let v = sig[MAX_LPC_ORDER + i].saturating_add(lshift_sat32(lpc_pred_q10, 4));
                sig[MAX_LPC_ORDER + i] = v;
                let noise = sat16(rshift_round(smulww(v, gain_q10), 8));
                frame[i] = sat16(i32::from(frame[i]) + i32::from(noise));
            }
            self.cng
                .synth_state
                .copy_from_slice(&sig[length..length + MAX_LPC_ORDER]);
        } else {
            self.cng.synth_state[..order].fill(0);
        }
    }
}

/// `silk_decode_pitch`: per-subframe pitch lags from the lag index and
/// contour codebook entry.
fn decode_pitch(
    lag_index: i16,
    contour_index: i8,
    fs_khz: i32,
    nb_subfr: usize,
) -> [i32; MAX_NB_SUBFR] {
    let min_lag = 2 * fs_khz;
    let max_lag = 18 * fs_khz;
    let lag = min_lag + i32::from(lag_index);
    let ci = contour_index.max(0) as usize;
    let mut out = [0i32; MAX_NB_SUBFR];
    for k in 0..nb_subfr.min(MAX_NB_SUBFR) {
        let off = if fs_khz == 8 {
            if nb_subfr == MAX_NB_SUBFR {
                CB_LAGS_STAGE2[k].get(ci)
            } else {
                CB_LAGS_STAGE2_10_MS.get(k).and_then(|r| r.get(ci))
            }
        } else if nb_subfr == MAX_NB_SUBFR {
            CB_LAGS_STAGE3[k].get(ci)
        } else {
            CB_LAGS_STAGE3_10_MS.get(k).and_then(|r| r.get(ci))
        };
        let off = i32::from(off.copied().unwrap_or(0));
        out[k] = lpc::limit(lag + off, min_lag, max_lag);
    }
    out
}

/// `silk_shell_decoder` helper: split `p` pulses between two halves.
#[inline]
fn decode_split(rd: &mut RangeDecoder<'_>, p: i16, table: &[u8]) -> (i16, i16) {
    if p > 0 {
        let off = usize::from(SHELL_CODE_TABLE_OFFSETS[(p as usize).min(16)]);
        let c1 = rd.decode_icdf(&table[off..], 8) as i16;
        (c1, p - c1)
    } else {
        (0, 0)
    }
}

/// `silk_shell_decoder`: 16 pulse magnitudes summing to `pulses4`.
fn shell_decoder(out: &mut [i16], rd: &mut RangeDecoder<'_>, pulses4: i16) {
    let mut p3 = [0i16; 2];
    let mut p2 = [0i16; 4];
    let mut p1 = [0i16; 8];
    (p3[0], p3[1]) = decode_split(rd, pulses4, &SHELL_CODE_TABLE3);
    (p2[0], p2[1]) = decode_split(rd, p3[0], &SHELL_CODE_TABLE2);
    (p1[0], p1[1]) = decode_split(rd, p2[0], &SHELL_CODE_TABLE1);
    (out[0], out[1]) = decode_split(rd, p1[0], &SHELL_CODE_TABLE0);
    (out[2], out[3]) = decode_split(rd, p1[1], &SHELL_CODE_TABLE0);
    (p1[2], p1[3]) = decode_split(rd, p2[1], &SHELL_CODE_TABLE1);
    (out[4], out[5]) = decode_split(rd, p1[2], &SHELL_CODE_TABLE0);
    (out[6], out[7]) = decode_split(rd, p1[3], &SHELL_CODE_TABLE0);
    (p2[2], p2[3]) = decode_split(rd, p3[1], &SHELL_CODE_TABLE2);
    (p1[4], p1[5]) = decode_split(rd, p2[2], &SHELL_CODE_TABLE1);
    (out[8], out[9]) = decode_split(rd, p1[4], &SHELL_CODE_TABLE0);
    (out[10], out[11]) = decode_split(rd, p1[5], &SHELL_CODE_TABLE0);
    (p1[6], p1[7]) = decode_split(rd, p2[3], &SHELL_CODE_TABLE1);
    (out[12], out[13]) = decode_split(rd, p1[6], &SHELL_CODE_TABLE0);
    (out[14], out[15]) = decode_split(rd, p1[7], &SHELL_CODE_TABLE0);
}

/// `silk_decode_pulses`: the excitation's quantised pulses (RFC 6716
/// sections 4.2.7.8.1 - 4.2.7.8.5).
fn decode_pulses(
    rd: &mut RangeDecoder<'_>,
    pulses: &mut [i16; MAX_FRAME_LENGTH],
    signal_type: i32,
    quant_offset_type: i32,
    frame_length: usize,
) {
    const MAX_SHELL_BLOCKS: usize = MAX_FRAME_LENGTH / 16;
    let mut sum_pulses = [0i32; MAX_SHELL_BLOCKS];
    let mut n_lshifts = [0i32; MAX_SHELL_BLOCKS];

    let rate_level = rd.decode_icdf(&RATE_LEVELS_ICDF[(signal_type >> 1) as usize & 1], 8);
    let iter = frame_length.div_ceil(16).min(MAX_SHELL_BLOCKS);

    for i in 0..iter {
        n_lshifts[i] = 0;
        sum_pulses[i] = rd.decode_icdf(&PULSES_PER_BLOCK_ICDF[rate_level.min(9)], 8) as i32;
        while sum_pulses[i] == 17 {
            n_lshifts[i] += 1;
            // After 10 LSBs the table is shifted so 17 can no longer occur.
            let shift = usize::from(n_lshifts[i] == 10);
            sum_pulses[i] = rd.decode_icdf(&PULSES_PER_BLOCK_ICDF[9][shift..], 8) as i32;
        }
    }

    for i in 0..iter {
        let blk = &mut pulses[i * 16..(i + 1) * 16];
        if sum_pulses[i] > 0 {
            shell_decoder(blk, rd, sum_pulses[i] as i16);
        } else {
            blk.fill(0);
        }
    }

    for i in 0..iter {
        let nls = n_lshifts[i];
        if nls > 0 {
            for q in pulses[i * 16..(i + 1) * 16].iter_mut() {
                let mut abs_q = i32::from(*q);
                for _ in 0..nls {
                    abs_q = (abs_q << 1) + rd.decode_icdf(&LSB_ICDF, 8) as i32;
                }
                *q = abs_q as i16;
            }
            sum_pulses[i] |= nls << 5;
        }
    }

    // silk_decode_signs
    let base = 7 * (quant_offset_type + (signal_type << 1)).clamp(0, 5) as usize;
    let blocks = ((frame_length + 8) >> 4).min(MAX_SHELL_BLOCKS);
    for i in 0..blocks {
        let p = sum_pulses[i];
        if p > 0 {
            let icdf = [SIGN_ICDF[base + (p & 0x1f).min(6) as usize], 0];
            for q in pulses[i * 16..(i + 1) * 16].iter_mut() {
                if *q > 0 {
                    let s = (rd.decode_icdf(&icdf, 8) as i16) * 2 - 1;
                    *q *= s;
                }
            }
        }
    }
}

/// `silk_stereo_decode_pred`: mid/side prediction weights, Q13.
fn stereo_decode_pred(rd: &mut RangeDecoder<'_>) -> [i32; 2] {
    let n = rd.decode_icdf(&STEREO_PRED_JOINT_ICDF, 8) as i32;
    let mut ix = [[0i32; 3]; 2];
    ix[0][2] = n / 5;
    ix[1][2] = n - 5 * ix[0][2];
    for row in ix.iter_mut() {
        row[0] = rd.decode_icdf(&UNIFORM3_ICDF, 8) as i32;
        row[1] = rd.decode_icdf(&UNIFORM5_ICDF, 8) as i32;
    }
    let mut pred = [0i32; 2];
    for n in 0..2 {
        let i0 = ((ix[n][0] + 3 * ix[n][2]) as usize).min(14);
        let low_q13 = i32::from(STEREO_PRED_QUANT_Q13[i0]);
        // SILK_FIX_CONST(0.5 / STEREO_QUANT_SUB_STEPS, 16)
        let step_q13 = smulwb(i32::from(STEREO_PRED_QUANT_Q13[i0 + 1]) - low_q13, 6554);
        pred[n] = lpc::smlabb(low_q13, step_q13, 2 * ix[n][1] + 1);
    }
    pred[0] -= pred[1];
    pred
}

/// `stereo_dec_state`
#[derive(Clone, Copy, Default)]
struct StereoState {
    pred_prev_q13: [i16; 2],
    s_mid: [i16; 2],
    s_side: [i16; 2],
}

/// `silk_stereo_MS_to_LR`: `x1`/`x2` hold mid/side from index 2 (with two
/// history samples in front) and come back as left/right from index 1.
fn stereo_ms_to_lr(
    state: &mut StereoState,
    x1: &mut [i16],
    x2: &mut [i16],
    pred_q13: [i32; 2],
    fs_khz: i32,
    frame_length: usize,
) {
    x1[..2].copy_from_slice(&state.s_mid);
    x2[..2].copy_from_slice(&state.s_side);
    state
        .s_mid
        .copy_from_slice(&x1[frame_length..frame_length + 2]);
    state
        .s_side
        .copy_from_slice(&x2[frame_length..frame_length + 2]);

    let mut pred0_q13 = i32::from(state.pred_prev_q13[0]);
    let mut pred1_q13 = i32::from(state.pred_prev_q13[1]);
    let interp_len = (8 * fs_khz as usize).min(frame_length);
    let denom_q16 = div32(1 << 16, 8 * fs_khz);
    let delta0_q13 = rshift_round(
        smulbb(pred_q13[0] - i32::from(state.pred_prev_q13[0]), denom_q16),
        16,
    );
    let delta1_q13 = rshift_round(
        smulbb(pred_q13[1] - i32::from(state.pred_prev_q13[1]), denom_q16),
        16,
    );
    for n in 0..frame_length {
        if n < interp_len {
            pred0_q13 += delta0_q13;
            pred1_q13 += delta1_q13;
        } else if n == interp_len {
            pred0_q13 = pred_q13[0];
            pred1_q13 = pred_q13[1];
        }
        let mut sum = lshift(
            (i32::from(x1[n]) + i32::from(x1[n + 2])).wrapping_add(i32::from(x1[n + 1]) << 1),
            9,
        );
        sum = smlawb(i32::from(x2[n + 1]) << 8, sum, pred0_q13);
        sum = smlawb(sum, i32::from(x1[n + 1]) << 11, pred1_q13);
        x2[n + 1] = sat16(rshift_round(sum, 8));
    }
    state.pred_prev_q13 = [pred_q13[0] as i16, pred_q13[1] as i16];

    for n in 0..frame_length {
        let m = i32::from(x1[n + 1]);
        let s = i32::from(x2[n + 1]);
        x1[n + 1] = sat16(m + s);
        x2[n + 1] = sat16(m - s);
    }
}

/// The SILK layer of an Opus decoder (`silk_decoder` + `silk_Decode`).
pub(crate) struct SilkDecoder {
    ch: [ChannelState; 2],
    stereo: StereoState,
    n_channels_api: usize,
    n_channels_internal: usize,
    prev_decode_only_middle: bool,
    /// Internal rate and channel count of the last good packet; lost
    /// frames are concealed with these, as libopus does.
    last_fs_hz: i32,
    last_internal_channels: usize,
    /// Internal-rate output of the current SILK frame per channel, with
    /// two samples of history in front.
    tmp: [[i16; MAX_FRAME_LENGTH + 2]; 2],
    resample_out: [i16; MAX_OUT_48K],
}

impl Default for SilkDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for SilkDecoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SilkDecoder")
            .field("fs_khz", &self.ch[0].fs_khz)
            .field("n_channels_internal", &self.n_channels_internal)
            .finish()
    }
}

impl SilkDecoder {
    pub fn new() -> Self {
        Self {
            ch: [ChannelState::new(), ChannelState::new()],
            stereo: StereoState::default(),
            n_channels_api: 0,
            n_channels_internal: 0,
            prev_decode_only_middle: false,
            last_fs_hz: 0,
            last_internal_channels: 1,
            tmp: [[0; MAX_FRAME_LENGTH + 2]; 2],
            resample_out: [0; MAX_OUT_48K],
        }
    }

    /// `silk_ResetDecoder`: clear the decoding state (e.g. after CELT-only
    /// frames). The channel configuration of the last packet is kept.
    pub fn reset(&mut self) {
        for c in &mut self.ch {
            c.reset();
        }
        self.stereo = StereoState::default();
        self.prev_decode_only_middle = false;
    }

    /// One Opus frame's SILK layer (10/20/40/60 ms). `packet_stereo` is
    /// the TOC stereo flag; `out_channels` 1 or 2. Writes
    /// `frame_ms * 48` samples per channel at 48 kHz, interleaved, into
    /// `out`. `rd == None` means a lost frame (PLC); the bandwidth and
    /// channel layout of the last good packet are used then. To match
    /// libopus, conceal in pieces of the last packet's duration (as
    /// `opus_decode(NULL)` does): a 10 ms piece conceals differently from
    /// half of a 20 ms one.
    pub fn decode(
        &mut self,
        mut rd: Option<&mut RangeDecoder<'_>>,
        bw: SilkBandwidth,
        frame_ms: u32,
        packet_stereo: bool,
        out_channels: usize,
        out: &mut [f32],
    ) -> Result<(), SilkError> {
        if !matches!(frame_ms, 10 | 20 | 40 | 60) {
            return Err(SilkError::InvalidFrameSize);
        }
        if !(1..=2).contains(&out_channels) {
            return Err(SilkError::InvalidChannels);
        }
        let total = frame_ms as usize * 48;
        let out = out
            .get_mut(..total * out_channels)
            .ok_or(SilkError::OutputTooSmall)?;
        let lost = rd.is_none();
        let (fs_hz, n_internal) = if lost {
            if self.last_fs_hz == 0 {
                // Nothing to conceal from yet.
                out.fill(0.0);
                return Ok(());
            }
            (self.last_fs_hz, self.last_internal_channels)
        } else {
            let c = if packet_stereo { 2 } else { 1 };
            self.last_fs_hz = bw.rate_hz();
            self.last_internal_channels = c;
            (bw.rate_hz(), c)
        };

        let mut done = 0;
        let mut first = true;
        while done < total {
            let n = self.decode_one(
                rd.as_deref_mut(),
                first,
                fs_hz,
                n_internal,
                frame_ms,
                out_channels,
                &mut out[done * out_channels..],
            );
            if n == 0 {
                out[done * out_channels..].fill(0.0);
                break;
            }
            done += n;
            first = false;
        }
        Ok(())
    }

    /// `silk_Decode`: one 10 or 20 ms SILK frame (per channel); returns the
    /// number of 48 kHz samples per channel written to `out`.
    #[allow(clippy::too_many_arguments)]
    fn decode_one(
        &mut self,
        mut rd: Option<&mut RangeDecoder<'_>>,
        new_packet: bool,
        internal_fs_hz: i32,
        n_internal: usize,
        payload_ms: u32,
        n_api: usize,
        out: &mut [f32],
    ) -> usize {
        let lost = rd.is_none();
        if new_packet {
            for c in self.ch.iter_mut().take(n_internal) {
                c.n_frames_decoded = 0;
            }
        }
        // Mono -> stereo transition: start the side channel from scratch.
        if n_internal > self.n_channels_internal {
            self.ch[1].reset();
        }
        let stereo_to_mono = n_internal == 1
            && self.n_channels_internal == 2
            && internal_fs_hz == 1000 * self.ch[0].fs_khz;

        if self.ch[0].n_frames_decoded == 0 {
            let (frames, nb_subfr) = match payload_ms {
                10 => (1, 2),
                20 => (1, 4),
                40 => (2, 4),
                _ => (3, 4),
            };
            let fs_khz = (internal_fs_hz >> 10) + 1;
            for c in self.ch.iter_mut().take(n_internal) {
                c.n_frames_per_packet = frames;
                c.nb_subfr = nb_subfr;
                c.set_fs(fs_khz, 48_000);
            }
        }

        if n_api == 2
            && n_internal == 2
            && (self.n_channels_api == 1 || self.n_channels_internal == 1)
        {
            self.stereo.pred_prev_q13 = [0; 2];
            self.stereo.s_side = [0; 2];
            self.ch[1].resampler = self.ch[0].resampler;
        }
        self.n_channels_api = n_api;
        self.n_channels_internal = n_internal;

        let mut ms_pred_q13 = [0i32; 2];
        let mut decode_only_middle = false;
        let frame_idx = self.ch[0].n_frames_decoded.min(MAX_FRAMES_PER_PACKET - 1);

        if let Some(rd) = rd.as_deref_mut() {
            if self.ch[0].n_frames_decoded == 0 {
                // VAD and LBRR flags of the whole packet.
                for c in self.ch.iter_mut().take(n_internal) {
                    for i in 0..c.n_frames_per_packet {
                        c.vad_flags[i] = rd.decode_bit_logp(1);
                    }
                    c.lbrr_flag = rd.decode_bit_logp(1);
                }
                for c in self.ch.iter_mut().take(n_internal) {
                    c.lbrr_flags = [false; MAX_FRAMES_PER_PACKET];
                    if c.lbrr_flag {
                        if c.n_frames_per_packet == 1 {
                            c.lbrr_flags[0] = true;
                        } else {
                            let sym = rd
                                .decode_icdf(LBRR_FLAGS_ICDF_PTR[c.n_frames_per_packet - 2], 8)
                                + 1;
                            for i in 0..c.n_frames_per_packet {
                                c.lbrr_flags[i] = (sym >> i) & 1 != 0;
                            }
                        }
                    }
                }
                // Regular decoding: parse and drop the LBRR (FEC) frames.
                for i in 0..self.ch[0].n_frames_per_packet {
                    for n in 0..n_internal {
                        if self.ch[n].lbrr_flags[i] {
                            if n_internal == 2 && n == 0 {
                                ms_pred_q13 = stereo_decode_pred(rd);
                                if !self.ch[1].lbrr_flags[i] {
                                    decode_only_middle =
                                        rd.decode_icdf(&STEREO_ONLY_CODE_MID_ICDF, 8) != 0;
                                }
                            }
                            let c = &mut self.ch[n];
                            let cond = if i > 0 && c.lbrr_flags[i - 1] {
                                CODE_CONDITIONALLY
                            } else {
                                CODE_INDEPENDENTLY
                            };
                            c.decode_indices(rd, i, true, cond);
                            let mut pulses = [0i16; MAX_FRAME_LENGTH];
                            decode_pulses(
                                rd,
                                &mut pulses,
                                i32::from(c.indices.signal_type),
                                i32::from(c.indices.quant_offset_type),
                                c.frame_length,
                            );
                        }
                    }
                }
            }
            if n_internal == 2 {
                ms_pred_q13 = stereo_decode_pred(rd);
                decode_only_middle = if !self.ch[1].vad_flags[frame_idx] {
                    rd.decode_icdf(&STEREO_ONLY_CODE_MID_ICDF, 8) != 0
                } else {
                    false
                };
            }
        } else if n_internal == 2 {
            ms_pred_q13 = [
                i32::from(self.stereo.pred_prev_q13[0]),
                i32::from(self.stereo.pred_prev_q13[1]),
            ];
        }

        // First frame with side coding after mid-only frames: reset the
        // side channel's prediction memory.
        if n_internal == 2 && !decode_only_middle && self.prev_decode_only_middle {
            let s = &mut self.ch[1];
            s.out_buf = [0; MAX_FRAME_LENGTH + 2 * MAX_SUB_FRAME_LENGTH];
            s.s_lpc_q14_buf = [0; MAX_LPC_ORDER];
            s.lag_prev = 100;
            s.last_gain_index = 10;
            s.prev_signal_type = TYPE_NO_VOICE_ACTIVITY;
            s.first_frame_after_reset = true;
        }

        let has_side = if !lost {
            !decode_only_middle
        } else {
            !self.prev_decode_only_middle
        };

        let mut n_dec = 0usize;
        for n in 0..n_internal {
            if n == 0 || has_side {
                let frame_index = self.ch[0].n_frames_decoded as i32 - n as i32;
                let cond = if frame_index <= 0 {
                    CODE_INDEPENDENTLY
                } else if n > 0 && self.prev_decode_only_middle {
                    // A skipped side frame leaves a well-defined LTP state.
                    CODE_INDEPENDENTLY_NO_LTP_SCALING
                } else {
                    CODE_CONDITIONALLY
                };
                n_dec = self.ch[n].decode_frame(rd.as_deref_mut(), &mut self.tmp[n][2..], cond);
            } else {
                self.tmp[n][2..2 + n_dec].fill(0);
            }
            self.ch[n].n_frames_decoded += 1;
        }

        let [t0, t1] = &mut self.tmp;
        if n_api == 2 && n_internal == 2 {
            stereo_ms_to_lr(
                &mut self.stereo,
                t0,
                t1,
                ms_pred_q13,
                self.ch[0].fs_khz,
                n_dec,
            );
        } else {
            t0[..2].copy_from_slice(&self.stereo.s_mid);
            self.stereo.s_mid.copy_from_slice(&t0[n_dec..n_dec + 2]);
        }

        let n_out = self.ch[0].resampler.out_len(n_dec).min(MAX_OUT_48K);
        let n_out = n_out.min(out.len() / n_api);
        const SCALE: f32 = 1.0 / 32768.0;
        for n in 0..n_api.min(n_internal) {
            let src = if n == 0 {
                &t0[1..1 + n_dec]
            } else {
                &t1[1..1 + n_dec]
            };
            self.ch[n].resampler.process(&mut self.resample_out, src);
            for i in 0..n_out {
                out[n + n_api * i] = f32::from(self.resample_out[i]) * SCALE;
            }
        }
        if n_api == 2 && n_internal == 1 {
            if stereo_to_mono {
                // Keep the right channel's resampler running across the
                // stereo -> mono switch.
                self.ch[1]
                    .resampler
                    .process(&mut self.resample_out, &t0[1..1 + n_dec]);
                for i in 0..n_out {
                    out[1 + 2 * i] = f32::from(self.resample_out[i]) * SCALE;
                }
            } else {
                for i in 0..n_out {
                    out[1 + 2 * i] = out[2 * i];
                }
            }
        }

        if lost {
            // Undo gain clamping so energy cannot "bounce back" after losses.
            for c in self.ch.iter_mut().take(self.n_channels_internal) {
                c.last_gain_index = 10;
            }
        } else {
            self.prev_decode_only_middle = decode_only_middle;
        }
        n_out
    }
}
