//! CELT band shape decoding (RFC 6716 sections 4.3.4 - 4.3.6): the
//! recursive band splitting with its theta angles, PVQ codewords (CWRS
//! enumeration), spreading rotations, time/frequency changes, folding,
//! stereo merging, anti-collapse and the final denormalisation.
//!
//! The arithmetic is the reference decoder's float build, step for step.
//! Every index is bounds checked or clamped: a corrupt frame decodes to
//! garbage, never to a panic.

// The band loops mirror the reference's indexing.
#![allow(clippy::needless_range_loop, clippy::too_many_arguments)]

use super::celt::{celt_exp2, lcg_rand, EBANDS, NB_EBANDS};
use super::celt_tables::{CACHE_BITS50, CACHE_INDEX50, E_MEANS, LOGN400, PVQ_U_DATA, PVQ_U_ROW};
use super::range::{RangeDecoder, BITRES};

pub(super) const SPREAD_NONE: i32 = 0;
pub(super) const SPREAD_AGGRESSIVE: i32 = 3;
const QTHETA_OFFSET: i32 = 4;
const QTHETA_OFFSET_TWOPHASE: i32 = 16;
/// Largest band (band 20 at LM 3: 22 * 8 bins).
pub(super) const MAX_BAND: usize = 176;

const ORDERY_TABLE: [usize; 30] = [
    1, 0, //
    3, 0, 2, 1, //
    7, 0, 4, 3, 6, 1, 5, 2, //
    15, 0, 8, 7, 12, 3, 11, 4, 14, 1, 9, 6, 13, 2, 10, 5,
];
const BIT_INTERLEAVE: [u32; 16] = [0, 1, 1, 1, 2, 3, 3, 3, 2, 3, 3, 3, 2, 3, 3, 3];
const BIT_DEINTERLEAVE: [u32; 16] = [
    0x00, 0x03, 0x0C, 0x0F, 0x30, 0x33, 0x3C, 0x3F, 0xC0, 0xC3, 0xCC, 0xCF, 0xF0, 0xF3, 0xFC, 0xFF,
];

/// The pulse cache row of `band` at `lm` (`-1..=3`); empty for the
/// combinations the mode never uses.
#[inline]
pub(super) fn cache_row(band: usize, lm: i32) -> &'static [u8] {
    let idx = (lm + 1) as usize * NB_EBANDS + band;
    match CACHE_INDEX50.get(idx) {
        Some(&start) if start >= 0 => {
            let start = start as usize;
            let len = usize::from(CACHE_BITS50.get(start).copied().unwrap_or(0));
            CACHE_BITS50.get(start..=start + len).unwrap_or(&[0])
        }
        _ => &[0],
    }
}

/// `get_pulses`.
#[inline]
pub(super) fn get_pulses(i: i32) -> i32 {
    if i < 8 {
        i
    } else {
        (8 + (i & 7)) << ((i >> 3) - 1)
    }
}

