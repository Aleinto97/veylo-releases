//! CELT's inverse MDCT (RFC 6716 section 4.3.7): an N/4-point complex FFT
//! between a pre- and a post-rotation, then the TDAC windowing of the
//! overlap. The FFT is the mixed-radix (2, 3, 4, 5) decimation the
//! reference decoder uses, with its twiddle, rotation and permutation
//! tables, so the floating-point result follows it operation for
//! operation. Nothing here allocates.

use super::celt_tables::{
    FFT_BITREV120, FFT_BITREV240, FFT_BITREV480, FFT_BITREV60, FFT_TWIDDLES, MDCT_TRIG,
};

/// Complex sample.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Cpx {
    pub r: f32,
    pub i: f32,
}

#[inline(always)]
fn cmul(a: Cpx, b: Cpx) -> Cpx {
    Cpx {
        r: a.r * b.r - a.i * b.i,
        i: a.r * b.i + a.i * b.r,
    }
}

#[inline(always)]
fn csub(a: Cpx, b: Cpx) -> Cpx {
    Cpx {
        r: a.r - b.r,
        i: a.i - b.i,
    }
}

#[inline(always)]
fn cadd(a: Cpx, b: Cpx) -> Cpx {
    Cpx {
        r: a.r + b.r,
        i: a.i + b.i,
    }
}

#[inline(always)]
fn tw(k: usize) -> Cpx {
    Cpx {
        r: FFT_TWIDDLES[2 * k],
        i: FFT_TWIDDLES[2 * k + 1],
    }
}

/// One FFT size of the four the 20 ms mode uses.
struct FftPlan {
    nfft: usize,
    /// Twiddle stride against the 480-point table (`1 << shift`).
    shift: usize,
    /// (radix, remaining length) per stage.
    factors: &'static [(usize, usize)],
    bitrev: &'static [u16],
}

static PLANS: [FftPlan; 4] = [
    FftPlan {
        nfft: 480,
        shift: 0,
        factors: &[(5, 96), (3, 32), (4, 8), (2, 4), (4, 1)],
        bitrev: &FFT_BITREV480,
    },
    FftPlan {
        nfft: 240,
        shift: 1,
        factors: &[(5, 48), (3, 16), (4, 4), (4, 1)],
        bitrev: &FFT_BITREV240,
    },
    FftPlan {
        nfft: 120,
        shift: 2,
        factors: &[(5, 24), (3, 8), (2, 4), (4, 1)],
        bitrev: &FFT_BITREV120,
    },
    FftPlan {
        nfft: 60,
        shift: 3,
        factors: &[(5, 12), (3, 4), (4, 1)],
        bitrev: &FFT_BITREV60,
    },
];

/// `kf_bfly2` (always with `m == 4` in the standard mode).
fn bfly2(f: &mut [Cpx], n: usize) {
    let tw = std::f32::consts::FRAC_1_SQRT_2;
    let mut base = 0;
    for _ in 0..n {
        let (a, b) = f[base..base + 8].split_at_mut(4);
        let t = b[0];
        b[0] = csub(a[0], t);
        a[0] = cadd(a[0], t);
        let t = Cpx {
            r: (b[1].r + b[1].i) * tw,
            i: (b[1].i - b[1].r) * tw,
        };
        b[1] = csub(a[1], t);
        a[1] = cadd(a[1], t);
        let t = Cpx {
            r: b[2].i,
            i: -b[2].r,
        };
        b[2] = csub(a[2], t);
        a[2] = cadd(a[2], t);
        let t = Cpx {
            r: (b[3].i - b[3].r) * tw,
            i: -(b[3].i + b[3].r) * tw,
        };
        b[3] = csub(a[3], t);
        a[3] = cadd(a[3], t);
        base += 8;
    }
}

