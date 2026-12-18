//! SILK output resampler: 8 / 12 / 16 kHz to 48 kHz.
//!
//! RFC 6716 section 4.2.9 leaves the resampler non-normative. This is the
//! reference decoder's `silk_resampler` (allpass-based 2x upsampler
//! followed by a 12-phase, 8-tap FIR interpolator, "IIR_FIR"), integer for
//! integer, so SILK output lines up sample-exactly with libopus and with
//! the CELT layer in hybrid packets.
//!
//! Delay: the reference resampler holds back `input_delay` input samples
//! (8 kHz: 0, 12 kHz: 4, 16 kHz: 7) so that, together with the filter
//! group delay, every internal rate ends up with the same overall SILK
//! decoder delay at 48 kHz. Together with the one-sample stereo/mid
//! buffering in the decoder this is the delay libopus's SILK layer has,
//! which the Opus hybrid mode compensates for on the CELT side.

use super::lpc::{rshift_round, sat16, smlabb, smlawb, smulbb, smulwb, smulww};
use super::tables::{RESAMPLER_FRAC_FIR_12, RESAMPLER_UP2_HQ_0, RESAMPLER_UP2_HQ_1};

/// `RESAMPLER_ORDER_FIR_12`
const ORDER_FIR_12: usize = 8;
/// `RESAMPLER_MAX_BATCH_SIZE_MS`
const MAX_BATCH_SIZE_MS: i32 = 10;
/// Largest batch: 10 ms at 16 kHz.
const MAX_BATCH: usize = 160;

/// `silk_resampler_state_struct` for the decoder's upsampling case.
#[derive(Clone, Copy)]
pub(super) struct Resampler {
    s_iir: [i32; 6],
    s_fir: [i16; ORDER_FIR_12],
    delay_buf: [i16; 16],
    batch_size: i32,
    inv_ratio_q16: i32,
    fs_in_khz: i32,
    fs_out_khz: i32,
    input_delay: i32,
}

impl Default for Resampler {
    fn default() -> Self {
        Self {
            s_iir: [0; 6],
            s_fir: [0; ORDER_FIR_12],
            delay_buf: [0; 16],
            batch_size: 0,
            inv_ratio_q16: 0,
            fs_in_khz: 0,
            fs_out_khz: 0,
            input_delay: 0,
        }
    }
}

impl Resampler {
    /// `silk_resampler_init(.., fs_in, 48000, 0)` for `fs_in` of 8, 12 or
    /// 16 kHz.
    pub(super) fn new_to_48k(fs_in_hz: i32) -> Self {
        let fs_out_hz = 48_000;
        // delay_matrix_dec[rateID(in)][rateID(48000)]
        let input_delay = match fs_in_hz {
            12_000 => 4,
            16_000 => 7,
            _ => 0,
        };
        let mut s = Self {
            fs_in_khz: fs_in_hz / 1000,
            fs_out_khz: fs_out_hz / 1000,
            batch_size: fs_in_hz / 1000 * MAX_BATCH_SIZE_MS,
            input_delay,
            ..Self::default()
        };
        // Upsampling by a non-2 ratio: IIR_FIR with the 2x stage (up2x = 1).
        let up2x = 1;
        s.inv_ratio_q16 = (((fs_in_hz << (14 + up2x)) / fs_out_hz) as u32 as i32) << 2;
        while smulww(s.inv_ratio_q16, fs_out_hz) < (fs_in_hz << up2x) {
            s.inv_ratio_q16 += 1;
        }
        s
    }

    /// Output samples produced for `in_len` input samples.
    #[inline]
    pub(super) fn out_len(&self, in_len: usize) -> usize {
        if self.fs_in_khz <= 0 {
            return 0;
        }
        in_len * self.fs_out_khz as usize / self.fs_in_khz as usize
    }

    /// `silk_resampler`: resample `input` (at least 1 ms) into `out`
    /// (`out_len(input.len())` samples).
    pub(super) fn process(&mut self, out: &mut [i16], input: &[i16]) {
        let fs_in = self.fs_in_khz.max(0) as usize;
        let fs_out = self.fs_out_khz.max(0) as usize;
        let delay = (self.input_delay.max(0) as usize).min(fs_in);
        if fs_in == 0 || input.len() < fs_in || out.len() < self.out_len(input.len()) {
            return;
        }
        let n_samples = fs_in - delay;
        self.delay_buf[delay..fs_in].copy_from_slice(&input[..n_samples]);
        let delay_buf = self.delay_buf;
        self.iir_fir(&mut out[..fs_out], &delay_buf[..fs_in]);
        let rest = input.len() - fs_in;
        self.iir_fir(&mut out[fs_out..], &input[n_samples..n_samples + rest]);
        self.delay_buf[..delay].copy_from_slice(&input[input.len() - delay..]);
    }