/// `bits2pulses`.
pub(super) fn bits2pulses(band: usize, lm: i32, bits: i32) -> i32 {
    let cache = cache_row(band, lm);
    let at = |i: i32| i32::from(cache.get(i as usize).copied().unwrap_or(0));
    let mut lo = 0;
    let mut hi = at(0);
    let bits = bits - 1;
    for _ in 0..6 {
        let mid = (lo + hi + 1) >> 1;
        if at(mid) >= bits {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let lo_bits = if lo == 0 { -1 } else { at(lo) };
    if bits - lo_bits <= at(hi) - bits {
        lo
    } else {
        hi
    }
}

/// `pulses2bits`.
pub(super) fn pulses2bits(band: usize, lm: i32, pulses: i32) -> i32 {
    if pulses == 0 {
        return 0;
    }
    let cache = cache_row(band, lm);
    i32::from(cache.get(pulses as usize).copied().unwrap_or(0)) + 1
}

/// `isqrt32`.
fn isqrt32(mut val: u32) -> u32 {
    if val == 0 {
        return 0;
    }
    let mut g = 0u32;
    let mut bshift = (super::range::ilog(val) - 1) >> 1;
    let mut b = 1u32 << bshift;
    loop {
        let t = ((g << 1) + b) << bshift;
        if t <= val {
            g += b;
            val -= t;
        }
        b >>= 1;
        bshift -= 1;
        if bshift < 0 {
            break;
        }
    }
    g
}

/// `FRAC_MUL16`.
#[inline]
fn frac_mul16(a: i32, b: i32) -> i32 {
    (16384 + (a as i16 as i32) * (b as i16 as i32)) >> 15
}

/// `bitexact_cos`.
fn bitexact_cos(x: i16) -> i32 {
    let tmp = (4096 + i32::from(x) * i32::from(x)) >> 13;
    let x2 = tmp;
    let x2 = (32767 - x2) + frac_mul16(x2, -7651 + frac_mul16(x2, 8277 + frac_mul16(-626, x2)));
    1 + x2
}

/// `bitexact_log2tan`.
fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    let lc = super::range::ilog(icos as u32);
    let ls = super::range::ilog(isin as u32);
    let icos = icos << (15 - lc);
    let isin = isin << (15 - ls);
    (ls - lc) * (1 << 11) + frac_mul16(isin, frac_mul16(isin, -2597) + 7932)
        - frac_mul16(icos, frac_mul16(icos, -2597) + 7932)
}

// ---------------------------------------------------------------------------
// PVQ codewords (CWRS)
// ---------------------------------------------------------------------------

/// `U(n, k)`; 0 outside the table (never reached for valid allocations).
#[inline]
fn pvq_u(n: i32, k: i32) -> u32 {
    let (row, col) = (n.min(k), n.max(k));
    if row < 0 || col < 0 {
        return 0;
    }
    match PVQ_U_ROW.get(row as usize) {
        Some(&start) => PVQ_U_DATA
            .get(usize::from(start) + col as usize)
            .copied()
            .unwrap_or(0),
        None => 0,
    }
}

/// `CELT_PVQ_V`: codewords for `k` pulses in `n` dimensions.
#[inline]
fn pvq_v(n: i32, k: i32) -> u32 {
    pvq_u(n, k).wrapping_add(pvq_u(n, k + 1))
}

/// `cwrsi`: codeword `i` into `y`, returning the squared norm.
fn cwrsi(mut n: i32, mut k: i32, mut i: u32, y: &mut [i32]) -> f32 {
    let mut yy = 0f32;
    let mut pos = 0usize;
    let mut put = |pos: &mut usize, v: i32, yy: &mut f32| {
        if let Some(slot) = y.get_mut(*pos) {
            *slot = v;
        }
        *pos += 1;
        *yy += (v as f32) * (v as f32);
    };
    while n > 2 {
        if k >= n {
            let mut p = pvq_u(n, k + 1);
            let s: i32 = -i32::from(i >= p);
            i = i.wrapping_sub(p & s as u32);
            let k0 = k;
            let q = pvq_u(n, n);
            if q > i {
                k = n;
                loop {
                    k -= 1;
                    p = pvq_u(k, n);
                    if p <= i || k <= 0 {
                        break;
                    }
                }
            } else {
                p = pvq_u(n, k);
                while p > i && k > 0 {
                    k -= 1;
                    p = pvq_u(n, k);
                }
            }
            i = i.wrapping_sub(p);
            let val = (k0 - k + s) ^ s;
            put(&mut pos, val, &mut yy);
        } else {
            let mut p = pvq_u(k, n);
            let q = pvq_u(k + 1, n);
            if p <= i && i < q {
                i -= p;
                put(&mut pos, 0, &mut yy);
            } else {
                let s: i32 = -i32::from(i >= q);
                i = i.wrapping_sub(q & s as u32);
                let k0 = k;
                loop {
                    k -= 1;
                    p = pvq_u(k, n);
                    if p <= i || k <= 0 {
                        break;
                    }
                }
                i = i.wrapping_sub(p);
                let val = (k0 - k + s) ^ s;
                put(&mut pos, val, &mut yy);
            }
        }
        n -= 1;
    }
    // n == 2
    let p = (2 * k + 1) as u32;
    let s: i32 = -i32::from(i >= p);
    i = i.wrapping_sub(p & s as u32);
    let k0 = k;
    k = (i.wrapping_add(1) >> 1) as i32;
    if k != 0 {
        i = i.wrapping_sub((2 * k - 1) as u32);
    }
    let val = (k0 - k + s) ^ s;
    put(&mut pos, val, &mut yy);
    // n == 1
    let s = -(i as i32);
    let val = (k + s) ^ s;
    put(&mut pos, val, &mut yy);
    yy
}

/// `decode_pulses`.
fn decode_pulses(y: &mut [i32], n: i32, k: i32, rd: &mut RangeDecoder) -> f32 {
    let i = rd.decode_uint(pvq_v(n, k));
    cwrsi(n, k, i, y)
}

// ---------------------------------------------------------------------------
// Vector helpers
// ---------------------------------------------------------------------------

/// `exp_rotation1`.
fn exp_rotation1(x: &mut [f32], len: usize, stride: usize, c: f32, s: f32) {
    let ms = -s;
    if len <= stride {
        return;
    }
    for i in 0..len - stride {
        let x1 = x[i];
        let x2 = x[i + stride];
        x[i + stride] = c * x2 + s * x1;
        x[i] = c * x1 + ms * x2;
    }
    if len > 2 * stride {
        for i in (0..=len - 2 * stride - 1).rev() {
            let x1 = x[i];
            let x2 = x[i + stride];
            x[i + stride] = c * x2 + s * x1;
            x[i] = c * x1 + ms * x2;
        }
    }
}

/// `celt_cos_norm` (float build).
#[inline]
fn cos_norm(x: f32) -> f32 {
    ((0.5f64 * std::f64::consts::PI) * f64::from(x)).cos() as f32
}

/// `exp_rotation` with `dir = -1` (the decoder's direction).
fn exp_rotation(x: &mut [f32], len: usize, stride: usize, k: i32, spread: i32) {
    const SPREAD_FACTOR: [i32; 3] = [15, 10, 5];
    if 2 * k >= len as i32 || spread == SPREAD_NONE || stride == 0 {
        return;
    }
    let factor = SPREAD_FACTOR[(spread - 1).clamp(0, 2) as usize];
    let gain = (1.0f32 * len as f32) / ((len as i32 + factor * k) as f32);
    let theta = 0.5 * (gain * gain);
    let c = cos_norm(theta);
    let s = cos_norm(1.0 - theta);
    let mut stride2 = 0usize;
    if len >= 8 * stride {
        stride2 = 1;
        while (stride2 * stride2 + stride2) * stride + (stride >> 2) < len {
            stride2 += 1;
        }
    }
    let sub = len / stride;
    for i in 0..stride {
        let part = &mut x[i * sub..(i + 1) * sub];
        if stride2 != 0 {
            exp_rotation1(part, sub, stride2, s, c);
        }
        exp_rotation1(part, sub, 1, c, s);
    }
}

/// `renormalise_vector`.
pub(super) fn renormalise_vector(x: &mut [f32], gain: f32) {
    let mut e = 1e-15f32;
    for &v in x.iter() {
        e += v * v;
    }
    let g = (1.0 / e.sqrt()) * gain;
    for v in x.iter_mut() {
        *v *= g;
    }
}

/// `extract_collapse_mask`.
fn extract_collapse_mask(iy: &[i32], n: usize, b: usize) -> u32 {
    if b <= 1 {
        return 1;
    }
    let n0 = n / b;
    let mut mask = 0u32;
    for i in 0..b {
        let any = iy[i * n0..(i + 1) * n0].iter().any(|&v| v != 0);
        mask |= u32::from(any) << i;
    }
    mask
}

/// `alg_unquant`.
fn alg_unquant(
    x: &mut [f32],
    n: usize,
    k: i32,
    spread: i32,
    b: usize,
    rd: &mut RangeDecoder,
    gain: f32,
    iy: &mut [i32; MAX_BAND],
) -> u32 {
    let iy = &mut iy[..n];
    iy.fill(0);
    let ryy = decode_pulses(iy, n as i32, k, rd);
    let g = (1.0 / ryy.sqrt()) * gain;
    for (o, &v) in x[..n].iter_mut().zip(iy.iter()) {
        *o = v as f32 * g;
    }
    exp_rotation(&mut x[..n], n, b, k, spread);
    extract_collapse_mask(iy, n, b)
}

/// `haar1`.
fn haar1(x: &mut [f32], n0: usize, stride: usize) {
    let n0 = n0 >> 1;
    let s = std::f32::consts::FRAC_1_SQRT_2;
    for i in 0..stride {
        for j in 0..n0 {
            let a = stride * 2 * j + i;
            let b = stride * (2 * j + 1) + i;
            let tmp1 = s * x[a];
            let tmp2 = s * x[b];
            x[a] = tmp1 + tmp2;
            x[b] = tmp1 - tmp2;
        }
    }
}

fn ordery(stride: usize) -> &'static [usize] {
    let off = stride.saturating_sub(2);
    ORDERY_TABLE.get(off..off + stride).unwrap_or(&[])
}