fn bfly4(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    if m == 1 {
        let mut b = 0;
        for _ in 0..n {
            let s0 = csub(f[b], f[b + 2]);
            f[b] = cadd(f[b], f[b + 2]);
            let mut s1 = cadd(f[b + 1], f[b + 3]);
            f[b + 2] = csub(f[b], s1);
            f[b] = cadd(f[b], s1);
            s1 = csub(f[b + 1], f[b + 3]);
            f[b + 1] = Cpx {
                r: s0.r + s1.i,
                i: s0.i - s1.r,
            };
            f[b + 3] = Cpx {
                r: s0.r - s1.i,
                i: s0.i + s1.r,
            };
            b += 4;
        }
        return;
    }
    let (m2, m3) = (2 * m, 3 * m);
    for i in 0..n {
        let base = i * mm;
        for j in 0..m {
            let k = base + j;
            let s0 = cmul(f[k + m], tw(j * fstride));
            let s1 = cmul(f[k + m2], tw(2 * j * fstride));
            let s2 = cmul(f[k + m3], tw(3 * j * fstride));
            let s5 = csub(f[k], s1);
            f[k] = cadd(f[k], s1);
            let s3 = cadd(s0, s2);
            let s4 = csub(s0, s2);
            f[k + m2] = csub(f[k], s3);
            f[k] = cadd(f[k], s3);
            f[k + m] = Cpx {
                r: s5.r + s4.i,
                i: s5.i - s4.r,
            };
            f[k + m3] = Cpx {
                r: s5.r - s4.i,
                i: s5.i + s4.r,
            };
        }
    }
}

fn bfly3(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    let m2 = 2 * m;
    let epi3 = tw(fstride * m);
    for i in 0..n {
        let base = i * mm;
        for j in 0..m {
            let k = base + j;
            let s1 = cmul(f[k + m], tw(j * fstride));
            let s2 = cmul(f[k + m2], tw(2 * j * fstride));
            let s3 = cadd(s1, s2);
            let mut s0 = csub(s1, s2);
            let mut fm = Cpx {
                r: f[k].r - s3.r * 0.5,
                i: f[k].i - s3.i * 0.5,
            };
            s0.r *= epi3.i;
            s0.i *= epi3.i;
            f[k] = cadd(f[k], s3);
            f[k + m2] = Cpx {
                r: fm.r + s0.i,
                i: fm.i - s0.r,
            };
            fm.r -= s0.i;
            fm.i += s0.r;
            f[k + m] = fm;
        }
    }
}

fn bfly5(f: &mut [Cpx], fstride: usize, m: usize, n: usize, mm: usize) {
    let ya = tw(fstride * m);
    let yb = tw(fstride * 2 * m);
    for i in 0..n {
        let base = i * mm;
        for u in 0..m {
            let (i0, i1, i2, i3, i4) = (
                base + u,
                base + u + m,
                base + u + 2 * m,
                base + u + 3 * m,
                base + u + 4 * m,
            );
            let s0 = f[i0];
            let s1 = cmul(f[i1], tw(u * fstride));
            let s2 = cmul(f[i2], tw(2 * u * fstride));
            let s3 = cmul(f[i3], tw(3 * u * fstride));
            let s4 = cmul(f[i4], tw(4 * u * fstride));
            let s7 = cadd(s1, s4);
            let s10 = csub(s1, s4);
            let s8 = cadd(s2, s3);
            let s9 = csub(s2, s3);
            f[i0] = Cpx {
                r: f[i0].r + (s7.r + s8.r),
                i: f[i0].i + (s7.i + s8.i),
            };
            let s5 = Cpx {
                r: s0.r + (s7.r * ya.r + s8.r * yb.r),
                i: s0.i + (s7.i * ya.r + s8.i * yb.r),
            };
            let s6 = Cpx {
                r: s10.i * ya.i + s9.i * yb.i,
                i: -(s10.r * ya.i + s9.r * yb.i),
            };
            f[i1] = csub(s5, s6);
            f[i4] = cadd(s5, s6);
            let s11 = Cpx {
                r: s0.r + (s7.r * yb.r + s8.r * ya.r),
                i: s0.i + (s7.i * yb.r + s8.i * ya.r),
            };
            let s12 = Cpx {
                r: s9.i * ya.i - s10.i * yb.i,
                i: s10.r * yb.i - s9.r * ya.i,
            };
            f[i2] = cadd(s11, s12);
            f[i3] = csub(s11, s12);
        }
    }
}

