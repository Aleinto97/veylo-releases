//! SILK fixed-point primitives and the LSF / LPC chain (RFC 6716 sections
//! 4.2.7.5.2 - 4.2.7.5.8): NLSF residual dequantisation, stabilisation,
//! NLSF to LPC conversion, the LPC range limiter and the prediction gain
//! (stability) test, plus bandwidth expansion.
//!
//! Every routine is integer arithmetic matching the reference decoder bit
//! for bit. Intermediate overflow can only happen on corrupt streams; it
//! wraps (as two's complement C does in practice) instead of panicking.

use super::tables::{NlsfCb, LSF_COS_TAB_FIX_Q12};

/// `MAX_LPC_ORDER`
pub(super) const MAX_LPC_ORDER: usize = 16;

// ---------------------------------------------------------------------------
// Fixed-point helpers (`silk/macros.h`, `silk/SigProc_FIX.h`, `silk/Inlines.h`)
// ---------------------------------------------------------------------------

/// `silk_SMULWB`: `(a * (i16)b) >> 16`.
#[inline(always)]
pub(super) fn smulwb(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b as i16)) >> 16) as i32
}

/// `silk_SMLAWB`: `a + ((b * (i16)c) >> 16)`.
#[inline(always)]
pub(super) fn smlawb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulwb(b, c))
}

/// `silk_SMULWW`: `(a * b) >> 16`.
#[inline(always)]
pub(super) fn smulww(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 16) as i32
}

/// `silk_SMLAWW`: `a + ((b * c) >> 16)`.
#[inline(always)]
pub(super) fn smlaww(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulww(b, c))
}

/// `silk_SMULBB`: product of the low 16-bit halves.
#[inline(always)]
pub(super) fn smulbb(a: i32, b: i32) -> i32 {
    i32::from(a as i16) * i32::from(b as i16)
}

/// `silk_SMLABB`: `a + (i16)b * (i16)c`.
#[inline(always)]
pub(super) fn smlabb(a: i32, b: i32, c: i32) -> i32 {
    a.wrapping_add(smulbb(b, c))
}

/// `silk_SMULTT`: product of the high 16-bit halves.
#[inline(always)]
pub(super) fn smultt(a: i32, b: i32) -> i32 {
    (a >> 16).wrapping_mul(b >> 16)
}

/// `silk_SMMUL`: `(a * b) >> 32`.
#[inline(always)]
pub(super) fn smmul(a: i32, b: i32) -> i32 {
    ((i64::from(a) * i64::from(b)) >> 32) as i32
}

/// `silk_LSHIFT` (wrapping, as the reference's unsigned shift).
#[inline(always)]
pub(super) fn lshift(a: i32, s: u32) -> i32 {
    ((a as u32) << s) as i32
}

/// `silk_RSHIFT_ROUND`.
#[inline(always)]
pub(super) fn rshift_round(a: i32, s: u32) -> i32 {
    if s == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (s - 1)) + 1) >> 1
    }
}

/// `silk_RSHIFT_ROUND64`.
#[inline(always)]
pub(super) fn rshift_round64(a: i64, s: u32) -> i64 {
    if s == 1 {
        (a >> 1) + (a & 1)
    } else {
        ((a >> (s - 1)) + 1) >> 1
    }
}