fn deinterleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool, tmp: &mut [f32]) {
    let n = n0 * stride;
    if hadamard && ordery(stride).len() == stride {
        let ord = ordery(stride);
        for i in 0..stride {
            for j in 0..n0 {
                tmp[ord[i] * n0 + j] = x[j * stride + i];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[i * n0 + j] = x[j * stride + i];
            }
        }
    }
    x[..n].copy_from_slice(&tmp[..n]);
}

fn interleave_hadamard(x: &mut [f32], n0: usize, stride: usize, hadamard: bool, tmp: &mut [f32]) {
    let n = n0 * stride;
    if hadamard && ordery(stride).len() == stride {
        let ord = ordery(stride);
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[ord[i] * n0 + j];
            }
        }
    } else {
        for i in 0..stride {
            for j in 0..n0 {
                tmp[j * stride + i] = x[i * n0 + j];
            }
        }
    }
    x[..n].copy_from_slice(&tmp[..n]);
}

fn compute_qn(n: i32, b: i32, offset: i32, pulse_cap: i32, stereo: bool) -> i32 {
    const EXP2_TABLE8: [i32; 8] = [16384, 17866, 19483, 21247, 23170, 25267, 27554, 30048];
    let mut n2 = 2 * n - 1;
    if stereo && n == 2 {
        n2 -= 1;
    }
    let mut qb = (b + n2 * offset) / n2.max(1);
    qb = qb.min(b - pulse_cap - (4 << BITRES));
    qb = qb.min(8 << BITRES);
    if qb < (1 << BITRES >> 1) {
        1
    } else {
        let qn = EXP2_TABLE8[(qb & 0x7) as usize] >> (14 - (qb >> BITRES));
        (qn + 1) >> 1 << 1
    }
}

// ---------------------------------------------------------------------------
// Band quantisation (decoder side)
// ---------------------------------------------------------------------------

/// Per-frame state shared by the band decoders (`struct band_ctx`).
pub(super) struct BandCtx<'r, 'b> {
    pub rd: &'r mut RangeDecoder<'b>,
    pub i: usize,
    pub intensity: i32,
    pub spread: i32,
    pub tf_change: i32,
    pub remaining_bits: i32,
    pub seed: u32,
    pub disable_inv: bool,
    iy: [i32; MAX_BAND],
    tmp: [f32; MAX_BAND],
}

struct Split {
    inv: bool,
    imid: i32,
    iside: i32,
    delta: i32,
    itheta: i32,
    qalloc: i32,
}