    /// `silk_resampler_private_IIR_FIR`.
    fn iir_fir(&mut self, out: &mut [i16], mut input: &[i16]) {
        let mut buf = [0i16; 2 * MAX_BATCH + ORDER_FIR_12];
        buf[..ORDER_FIR_12].copy_from_slice(&self.s_fir);
        let index_increment_q16 = self.inv_ratio_q16.max(1);
        let batch = (self.batch_size.max(1) as usize).min(MAX_BATCH);
        let mut pos = 0usize;
        let mut n_in;
        loop {
            n_in = input.len().min(batch);
            up2_hq(
                &mut self.s_iir,
                &mut buf[ORDER_FIR_12..ORDER_FIR_12 + 2 * n_in],
                &input[..n_in],
            );
            let max_index_q16 = (n_in as i32) << (16 + 1);
            let mut index_q16 = 0i32;
            while index_q16 < max_index_q16 {
                let table_index = smulwb(index_q16 & 0xffff, 12) as usize;
                let b = &buf[(index_q16 >> 16) as usize..];
                let f0 = &RESAMPLER_FRAC_FIR_12[table_index];
                let f1 = &RESAMPLER_FRAC_FIR_12[11 - table_index];
                let mut res_q15 = smulbb(i32::from(b[0]), i32::from(f0[0]));
                res_q15 = smlabb(res_q15, i32::from(b[1]), i32::from(f0[1]));
                res_q15 = smlabb(res_q15, i32::from(b[2]), i32::from(f0[2]));
                res_q15 = smlabb(res_q15, i32::from(b[3]), i32::from(f0[3]));
                res_q15 = smlabb(res_q15, i32::from(b[4]), i32::from(f1[3]));
                res_q15 = smlabb(res_q15, i32::from(b[5]), i32::from(f1[2]));
                res_q15 = smlabb(res_q15, i32::from(b[6]), i32::from(f1[1]));
                res_q15 = smlabb(res_q15, i32::from(b[7]), i32::from(f1[0]));
                if let Some(o) = out.get_mut(pos) {
                    *o = sat16(rshift_round(res_q15, 15));
                }
                pos += 1;
                index_q16 += index_increment_q16;
            }
            input = &input[n_in..];
            if !input.is_empty() {
                buf.copy_within(2 * n_in..2 * n_in + ORDER_FIR_12, 0);
            } else {
                break;
            }
        }
        self.s_fir
            .copy_from_slice(&buf[2 * n_in..2 * n_in + ORDER_FIR_12]);
    }
}

/// `silk_resampler_private_up2_HQ`: 2x upsampling with two three-stage
/// allpass chains (state in Q10).
fn up2_hq(s: &mut [i32; 6], out: &mut [i16], input: &[i16]) {
    for (k, &x) in input.iter().enumerate() {
        let in32 = i32::from(x) << 10;

        // Even output sample.
        let y = in32.wrapping_sub(s[0]);
        let xx = smulwb(y, i32::from(RESAMPLER_UP2_HQ_0[0]));
        let out32_1 = s[0].wrapping_add(xx);
        s[0] = in32.wrapping_add(xx);
        let y = out32_1.wrapping_sub(s[1]);
        let xx = smulwb(y, i32::from(RESAMPLER_UP2_HQ_0[1]));
        let out32_2 = s[1].wrapping_add(xx);
        s[1] = out32_1.wrapping_add(xx);
        let y = out32_2.wrapping_sub(s[2]);
        let xx = smlawb(y, y, i32::from(RESAMPLER_UP2_HQ_0[2]));
        let out32_1 = s[2].wrapping_add(xx);
        s[2] = out32_2.wrapping_add(xx);
        out[2 * k] = sat16(rshift_round(out32_1, 10));

        // Odd output sample.
        let y = in32.wrapping_sub(s[3]);
        let xx = smulwb(y, i32::from(RESAMPLER_UP2_HQ_1[0]));
        let out32_1 = s[3].wrapping_add(xx);
        s[3] = in32.wrapping_add(xx);
        let y = out32_1.wrapping_sub(s[4]);
        let xx = smulwb(y, i32::from(RESAMPLER_UP2_HQ_1[1]));
        let out32_2 = s[4].wrapping_add(xx);
        s[4] = out32_1.wrapping_add(xx);
        let y = out32_2.wrapping_sub(s[5]);
        let xx = smlawb(y, y, i32::from(RESAMPLER_UP2_HQ_1[2]));
        let out32_1 = s[5].wrapping_add(xx);
        s[5] = out32_2.wrapping_add(xx);
        out[2 * k + 1] = sat16(rshift_round(out32_1, 10));
    }
}