/// `opus_fft_impl`: unscaled forward FFT of `f` (already permuted).
fn fft_impl(plan: &FftPlan, f: &mut [Cpx]) {
    let mut fstride = [1usize; 8];
    let stages = plan.factors.len();
    for (l, &(p, _)) in plan.factors.iter().enumerate() {
        fstride[l + 1] = fstride[l] * p;
    }
    let mut m = plan.factors[stages - 1].1;
    for i in (0..stages).rev() {
        let m2 = if i != 0 { plan.factors[i - 1].1 } else { 1 };
        let stride = fstride[i] << plan.shift;
        match plan.factors[i].0 {
            2 => bfly2(f, fstride[i]),
            4 => bfly4(f, stride, m, fstride[i], m2),
            3 => bfly3(f, stride, m, fstride[i], m2),
            _ => bfly5(f, stride, m, fstride[i], m2),
        }
        m = m2;
    }
}

/// Largest FFT (N / 4 of the 1920-point MDCT).
pub(crate) const MAX_FFT: usize = 480;

/// `clt_mdct_backward`: inverse MDCT of the `n2 = 960 >> shift`
/// coefficients `input[0], input[stride], ...` into `out`, which holds the
/// previous block's overlap in `out[..overlap / 2]` and receives
/// `overlap / 2 + n2` samples. `scratch` holds at least `MAX_FFT` values.
pub(crate) fn backward(
    input: &[f32],
    out: &mut [f32],
    window: &[f32],
    overlap: usize,
    shift: usize,
    stride: usize,
    scratch: &mut [Cpx],
) {
    let plan = &PLANS[shift];
    let mut trig_off = 0;
    let mut n = 1920usize;
    for _ in 0..shift {
        n >>= 1;
        trig_off += n;
    }
    let n2 = n >> 1;
    let n4 = n >> 2;
    debug_assert_eq!(plan.nfft, n4);
    let t = &MDCT_TRIG[trig_off..trig_off + n2];
    let fft = &mut scratch[..n4];
    // Pre-rotate, stored straight in the FFT's input order (real and
    // imaginary swapped: a forward FFT stands in for the inverse one).
    for i in 0..n4 {
        let x1 = input[2 * i * stride];
        let x2 = input[stride * (n2 - 1) - 2 * i * stride];
        let yr = x2 * t[i] + x1 * t[n4 + i];
        let yi = x1 * t[i] - x2 * t[n4 + i];
        fft[usize::from(plan.bitrev[i])] = Cpx { r: yi, i: yr };
    }
    fft_impl(plan, fft);
    // Post-rotate into the output (the factor of 2 is in the window).
    let half = overlap >> 1;
    {
        let y = &mut out[half..half + n2];
        for j in 0..n4 {
            let c = fft[j];
            y[2 * j] = c.i * t[j] + c.r * t[n4 + j];
            y[2 * (n4 - 1 - j) + 1] = c.i * t[n4 + j] - c.r * t[j];
        }
    }
    // Mirror on both sides for TDAC.
    for i in 0..half {
        let x1 = out[overlap - 1 - i];
        let x2 = out[i];
        let w1 = window[i];
        let w2 = window[overlap - 1 - i];
        out[i] = x2 * w2 - x1 * w1;
        out[overlap - 1 - i] = x2 * w1 + x1 * w2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The FFT against a direct DFT, every size.
    #[test]
    fn fft_matches_a_direct_dft() {
        for plan in &PLANS {
            let n = plan.nfft;
            let x: Vec<Cpx> = (0..n)
                .map(|k| Cpx {
                    r: ((k * 7 % 13) as f32 - 6.0) / 7.0,
                    i: ((k * 5 % 11) as f32 - 5.0) / 9.0,
                })
                .collect();
            let mut f = vec![Cpx::default(); n];
            for (k, v) in x.iter().enumerate() {
                f[usize::from(plan.bitrev[k])] = *v;
            }
            fft_impl(plan, &mut f);
            for (k, got) in f.iter().enumerate() {
                let (mut re, mut im) = (0f64, 0f64);
                for (j, v) in x.iter().enumerate() {
                    let ph = -2.0 * std::f64::consts::PI * (j * k % n) as f64 / n as f64;
                    re += f64::from(v.r) * ph.cos() - f64::from(v.i) * ph.sin();
                    im += f64::from(v.r) * ph.sin() + f64::from(v.i) * ph.cos();
                }
                assert!(
                    (f64::from(got.r) - re).abs() < 1e-3 && (f64::from(got.i) - im).abs() < 1e-3,
                    "n={n} k={k}: {got:?} vs ({re}, {im})"
                );
            }
        }
    }
}