impl<'r, 'b> BandCtx<'r, 'b> {
    pub fn new(rd: &'r mut RangeDecoder<'b>, seed: u32) -> Self {
        Self {
            rd,
            i: 0,
            intensity: 0,
            spread: 0,
            tf_change: 0,
            remaining_bits: 0,
            seed,
            disable_inv: false,
            iy: [0; MAX_BAND],
            tmp: [0.0; MAX_BAND],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn compute_theta(
        &mut self,
        n: i32,
        b: &mut i32,
        bb: i32,
        b0: i32,
        lm: i32,
        stereo: bool,
        fill: &mut i32,
    ) -> Split {
        let i = self.i;
        let pulse_cap = i32::from(LOGN400[i]) + lm * (1 << BITRES);
        let offset = (pulse_cap >> 1)
            - if stereo && n == 2 {
                QTHETA_OFFSET_TWOPHASE
            } else {
                QTHETA_OFFSET
            };
        let mut qn = compute_qn(n, *b, offset, pulse_cap, stereo);
        if stereo && i as i32 >= self.intensity {
            qn = 1;
        }
        let tell = self.rd.tell_frac() as i32;
        let mut itheta = 0i32;
        let mut inv = false;
        if qn != 1 {
            if stereo && n > 2 {
                let p0 = 3;
                let x0 = qn / 2;
                let ft = (p0 * (x0 + 1) + x0) as u32;
                let fs = self.rd.decode(ft) as i32;
                let x = if fs < (x0 + 1) * p0 {
                    fs / p0
                } else {
                    x0 + 1 + (fs - (x0 + 1) * p0)
                };
                let (fl, fh) = if x <= x0 {
                    (p0 * x, p0 * (x + 1))
                } else {
                    ((x - 1 - x0) + (x0 + 1) * p0, (x - x0) + (x0 + 1) * p0)
                };
                self.rd.update(fl as u32, fh as u32, ft);
                itheta = x;
            } else if b0 > 1 || stereo {
                itheta = self.rd.decode_uint((qn + 1) as u32) as i32;
            } else {
                let half = qn >> 1;
                let ft = ((half + 1) * (half + 1)) as u32;
                let fm = self.rd.decode(ft);
                let (fl, fs);
                if fm < ((half * (half + 1)) >> 1) as u32 {
                    itheta = ((isqrt32(8 * fm + 1) - 1) >> 1) as i32;
                    fs = itheta + 1;
                    fl = (itheta * (itheta + 1)) >> 1;
                } else {
                    itheta = ((2 * (qn + 1)) as u32).wrapping_sub(isqrt32(8 * (ft - fm - 1) + 1))
                        as i32
                        >> 1;
                    fs = qn + 1 - itheta;
                    fl = ft as i32 - (((qn + 1 - itheta) * (qn + 2 - itheta)) >> 1);
                }
                self.rd.update(fl as u32, (fl + fs) as u32, ft);
            }
            itheta = ((itheta.max(0) as u32 * 16384) / qn as u32) as i32;
        } else if stereo {
            if *b > 2 << BITRES && self.remaining_bits > 2 << BITRES {
                inv = self.rd.decode_bit_logp(2);
            }
            if self.disable_inv {
                inv = false;
            }
            itheta = 0;
        }
        let qalloc = self.rd.tell_frac() as i32 - tell;
        *b -= qalloc;
        let (imid, iside, delta);
        if itheta == 0 {
            imid = 32767;
            iside = 0;
            *fill &= (1 << bb) - 1;
            delta = -16384;
        } else if itheta == 16384 {
            imid = 0;
            iside = 32767;
            *fill &= ((1 << bb) - 1) << bb;
            delta = 16384;
        } else {
            imid = bitexact_cos(itheta as i16);
            iside = bitexact_cos((16384 - itheta) as i16);
            delta = frac_mul16((n - 1) << 7, bitexact_log2tan(iside, imid));
        }
        Split {
            inv,
            imid,
            iside,
            delta,
            itheta,
            qalloc,
        }
    }

    /// `quant_band_n1`.
    fn band_n1(
        &mut self,
        x: &mut [f32],
        y: Option<&mut [f32]>,
        lowband_out: Option<&mut [f32]>,
    ) -> u32 {
        let decode_sign = |this: &mut Self| {
            let mut sign = 0;
            if this.remaining_bits >= 1 << BITRES {
                sign = this.rd.decode_bits(1);
                this.remaining_bits -= 1 << BITRES;
            }
            if sign != 0 {
                -1.0
            } else {
                1.0
            }
        };
        x[0] = decode_sign(self);
        if let Some(y) = y {
            y[0] = decode_sign(self);
        }
        if let Some(out) = lowband_out {
            out[0] = x[0];
        }
        1
    }

    /// `quant_partition`.
    #[allow(clippy::too_many_arguments)]
    fn partition(
        &mut self,
        x: &mut [f32],
        mut n: usize,
        mut b: i32,
        mut bb: i32,
        lowband: Option<&mut [f32]>,
        mut lm: i32,
        gain: f32,
        mut fill: i32,
    ) -> u32 {
        let i = self.i;
        let b0 = bb;
        let split = lm != -1 && n > 2 && {
            let cache = cache_row(i, lm);
            let last = cache.get(usize::from(cache[0])).copied().unwrap_or(0);
            b > i32::from(last) + 12
        };
        if split {
            n >>= 1;
            let (x, y) = x.split_at_mut(n);
            lm -= 1;
            if bb == 1 {
                fill = (fill & 1) | (fill << 1);
            }
            bb = (bb + 1) >> 1;
            let s = self.compute_theta(n as i32, &mut b, bb, b0, lm, false, &mut fill);
            let mid = (1.0 / 32768.0) * s.imid as f32;
            let side = (1.0 / 32768.0) * s.iside as f32;
            let mut delta = s.delta;
            if b0 > 1 && (s.itheta & 0x3fff) != 0 {
                if s.itheta > 8192 {
                    delta -= delta >> (4 - lm);
                } else {
                    delta = 0.min(delta + (((n as i32) << BITRES) >> (5 - lm)));
                }
            }
            let mut mbits = 0.max(b.min((b - delta) / 2));
            let mut sbits = b - mbits;
            self.remaining_bits -= s.qalloc;
            let (low1, low2) = match lowband {
                Some(l) if l.len() >= 2 * n => {
                    let (a, c) = l.split_at_mut(n);
                    (Some(a), Some(c))
                }
                Some(l) => (Some(l), None),
                None => (None, None),
            };
            let mut rebalance = self.remaining_bits;
            let mut cm;
            if mbits >= sbits {
                cm = self.partition(x, n, mbits, bb, low1, lm, gain * mid, fill);
                rebalance = mbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && s.itheta != 0 {
                    sbits += rebalance - (3 << BITRES);
                }
                cm |=
                    self.partition(y, n, sbits, bb, low2, lm, gain * side, fill >> bb) << (b0 >> 1);
            } else {
                cm =
                    self.partition(y, n, sbits, bb, low2, lm, gain * side, fill >> bb) << (b0 >> 1);
                rebalance = sbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && s.itheta != 16384 {
                    mbits += rebalance - (3 << BITRES);
                }
                cm |= self.partition(x, n, mbits, bb, low1, lm, gain * mid, fill);
            }
            return cm;
        }
        // No split.
        let mut q = bits2pulses(i, lm, b);
        let mut curr_bits = pulses2bits(i, lm, q);
        self.remaining_bits -= curr_bits;
        while self.remaining_bits < 0 && q > 0 {
            self.remaining_bits += curr_bits;
            q -= 1;
            curr_bits = pulses2bits(i, lm, q);
            self.remaining_bits -= curr_bits;
        }
        if q != 0 {
            let k = get_pulses(q);
            return alg_unquant(
                x,
                n,
                k,
                self.spread,
                bb.max(1) as usize,
                self.rd,
                gain,
                &mut self.iy,
            );
        }
        let cm_mask = ((1u64 << bb.clamp(0, 31)) - 1) as u32;
        let fill = fill as u32 & cm_mask;
        if fill == 0 {
            x[..n].fill(0.0);
            return 0;
        }
        let cm = match lowband {
            None => {
                for v in x[..n].iter_mut() {
                    self.seed = lcg_rand(self.seed);
                    *v = ((self.seed as i32) >> 20) as f32;
                }
                cm_mask
            }
            Some(low) => {
                for (j, v) in x[..n].iter_mut().enumerate() {
                    self.seed = lcg_rand(self.seed);
                    let tmp = if self.seed & 0x8000 != 0 {
                        1.0 / 256.0
                    } else {
                        -1.0 / 256.0
                    };
                    *v = low.get(j).copied().unwrap_or(0.0) + tmp;
                }
                fill
            }
        };
        renormalise_vector(&mut x[..n], gain);
        cm
    }

    /// `quant_band` (mono, or one half of dual stereo). `lowband` is a
    /// private copy the band may modify.
    #[allow(clippy::too_many_arguments)]
    fn band(
        &mut self,
        x: &mut [f32],
        n: usize,
        b: i32,
        mut bb: i32,
        mut lowband: Option<&mut [f32]>,
        lm: i32,
        lowband_out: Option<&mut [f32]>,
        gain: f32,
        mut fill: i32,
    ) -> u32 {
        let n0 = n;
        let mut n_b = n;
        let long_blocks = bb == 1;
        let mut time_divide = 0;
        let mut tf_change = self.tf_change;
        let mut recombine = 0;
        n_b /= bb.max(1) as usize;
        if n == 1 {
            return self.band_n1(x, None, lowband_out);
        }
        if tf_change > 0 {
            recombine = tf_change;
        }
        for k in 0..recombine {
            if let Some(l) = lowband.as_deref_mut() {
                haar1(l, n >> k, 1 << k);
            }
            fill = (BIT_INTERLEAVE[(fill & 0xF) as usize]
                | BIT_INTERLEAVE[((fill >> 4) & 0xF) as usize] << 2) as i32;
        }
        bb >>= recombine;
        n_b <<= recombine;
        while (n_b & 1) == 0 && tf_change < 0 && n_b > 0 {
            if let Some(l) = lowband.as_deref_mut() {
                haar1(l, n_b, bb as usize);
            }
            fill |= fill << bb;
            bb <<= 1;
            n_b >>= 1;
            time_divide += 1;
            tf_change += 1;
        }
        let b0 = bb;
        let n_b0 = n_b;
        if b0 > 1 {
            if let Some(l) = lowband.as_deref_mut() {
                deinterleave_hadamard(
                    l,
                    n_b >> recombine,
                    (b0 as usize) << recombine,
                    long_blocks,
                    &mut self.tmp,
                );
            }
        }
        let mut cm = self.partition(x, n, b, bb, lowband, lm, gain, fill);
        if b0 > 1 {
            interleave_hadamard(
                x,
                n_b >> recombine,
                (b0 as usize) << recombine,
                long_blocks,
                &mut self.tmp,
            );
        }
        let mut n_b = n_b0;
        bb = b0;
        for _ in 0..time_divide {
            bb >>= 1;
            n_b <<= 1;
            cm |= cm >> bb;
            haar1(x, n_b, bb as usize);
        }
        for k in 0..recombine {
            cm = BIT_DEINTERLEAVE[(cm & 0xF) as usize];
            haar1(x, n0 >> k, 1 << k);
        }
        bb <<= recombine;
        if let Some(out) = lowband_out {
            let s = (n0 as f32).sqrt();
            for (o, &v) in out[..n0].iter_mut().zip(x[..n0].iter()) {
                *o = s * v;
            }
        }
        cm & ((1u64 << bb.clamp(0, 31)) - 1) as u32
    }

    /// `quant_band_stereo`.
    #[allow(clippy::too_many_arguments)]
    fn band_stereo(
        &mut self,
        x: &mut [f32],
        y: &mut [f32],
        n: usize,
        mut b: i32,
        bb: i32,
        lowband: Option<&mut [f32]>,
        lm: i32,
        lowband_out: Option<&mut [f32]>,
        mut fill: i32,
    ) -> u32 {
        if n == 1 {
            return self.band_n1(x, Some(y), lowband_out);
        }
        let orig_fill = fill;
        let s = self.compute_theta(n as i32, &mut b, bb, bb, lm, true, &mut fill);
        let mid = (1.0 / 32768.0) * s.imid as f32;
        let side = (1.0 / 32768.0) * s.iside as f32;
        let mut cm;
        if n == 2 {
            let mut mbits = b;
            let mut sbits = 0;
            if s.itheta != 0 && s.itheta != 16384 {
                sbits = 1 << BITRES;
            }
            mbits -= sbits;
            let c = s.itheta > 8192;
            self.remaining_bits -= s.qalloc + sbits;
            let mut sign = 0;
            if sbits != 0 {
                sign = self.rd.decode_bits(1) as i32;
            }
            let sign = (1 - 2 * sign) as f32;
            {
                let (x2, y2): (&mut [f32], &mut [f32]) = if c {
                    (&mut *y, &mut *x)
                } else {
                    (&mut *x, &mut *y)
                };
                cm = self.band(x2, n, mbits, bb, lowband, lm, lowband_out, 1.0, orig_fill);
                y2[0] = -sign * x2[1];
                y2[1] = sign * x2[0];
            }
            x[0] *= mid;
            x[1] *= mid;
            y[0] *= side;
            y[1] *= side;
            let tmp = x[0];
            x[0] = tmp - y[0];
            y[0] += tmp;
            let tmp = x[1];
            x[1] = tmp - y[1];
            y[1] += tmp;
        } else {
            let mut mbits = 0.max(b.min((b - s.delta) / 2));
            let mut sbits = b - mbits;
            self.remaining_bits -= s.qalloc;
            let mut rebalance = self.remaining_bits;
            if mbits >= sbits {
                cm = self.band(x, n, mbits, bb, lowband, lm, lowband_out, 1.0, fill);
                rebalance = mbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && s.itheta != 0 {
                    sbits += rebalance - (3 << BITRES);
                }
                cm |= self.band(y, n, sbits, bb, None, lm, None, side, fill >> bb);
            } else {
                cm = self.band(y, n, sbits, bb, None, lm, None, side, fill >> bb);
                rebalance = sbits - (rebalance - self.remaining_bits);
                if rebalance > 3 << BITRES && s.itheta != 16384 {
                    mbits += rebalance - (3 << BITRES);
                }
                cm |= self.band(x, n, mbits, bb, lowband, lm, lowband_out, 1.0, fill);
            }
            stereo_merge(&mut x[..n], &mut y[..n], mid);
        }
        if s.inv {
            for v in y[..n].iter_mut() {
                *v = -*v;
            }
        }
        cm
    }
}

/// `stereo_merge`.
fn stereo_merge(x: &mut [f32], y: &mut [f32], mid: f32) {
    let mut xp = 0f32;
    let mut side = 0f32;
    for (&a, &b) in y.iter().zip(x.iter()) {
        xp += a * b;
        side += a * a;
    }
    xp *= mid;
    let mm = mid * mid;
    let el = mm + side - 2.0 * xp;
    let er = mm + side + 2.0 * xp;
    if er < 6e-4 || el < 6e-4 {
        y.copy_from_slice(x);
        return;
    }
    let lgain = 1.0 / el.sqrt();
    let rgain = 1.0 / er.sqrt();
    for (a, b) in x.iter_mut().zip(y.iter_mut()) {
        let l = mid * *a;
        let r = *b;
        *a = lgain * (l - r);
        *b = rgain * (l + r);
    }
}

/// Scratch for [`quant_all_bands`], allocated once per decoder.
pub(super) struct BandScratch {
    /// Folding memory: both channels, `8 * EBANDS[20]` bins each.
    norm: Vec<f32>,
    lowband: Vec<f32>,
}

const NORM_LEN: usize = 8 * 78;

impl BandScratch {
    pub fn new() -> Self {
        Self {
            norm: vec![0.0; 2 * NORM_LEN],
            lowband: vec![0.0; MAX_BAND],
        }
    }
}

/// `special_hybrid_folding`.
fn special_hybrid_folding(
    norm: &mut [f32],
    norm2_off: usize,
    start: usize,
    m: usize,
    dual_stereo: bool,
) {
    let e = |i: usize| m * EBANDS[i] as usize;
    let n1 = e(start + 1) - e(start);
    let n2 = e(start + 2) - e(start + 1);
    if n2 > n1 {
        norm.copy_within(2 * n1 - n2..n1, n1);
        if dual_stereo {
            norm.copy_within(norm2_off + 2 * n1 - n2..norm2_off + n1, norm2_off + n1);
        }
    }
}

/// `quant_all_bands` for decoding. `x` holds `C * N` bins (Y after X).
#[allow(clippy::too_many_arguments)]
pub(super) fn quant_all_bands(
    ctx: &mut BandCtx,
    scratch: &mut BandScratch,
    start: usize,
    end: usize,
    x: &mut [f32],
    c: usize,
    n_total: usize,
    collapse_masks: &mut [u8],
    pulses: &[i32],
    short_blocks: bool,
    mut dual_stereo: bool,
    tf_res: &[i32],
    total_bits: i32,
    mut balance: i32,
    lm: i32,
    coded_bands: usize,
) {
    let m = 1usize << lm;
    let bb: i32 = if short_blocks { m as i32 } else { 1 };
    let e = |i: usize| m * EBANDS[i] as usize;
    let norm_offset = e(start);
    let norm2_off = e(NB_EBANDS - 1) - norm_offset;
    let mut lowband_offset = 0usize;
    let mut update_lowband = true;
    let (xs, ys) = x.split_at_mut(n_total);
    let norm = &mut scratch.norm[..];
    for i in start..end {
        ctx.i = i;
        let last = i == end - 1;
        let n = e(i + 1) - e(i);
        let tell = ctx.rd.tell_frac() as i32;
        if i != start {
            balance -= tell;
        }
        let remaining_bits = total_bits - tell - 1;
        ctx.remaining_bits = remaining_bits;
        let b = if i < coded_bands {
            let curr_balance = balance / (3.min(coded_bands as i32 - i as i32));
            0.max(16383.min((remaining_bits + 1).min(pulses[i] + curr_balance)))
        } else {
            0
        };
        if (e(i) as i64 - n as i64 >= e(start) as i64 || i == start + 1)
            && (update_lowband || lowband_offset == 0)
        {
            lowband_offset = i;
        }
        if i == start + 1 {
            special_hybrid_folding(norm, norm2_off, start, m, dual_stereo);
        }
        ctx.tf_change = tf_res[i];
        let mut effective_lowband: Option<usize> = None;
        let (mut x_cm, mut y_cm): (u32, u32);
        if lowband_offset != 0 && (ctx.spread != SPREAD_AGGRESSIVE || bb > 1 || ctx.tf_change < 0) {
            let eff = (e(lowband_offset) as i64 - norm_offset as i64 - n as i64).max(0) as usize;
            effective_lowband = Some(eff);
            let mut fold_start = lowband_offset;
            loop {
                if fold_start == 0 {
                    break;
                }
                fold_start -= 1;
                if e(fold_start) <= eff + norm_offset {
                    break;
                }
            }
            let mut fold_end = lowband_offset - 1;
            loop {
                fold_end += 1;
                if !(fold_end < i && e(fold_end) < eff + norm_offset + n) {
                    break;
                }
            }
            x_cm = 0;
            y_cm = 0;
            let mut fold_i = fold_start;
            loop {
                x_cm |= u32::from(collapse_masks[fold_i * c]);
                y_cm |= u32::from(collapse_masks[fold_i * c + c - 1]);
                fold_i += 1;
                if fold_i >= fold_end {
                    break;
                }
            }
        } else {
            x_cm = ((1u32 << bb) - 1) & 0xFF;
            y_cm = x_cm;
        }
        if dual_stereo && i as i32 == ctx.intensity {
            dual_stereo = false;
            for j in 0..e(i) - norm_offset {
                norm[j] = 0.5 * (norm[j] + norm[norm2_off + j]);
            }
        }
        let band_x = &mut xs[e(i)..e(i) + n];
        let out_at = e(i) - norm_offset;
        // Copy the folding source so the band may modify it freely.
        let low_copy = |src_off: usize, norm: &[f32], dst: &mut Vec<f32>| -> bool {
            match norm.get(src_off..src_off + n) {
                Some(src) => {
                    dst[..n].copy_from_slice(src);
                    true
                }
                None => false,
            }
        };
        if dual_stereo {
            let has_low = effective_lowband
                .map(|eff| low_copy(eff, norm, &mut scratch.lowband))
                .unwrap_or(false);
            {
                let (norm1, _) = norm.split_at_mut(norm2_off);
                let out = if last {
                    None
                } else {
                    norm1.get_mut(out_at..out_at + n)
                };
                let low = if has_low {
                    Some(&mut scratch.lowband[..n])
                } else {
                    None
                };
                x_cm = ctx.band(band_x, n, b / 2, bb, low, lm, out, 1.0, x_cm as i32);
            }
            let has_low = effective_lowband
                .map(|eff| low_copy(norm2_off + eff, norm, &mut scratch.lowband))
                .unwrap_or(false);
            let band_y = &mut ys[e(i)..e(i) + n];
            let (_, norm2) = norm.split_at_mut(norm2_off);
            let out = if last {
                None
            } else {
                norm2.get_mut(out_at..out_at + n)
            };
            let low = if has_low {
                Some(&mut scratch.lowband[..n])
            } else {
                None
            };
            y_cm = ctx.band(band_y, n, b / 2, bb, low, lm, out, 1.0, y_cm as i32);
        } else {
            let has_low = effective_lowband
                .map(|eff| low_copy(eff, norm, &mut scratch.lowband))
                .unwrap_or(false);
            let out = if last {
                None
            } else {
                norm.get_mut(out_at..out_at + n)
            };
            let low = if has_low {
                Some(&mut scratch.lowband[..n])
            } else {
                None
            };
            if c == 2 {
                let band_y = &mut ys[e(i)..e(i) + n];
                x_cm =
                    ctx.band_stereo(band_x, band_y, n, b, bb, low, lm, out, (x_cm | y_cm) as i32);
            } else {
                x_cm = ctx.band(band_x, n, b, bb, low, lm, out, 1.0, (x_cm | y_cm) as i32);
            }
            y_cm = x_cm;
        }
        collapse_masks[i * c] = x_cm as u8;
        collapse_masks[i * c + c - 1] = y_cm as u8;
        balance += pulses[i] + tell;
        update_lowband = b > ((n as i32) << BITRES);
    }
}

/// `anti_collapse`.
#[allow(clippy::too_many_arguments)]
pub(super) fn anti_collapse(
    x: &mut [f32],
    collapse_masks: &[u8],
    lm: i32,
    c: usize,
    size: usize,
    start: usize,
    end: usize,
    log_e: &[f32],
    prev1: &[f32],
    prev2: &[f32],
    pulses: &[i32],
    mut seed: u32,
) {
    for i in start..end {
        let n0 = (EBANDS[i + 1] - EBANDS[i]) as usize;
        let depth = (((1 + pulses[i]).max(0) as u32 / n0 as u32) >> lm) as i32;
        let thresh = 0.5 * celt_exp2(-0.125 * depth as f32);
        let sqrt_1 = 1.0 / ((n0 << lm) as f32).sqrt();
        for ch in 0..c {
            let mut p1 = prev1[ch * NB_EBANDS + i];
            let mut p2 = prev2[ch * NB_EBANDS + i];
            if c == 1 {
                p1 = p1.max(prev1[NB_EBANDS + i]);
                p2 = p2.max(prev2[NB_EBANDS + i]);
            }
            let ediff = (log_e[ch * NB_EBANDS + i] - p1.min(p2)).max(0.0);
            let mut r = 2.0 * celt_exp2(-ediff);
            if lm == 3 {
                r *= std::f32::consts::SQRT_2;
            }
            r = thresh.min(r);
            r *= sqrt_1;
            let base = ch * size + ((EBANDS[i] as usize) << lm);
            let band = &mut x[base..base + (n0 << lm)];
            let mut renormalize = false;
            for k in 0..1usize << lm {
                if collapse_masks[i * c + ch] & (1 << k) == 0 {
                    for j in 0..n0 {
                        seed = lcg_rand(seed);
                        band[(j << lm) + k] = if seed & 0x8000 != 0 { r } else { -r };
                    }
                    renormalize = true;
                }
            }
            if renormalize {
                renormalise_vector(band, 1.0);
            }
        }
    }
}

/// `denormalise_bands`: scale the unit-norm bands of one channel by their
/// energies into `freq` (`N` bins).
pub(super) fn denormalise_bands(
    x: &[f32],
    freq: &mut [f32],
    band_log_e: &[f32],
    mut start: usize,
    mut end: usize,
    m: usize,
    silence: bool,
) {
    let n = m * 120;
    let mut bound = m * EBANDS[end] as usize;
    if silence {
        bound = 0;
        start = 0;
        end = 0;
    }
    let s0 = m * EBANDS[start] as usize;
    if start != 0 {
        freq[..s0].fill(0.0);
    }
    for i in start..end {
        let lg = band_log_e[i] + E_MEANS[i];
        let g = celt_exp2(lg.min(32.0));
        let (a, b) = (m * EBANDS[i] as usize, m * EBANDS[i + 1] as usize);
        for j in a..b {
            freq[j] = x[j] * g;
        }
    }
    freq[bound.min(n)..n].fill(0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pvq_tables_follow_the_recurrence() {
        // U(N,K) = U(N-1,K) + U(N,K-1) + U(N-1,K-1), U(0,0) = 1.
        for n in 1..14 {
            for k in 1..14 {
                let want = pvq_u(n - 1, k)
                    .wrapping_add(pvq_u(n, k - 1))
                    .wrapping_add(pvq_u(n - 1, k - 1));
                assert_eq!(pvq_u(n, k), want, "U({n},{k})");
            }
        }
        assert_eq!(pvq_v(2, 1), 4);
        assert_eq!(pvq_v(3, 2), 18);
    }

    #[test]
    fn every_codeword_decodes_to_k_pulses() {
        for (n, k) in [
            (2, 1),
            (2, 3),
            (3, 2),
            (4, 4),
            (5, 7),
            (8, 3),
            (16, 2),
            (3, 12),
        ] {
            let v = pvq_v(n, k);
            let mut seen = std::collections::HashSet::new();
            for i in 0..v.min(5000) {
                let mut y = [0i32; 16];
                let yy = cwrsi(n, k, i, &mut y);
                let y = &y[..n as usize];
                assert_eq!(
                    y.iter().map(|v| v.abs()).sum::<i32>(),
                    k,
                    "N={n} K={k} i={i}"
                );
                assert_eq!(yy, y.iter().map(|v| (v * v) as f32).sum::<f32>());
                assert!(seen.insert(y.to_vec()), "duplicate codeword");
            }
        }
    }

    #[test]
    fn isqrt_and_bitexact_cos() {
        for v in [1u32, 2, 3, 4, 15, 16, 17, 1 << 20, u32::MAX] {
            let r = isqrt32(v);
            assert!(u64::from(r) * u64::from(r) <= u64::from(v));
            assert!(u64::from(r + 1) * u64::from(r + 1) > u64::from(v));
        }
        // The smallest angle compute_theta ever passes (qn <= 256).
        assert_eq!(bitexact_cos(64), 32767);
        assert!((bitexact_cos(8192) - 23170).abs() < 3);
    }
}