/// `silk_SAT16`.
#[inline(always)]
pub(super) fn sat16(a: i32) -> i16 {
    a.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// `silk_LIMIT`: clamp between two bounds given in either order.
#[inline(always)]
pub(super) fn limit(a: i32, l1: i32, l2: i32) -> i32 {
    if l1 > l2 {
        if a > l1 {
            l1
        } else if a < l2 {
            l2
        } else {
            a
        }
    } else if a > l2 {
        l2
    } else if a < l1 {
        l1
    } else {
        a
    }
}

/// `silk_LSHIFT_SAT32`: saturate, then shift.
#[inline(always)]
pub(super) fn lshift_sat32(a: i32, s: u32) -> i32 {
    lshift(limit(a, i32::MIN >> s, i32::MAX >> s), s)
}

/// `silk_abs` (wraps for `i32::MIN`, like the reference).
#[inline(always)]
pub(super) fn abs32(a: i32) -> i32 {
    if a > 0 {
        a
    } else {
        a.wrapping_neg()
    }
}

/// `silk_CLZ32`.
#[inline(always)]
pub(super) fn clz32(a: i32) -> i32 {
    (a as u32).leading_zeros() as i32
}

/// `silk_RAND`: the reference linear congruential generator.
#[inline(always)]
pub(super) fn silk_rand(seed: i32) -> i32 {
    907_633_515i32.wrapping_add(seed.wrapping_mul(196_314_165))
}

/// `silk_DIV32_16` / `silk_DIV32`, without the division-by-zero and
/// `MIN / -1` traps (unreachable for valid streams).
#[inline(always)]
pub(super) fn div32(a: i32, b: i32) -> i32 {
    if b == 0 {
        0
    } else {
        a.wrapping_div(b)
    }
}

/// `silk_ROR32`.
#[inline(always)]
fn ror32(a: i32, rot: i32) -> i32 {
    let x = a as u32;
    if rot == 0 {
        a
    } else if rot < 0 {
        x.rotate_left(rot.unsigned_abs()) as i32
    } else {
        x.rotate_right(rot as u32) as i32
    }
}

/// `silk_CLZ_FRAC`: leading zeros and the 7 bits after the leading one.
#[inline]
pub(super) fn clz_frac(a: i32) -> (i32, i32) {
    let lz = clz32(a);
    (lz, ror32(a, 24 - lz) & 0x7f)
}

/// `silk_SQRT_APPROX`.
pub(super) fn sqrt_approx(x: i32) -> i32 {
    if x <= 0 {
        return 0;
    }
    let (lz, frac_q7) = clz_frac(x);
    let mut y: i32 = if lz & 1 != 0 { 32768 } else { 46214 };
    y >>= lz >> 1;
    smlawb(y, y, smulbb(213, frac_q7))
}

/// `silk_DIV32_varQ`: approximately `(a << q_res) / b`.
pub(super) fn div32_varq(a32: i32, b32: i32, q_res: i32) -> i32 {
    if b32 == 0 {
        return 0;
    }
    let a_headrm = clz32(abs32(a32)) - 1;
    let mut a32_nrm = lshift(a32, a_headrm.clamp(0, 31) as u32);
    let b_headrm = clz32(abs32(b32)) - 1;
    let b32_nrm = lshift(b32, b_headrm.clamp(0, 31) as u32);
    let b32_inv = div32(i32::MAX >> 2, b32_nrm >> 16);
    let mut result = smulwb(a32_nrm, b32_inv);
    a32_nrm = a32_nrm.wrapping_sub(lshift(smmul(b32_nrm, result), 3));
    result = smlawb(result, a32_nrm, b32_inv);
    let lshift_n = 29 + a_headrm - b_headrm - q_res;
    if lshift_n < 0 {
        lshift_sat32(result, (-lshift_n).min(31) as u32)
    } else if lshift_n < 32 {
        result >> lshift_n
    } else {
        0
    }
}

/// `silk_INVERSE32_varQ`: approximately `(1 << q_res) / b`.
pub(super) fn inverse32_varq(b32: i32, q_res: i32) -> i32 {
    if b32 == 0 {
        return i32::MAX;
    }
    let b_headrm = clz32(abs32(b32)) - 1;
    let b32_nrm = lshift(b32, b_headrm.clamp(0, 31) as u32);
    let b32_inv = div32(i32::MAX >> 2, b32_nrm >> 16);
    let mut result = lshift(b32_inv, 16);
    let err_q32 = lshift((1i32 << 29).wrapping_sub(smulwb(b32_nrm, b32_inv)), 3);
    result = smlaww(result, err_q32, b32_inv);
    let lshift_n = 61 - b_headrm - q_res;
    if lshift_n <= 0 {
        lshift_sat32(result, (-lshift_n).min(31) as u32)
    } else if lshift_n < 32 {
        result >> lshift_n
    } else {
        0
    }
}

/// `silk_log2lin`: approximately `2^(in / 128)`.
pub(super) fn log2lin(in_log_q7: i32) -> i32 {
    if in_log_q7 < 0 {
        return 0;
    } else if in_log_q7 >= 3967 {
        return i32::MAX;
    }
    let mut out = 1i32 << (in_log_q7 >> 7);
    let frac_q7 = in_log_q7 & 0x7f;
    let t = smlawb(frac_q7, smulbb(frac_q7, 128 - frac_q7), -174);
    if in_log_q7 < 2048 {
        out = out.wrapping_add(out.wrapping_mul(t) >> 7);
    } else {
        out = out.wrapping_add((out >> 7).wrapping_mul(t));
    }
    out
}

/// `silk_sum_sqr_shift`: energy of `x` and the right shift that keeps it
/// in 32 bits with two bits of headroom.
pub(super) fn sum_sqr_shift(x: &[i16]) -> (i32, i32) {
    let len = x.len() as i32;
    let pass = |shft: i32, start: i32| -> i32 {
        let mut nrg = start;
        let mut i = 0usize;
        while i + 1 < x.len() {
            let mut t = smulbb(i32::from(x[i]), i32::from(x[i])) as u32;
            t = t.wrapping_add(smulbb(i32::from(x[i + 1]), i32::from(x[i + 1])) as u32);
            nrg = (nrg as u32).wrapping_add(t >> shft) as i32;
            i += 2;
        }
        if i < x.len() {
            let t = smulbb(i32::from(x[i]), i32::from(x[i])) as u32;
            nrg = (nrg as u32).wrapping_add(t >> shft) as i32;
        }
        nrg
    };
    let shft = (31 - clz32(len)).max(0);
    let nrg = pass(shft, len);
    let shft = (shft + 3 - clz32(nrg)).clamp(0, 31);
    (pass(shft, 0), shft)
}

// ---------------------------------------------------------------------------
// Bandwidth expansion
// ---------------------------------------------------------------------------

/// `silk_bwexpander`: chirp a Q12 AR filter by `chirp_q16`.
pub(super) fn bwexpander(ar: &mut [i16], mut chirp_q16: i32) {
    let d = ar.len();
    if d == 0 {
        return;
    }
    let chirp_minus_one_q16 = chirp_q16 - 65536;
    for a in ar.iter_mut().take(d - 1) {
        *a = rshift_round(chirp_q16.wrapping_mul(i32::from(*a)), 16) as i16;
        chirp_q16 += rshift_round(chirp_q16.wrapping_mul(chirp_minus_one_q16), 16);
    }
    ar[d - 1] = rshift_round(chirp_q16.wrapping_mul(i32::from(ar[d - 1])), 16) as i16;
}

/// `silk_bwexpander_32`: the same on 32-bit coefficients.
pub(super) fn bwexpander_32(ar: &mut [i32], mut chirp_q16: i32) {
    let d = ar.len();
    if d == 0 {
        return;
    }
    let chirp_minus_one_q16 = chirp_q16 - 65536;
    for a in ar.iter_mut().take(d - 1) {
        *a = smulww(chirp_q16, *a);
        chirp_q16 += rshift_round(chirp_q16.wrapping_mul(chirp_minus_one_q16), 16);
    }
    ar[d - 1] = smulww(chirp_q16, ar[d - 1]);
}

// ---------------------------------------------------------------------------
// Prediction gain / stability (RFC 6716 section 4.2.7.5.8)
// ---------------------------------------------------------------------------

/// Q24 coefficient magnitude limit, `SILK_FIX_CONST(0.99975, 24)`.
const A_LIMIT: i32 = 16_773_022;
/// `SILK_FIX_CONST(1.0f / MAX_PREDICTION_POWER_GAIN, 30)`.
const MIN_INV_GAIN_Q30: i32 = 107_374;

/// `MUL32_FRAC_Q`
#[inline(always)]
fn mul32_frac_q(a: i32, b: i32, q: u32) -> i32 {
    rshift_round64(i64::from(a) * i64::from(b), q) as i32
}

/// `LPC_inverse_pred_gain_QA_c`: inverse prediction gain (Q30) of Q24
/// coefficients, or 0 if the filter is (too close to) unstable.
fn inverse_pred_gain_qa(a_qa: &mut [i32; MAX_LPC_ORDER], order: usize) -> i32 {
    let mut inv_gain_q30: i32 = 1 << 30;
    let mut k = order - 1;
    while k > 0 {
        if a_qa[k] > A_LIMIT || a_qa[k] < -A_LIMIT {
            return 0;
        }
        let rc_q31 = lshift(a_qa[k], 7).wrapping_neg();
        let rc_mult1_q30 = (1i32 << 30).wrapping_sub(smmul(rc_q31, rc_q31));
        inv_gain_q30 = lshift(smmul(inv_gain_q30, rc_mult1_q30), 2);
        if inv_gain_q30 < MIN_INV_GAIN_Q30 {
            return 0;
        }
        let mult2q = 32 - clz32(abs32(rc_mult1_q30));
        let rc_mult2 = inverse32_varq(rc_mult1_q30, mult2q + 30);
        let mult2q = mult2q.clamp(1, 63) as u32;
        for n in 0..(k + 1) >> 1 {
            let tmp1 = a_qa[n];
            let tmp2 = a_qa[k - n - 1];
            let t = rshift_round64(
                i64::from(tmp1.saturating_sub(mul32_frac_q(tmp2, rc_q31, 31)))
                    * i64::from(rc_mult2),
                mult2q,
            );
            if t > i64::from(i32::MAX) || t < i64::from(i32::MIN) {
                return 0;
            }
            a_qa[n] = t as i32;
            let t = rshift_round64(
                i64::from(tmp2.saturating_sub(mul32_frac_q(tmp1, rc_q31, 31)))
                    * i64::from(rc_mult2),
                mult2q,
            );
            if t > i64::from(i32::MAX) || t < i64::from(i32::MIN) {
                return 0;
            }
            a_qa[k - n - 1] = t as i32;
        }
        k -= 1;
    }
    if a_qa[0] > A_LIMIT || a_qa[0] < -A_LIMIT {
        return 0;
    }
    let rc_q31 = lshift(a_qa[0], 7).wrapping_neg();
    let rc_mult1_q30 = (1i32 << 30).wrapping_sub(smmul(rc_q31, rc_q31));
    inv_gain_q30 = lshift(smmul(inv_gain_q30, rc_mult1_q30), 2);
    if inv_gain_q30 < MIN_INV_GAIN_Q30 {
        return 0;
    }
    inv_gain_q30
}

/// `silk_LPC_inverse_pred_gain`: inverse prediction gain (Q30) of Q12
/// coefficients, or 0 if they are unstable.
pub(super) fn lpc_inverse_pred_gain(a_q12: &[i16]) -> i32 {
    let order = a_q12.len().min(MAX_LPC_ORDER);
    if order == 0 {
        return 1 << 30;
    }
    let mut a_qa = [0i32; MAX_LPC_ORDER];
    let mut dc_resp = 0i32;
    for k in 0..order {
        dc_resp += i32::from(a_q12[k]);
        a_qa[k] = i32::from(a_q12[k]) << (24 - 12);
    }
    if dc_resp >= 4096 {
        return 0;
    }
    inverse_pred_gain_qa(&mut a_qa, order)
}

// ---------------------------------------------------------------------------
// NLSF decoding (RFC 6716 sections 4.2.7.5.2 - 4.2.7.5.5)
// ---------------------------------------------------------------------------

/// `silk_NLSF_unpack`: entropy table offsets and predictor coefficients
/// for first-stage index `cb1_index`.
pub(super) fn nlsf_unpack(
    ec_ix: &mut [i16; MAX_LPC_ORDER],
    pred_q8: &mut [u8; MAX_LPC_ORDER],
    cb: &NlsfCb,
    cb1_index: usize,
) {
    let order = cb.order;
    let sel = &cb.ec_sel[cb1_index * order / 2..(cb1_index + 1) * order / 2];
    for (j, &entry) in sel.iter().enumerate() {
        let i = 2 * j;
        ec_ix[i] = (i16::from((entry >> 1) & 7)) * 9;
        pred_q8[i] = cb.pred_q8[i + usize::from(entry & 1) * (order - 1)];
        ec_ix[i + 1] = (i16::from((entry >> 5) & 7)) * 9;
        pred_q8[i + 1] = cb.pred_q8[i + usize::from((entry >> 4) & 1) * (order - 1) + 1];
    }
}

/// `silk_NLSF_decode`: dequantise an NLSF vector (Q15) from its indices
/// (`indices[0]` is the first-stage index) and stabilise it.
pub(super) fn nlsf_decode(
    nlsf_q15: &mut [i16; MAX_LPC_ORDER],
    indices: &[i8; MAX_LPC_ORDER + 1],
    cb: &NlsfCb,
) {
    let order = cb.order;
    let cb1 = (indices[0].max(0) as usize).min(cb.n_vectors - 1);
    let mut ec_ix = [0i16; MAX_LPC_ORDER];
    let mut pred_q8 = [0u8; MAX_LPC_ORDER];
    nlsf_unpack(&mut ec_ix, &mut pred_q8, cb, cb1);

    // silk_NLSF_residual_dequant
    let mut res_q10 = [0i16; MAX_LPC_ORDER];
    let mut out_q10: i32 = 0;
    for i in (0..order).rev() {
        let pred = smulbb(out_q10, i32::from(pred_q8[i])) >> 8;
        out_q10 = i32::from(indices[i + 1]) << 10;
        if out_q10 > 0 {
            out_q10 -= 102; // SILK_FIX_CONST(NLSF_QUANT_LEVEL_ADJ, 10)
        } else if out_q10 < 0 {
            out_q10 += 102;
        }
        out_q10 = smlawb(pred, out_q10, cb.quant_step_size_q16);
        res_q10[i] = out_q10 as i16;
    }

    let cb_el = &cb.cb1_nlsf_q8[cb1 * order..(cb1 + 1) * order];
    let cb_w = &cb.cb1_wght_q9[cb1 * order..(cb1 + 1) * order];
    for i in 0..order {
        let tmp =
            div32(i32::from(res_q10[i]) << 14, i32::from(cb_w[i])) + (i32::from(cb_el[i]) << 7);
        nlsf_q15[i] = tmp.clamp(0, 32767) as i16;
    }
    nlsf_stabilize(&mut nlsf_q15[..order], cb.delta_min_q15);
}

/// `silk_NLSF_stabilize`: enforce the minimum spacing `delta_min_q15`
/// (`nlsf.len() + 1` entries) between sorted NLSFs.
pub(super) fn nlsf_stabilize(nlsf: &mut [i16], delta_min: &[i16]) {
    let l = nlsf.len();
    if l == 0 || delta_min.len() < l + 1 {
        return;
    }
    const MAX_LOOPS: usize = 20;
    let dm = |i: usize| i32::from(delta_min[i]);
    let mut loops = 0;
    while loops < MAX_LOOPS {
        // Smallest distance.
        let mut min_diff = i32::from(nlsf[0]) - dm(0);
        let mut idx = 0usize;
        for i in 1..l {
            let diff = i32::from(nlsf[i]) - (i32::from(nlsf[i - 1]) + dm(i));
            if diff < min_diff {
                min_diff = diff;
                idx = i;
            }
        }
        let diff = (1 << 15) - (i32::from(nlsf[l - 1]) + dm(l));
        if diff < min_diff {
            min_diff = diff;
            idx = l;
        }
        if min_diff >= 0 {
            return;
        }
        if idx == 0 {
            nlsf[0] = delta_min[0];
        } else if idx == l {
            nlsf[l - 1] = ((1 << 15) - dm(l)) as i16;
        } else {
            let mut min_center = 0i32;
            for k in 0..idx {
                min_center += dm(k);
            }
            min_center += dm(idx) >> 1;
            let mut max_center = 1i32 << 15;
            for k in (idx + 1..=l).rev() {
                max_center -= dm(k);
            }
            max_center -= dm(idx) >> 1;
            let center = limit(
                rshift_round(i32::from(nlsf[idx - 1]) + i32::from(nlsf[idx]), 1),
                min_center,
                max_center,
            ) as i16;
            nlsf[idx - 1] = (i32::from(center) - (dm(idx) >> 1)) as i16;
            nlsf[idx] = (i32::from(nlsf[idx - 1]) + dm(idx)) as i16;
        }
        loops += 1;
    }
    // Fallback: sort, then enforce the spacing from both ends.
    for i in 1..l {
        let value = nlsf[i];
        let mut j = i;
        while j > 0 && value < nlsf[j - 1] {
            nlsf[j] = nlsf[j - 1];
            j -= 1;
        }
        nlsf[j] = value;
    }
    nlsf[0] = nlsf[0].max(delta_min[0]);
    for i in 1..l {
        nlsf[i] = nlsf[i].max(sat16(i32::from(nlsf[i - 1]) + dm(i)));
    }
    nlsf[l - 1] = i32::from(nlsf[l - 1]).min((1 << 15) - dm(l)) as i16;
    for i in (0..l - 1).rev() {
        nlsf[i] = i32::from(nlsf[i]).min(i32::from(nlsf[i + 1]) - dm(i + 1)) as i16;
    }
}

// ---------------------------------------------------------------------------
// NLSF to LPC (RFC 6716 sections 4.2.7.5.6 - 4.2.7.5.8)
// ---------------------------------------------------------------------------

/// Q domain of the polynomial evaluation in [`nlsf2a`].
const QA: u32 = 16;

/// `silk_NLSF2A_find_poly`: `out` gets `dd + 1` coefficients from the
/// interleaved `2 * cos(LSF)` values `c_lsf[0], c_lsf[2], ...`.
fn nlsf2a_find_poly(out: &mut [i32; MAX_LPC_ORDER / 2 + 1], c_lsf: &[i32], dd: usize) {
    out[0] = 1 << QA;
    out[1] = c_lsf[0].wrapping_neg();
    for k in 1..dd {
        let ftmp = c_lsf[2 * k];
        out[k + 1] = lshift(out[k - 1], 1)
            .wrapping_sub(rshift_round64(i64::from(ftmp) * i64::from(out[k]), QA) as i32);
        for n in (2..=k).rev() {
            out[n] = out[n].wrapping_add(
                out[n - 2].wrapping_sub(
                    rshift_round64(i64::from(ftmp) * i64::from(out[n - 1]), QA) as i32,
                ),
            );
        }
        out[1] = out[1].wrapping_sub(ftmp);
    }
}

/// `silk_LPC_fit`: convert Q(`q_in`) coefficients to Q(`q_out`) 16-bit
/// ones, bandwidth-expanding until they fit.
fn lpc_fit(a_qout: &mut [i16], a_qin: &mut [i32], q_out: u32, q_in: u32) {
    let d = a_qin.len();
    let shift = q_in - q_out;
    let mut idx = 0usize;
    let mut i = 0;
    while i < 10 {
        let mut maxabs = 0i32;
        for (k, &a) in a_qin.iter().enumerate() {
            let absval = abs32(a);
            if absval > maxabs {
                maxabs = absval;
                idx = k;
            }
        }
        maxabs = rshift_round(maxabs, shift);
        if maxabs > i32::from(i16::MAX) {
            maxabs = maxabs.min(163_838);
            let chirp_q16 = 65470
                - div32(
                    lshift(maxabs - i32::from(i16::MAX), 14),
                    maxabs.wrapping_mul(idx as i32 + 1) >> 2,
                );
            bwexpander_32(a_qin, chirp_q16);
        } else {
            break;
        }
        i += 1;
    }
    if i == 10 {
        for k in 0..d {
            a_qout[k] = sat16(rshift_round(a_qin[k], shift));
            a_qin[k] = lshift(i32::from(a_qout[k]), shift);
        }
    } else {
        for k in 0..d {
            a_qout[k] = rshift_round(a_qin[k], shift) as i16;
        }
    }
}

/// `silk_NLSF2A`: Q12 LPC coefficients from Q15 NLSFs (`d` = 10 or 16),
/// stabilised by bandwidth expansion if needed.
pub(super) fn nlsf2a(a_q12: &mut [i16], nlsf: &[i16], d: usize) {
    const ORDERING16: [usize; 16] = [0, 15, 8, 7, 4, 11, 12, 3, 2, 13, 10, 5, 6, 9, 14, 1];
    const ORDERING10: [usize; 10] = [0, 9, 6, 3, 4, 5, 8, 1, 2, 7];
    let ordering: &[usize] = if d == 16 { &ORDERING16 } else { &ORDERING10 };
    let mut cos_lsf_qa = [0i32; MAX_LPC_ORDER];
    for k in 0..d {
        let n = i32::from(nlsf[k]).clamp(0, 32767);
        let f_int = n >> (15 - 7);
        let f_frac = n - (f_int << (15 - 7));
        let cos_val = i32::from(LSF_COS_TAB_FIX_Q12[f_int as usize]);
        let delta = i32::from(LSF_COS_TAB_FIX_Q12[f_int as usize + 1]) - cos_val;
        cos_lsf_qa[ordering[k]] = rshift_round((cos_val << 8) + delta * f_frac, 20 - QA);
    }
    let dd = d / 2;
    let mut p = [0i32; MAX_LPC_ORDER / 2 + 1];
    let mut q = [0i32; MAX_LPC_ORDER / 2 + 1];
    nlsf2a_find_poly(&mut p, &cos_lsf_qa[0..], dd);
    nlsf2a_find_poly(&mut q, &cos_lsf_qa[1..], dd);
    let mut a32_qa1 = [0i32; MAX_LPC_ORDER];
    for k in 0..dd {
        let ptmp = p[k + 1].wrapping_add(p[k]);
        let qtmp = q[k + 1].wrapping_sub(q[k]);
        a32_qa1[k] = qtmp.wrapping_neg().wrapping_sub(ptmp);
        a32_qa1[d - k - 1] = qtmp.wrapping_sub(ptmp);
    }
    lpc_fit(&mut a_q12[..d], &mut a32_qa1[..d], 12, QA + 1);
    let mut i = 0;
    while lpc_inverse_pred_gain(&a_q12[..d]) == 0 && i < 16 {
        bwexpander_32(&mut a32_qa1[..d], 65536 - lshift(2, i));
        for k in 0..d {
            a_q12[k] = rshift_round(a32_qa1[k], QA + 1 - 12) as i16;
        }
        i += 1;
    }
}

/// `silk_LPC_analysis_filter`: `out[ix] = in[ix] - sum(b[j] * in[ix-1-j])`
/// for `ix >= d`; the first `d` outputs are zero.
pub(super) fn lpc_analysis_filter(out: &mut [i16], input: &[i16], b: &[i16], d: usize) {
    let len = out.len().min(input.len());
    for ix in d..len {
        let mut acc: i32 = 0;
        for j in 0..d {
            acc = acc.wrapping_add(smulbb(i32::from(input[ix - 1 - j]), i32::from(b[j])));
        }
        let v = lshift(i32::from(input[ix]), 12).wrapping_sub(acc);
        out[ix] = sat16(rshift_round(v, 12));
    }
    for o in out.iter_mut().take(d.min(len)) {
        *o = 0;
    }
}
