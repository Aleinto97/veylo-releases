//! The filter banks of HE-AAC (ISO/IEC 14496-3, 4.6.18.4): the core's sound
//! into 32 complex bands, and 64 of them back into sound at twice the rate.

use std::ops::{Add, AddAssign, Mul, Sub};
use std::sync::OnceLock;

use super::sbr_tables::WINDOW;

/// Bands of the core's sound, and samples of it per time slot.
pub(super) const LOW: usize = 32;
/// Bands of the whole, and samples per time slot at the doubled rate.
pub(super) const BANDS: usize = 64;

/// A complex sample.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub(super) struct Cpx {
    pub re: f32,
    pub im: f32,
}

impl Cpx {
    pub(super) const ZERO: Self = Self { re: 0.0, im: 0.0 };

    pub(super) fn new(re: f32, im: f32) -> Self {
        Self { re, im }
    }

    /// `e^(i·angle)` times `size`.
    pub(super) fn turned(angle: f64, size: f64) -> Self {
        Self::new((angle.cos() * size) as f32, (angle.sin() * size) as f32)
    }

    /// Its size squared.
    #[inline(always)]
    pub(super) fn power(self) -> f32 {
        self.re * self.re + self.im * self.im
    }
}

impl Add for Cpx {
    type Output = Self;
    #[inline(always)]
    fn add(self, o: Self) -> Self {
        Self::new(self.re + o.re, self.im + o.im)
    }
}

impl AddAssign for Cpx {
    #[inline(always)]
    fn add_assign(&mut self, o: Self) {
        *self = *self + o;
    }
}

impl Sub for Cpx {
    type Output = Self;
    #[inline(always)]
    fn sub(self, o: Self) -> Self {
        Self::new(self.re - o.re, self.im - o.im)
    }
}

impl Mul for Cpx {
    type Output = Self;
    #[inline(always)]
    fn mul(self, o: Self) -> Self {
        Self::new(
            self.re * o.re - self.im * o.im,
            self.re * o.im + self.im * o.re,
        )
    }
}

impl Mul<f32> for Cpx {
    type Output = Self;
    #[inline(always)]
    fn mul(self, o: f32) -> Self {
        Self::new(self.re * o, self.im * o)
    }
}

/// `z[k] = sum over n of input[n]·e^(2πi·nk/N)`, N a power of two; the input
/// goes in at the places of `rev`.
struct Fft {
    rev: Vec<usize>,
    tw: Vec<Cpx>,
}

impl Fft {
    fn new(n: usize) -> Self {
        let bits = n.trailing_zeros();
        Self {
            rev: (0..n)
                .map(|i| i.reverse_bits() >> (usize::BITS - bits))
                .collect(),
            tw: (0..n / 2)
                .map(|k| Cpx::turned(2.0 * std::f64::consts::PI * k as f64 / n as f64, 1.0))
                .collect(),
        }
    }

    fn run(&self, z: &mut [Cpx]) {
        let n = self.rev.len();
        let mut half = 1;
        while half < n {
            let step = n / (2 * half);
            for group in z.chunks_exact_mut(2 * half) {
                let (a, b) = group.split_at_mut(half);
                for ((a, b), w) in a.iter_mut().zip(b).zip(self.tw.iter().step_by(step)) {
                    let t = *b * *w;
                    (*a, *b) = (*a + t, *a - t);
                }
            }
            half *= 2;
        }
    }
}

struct Banks {
    /// The window, and its every other coefficient.
    window: [f32; 640],
    half: [f32; 320],
    small: Fft,
    large: Fft,
    /// Turns before and after the transforms.
    analysis: ([Cpx; 64], [Cpx; LOW]),
    synthesis: ([Cpx; BANDS], [Cpx; 128]),
}

fn banks() -> &'static Banks {
    static BANKS: OnceLock<Banks> = OnceLock::new();
    BANKS.get_or_init(|| {
        use std::f64::consts::PI;
        let mut window = [0.0; 640];
        for (n, w) in window.iter_mut().enumerate() {
            *w = WINDOW[if n <= 320 { n } else { 640 - n }];
            if n == 384 || n == 512 {
                *w = -*w;
            }
        }
        // Levels in the bitstream are those of samples of 16 bits.
        const SIXTEEN: f64 = 32_768.0;
        Banks {
            half: std::array::from_fn(|n| window[2 * n]),
            window,
            small: Fft::new(64),
            large: Fft::new(128),
            analysis: (
                std::array::from_fn(|n| Cpx::turned(PI * n as f64 / 64.0, 1.0)),
                std::array::from_fn(|k| Cpx::turned(-PI * (k as f64 + 0.5) / 128.0, 2.0 * SIXTEEN)),
            ),
            synthesis: (
                std::array::from_fn(|k| {
                    let size = 1.0 / (64.0 * SIXTEEN);
                    Cpx::turned(-PI * (k as f64 + 0.5) * 255.0 / 128.0, size)
                }),
                std::array::from_fn(|n| Cpx::turned(PI * n as f64 / 128.0, 1.0)),
            ),
        }
    })
}

/// One channel's way into the bands.
pub(super) struct Analysis {
    /// The last samples, the newest first.
    x: [f32; 320],
}

impl Analysis {
    pub(super) fn new() -> Self {
        Self { x: [0.0; 320] }
    }

    pub(super) fn reset(&mut self) {
        self.x.fill(0.0);
    }

    /// The bands of one time slot, the next [`LOW`] samples.
    pub(super) fn run(&mut self, samples: &[f32]) -> [Cpx; LOW] {
        let t = banks();
        self.x.copy_within(..320 - LOW, LOW);
        for (x, &s) in self.x[..LOW].iter_mut().rev().zip(samples) {
            *x = s;
        }
        let mut z = [Cpx::ZERO; 64];
        for (n, turn) in t.analysis.0.iter().enumerate() {
            let u: f32 = (n..320).step_by(64).map(|i| self.x[i] * t.half[i]).sum();
            z[t.small.rev[n]] = *turn * u;
        }
        t.small.run(&mut z);
        std::array::from_fn(|k| z[k] * t.analysis.1[k])
    }
}

/// One channel's way out of them.
pub(super) struct Synthesis {
    /// Ten blocks of 128, the newest at `at` and older ones after it, round.
    v: [f32; 1280],
    at: usize,
}

impl Synthesis {
    pub(super) fn new() -> Self {
        Self {
            v: [0.0; 1280],
            at: 0,
        }
    }

    pub(super) fn reset(&mut self) {
        self.v.fill(0.0);
    }

    /// The [`BANDS`] samples of one time slot.
    pub(super) fn run(&mut self, bands: &[Cpx; BANDS], out: &mut [f32]) {
        let t = banks();
        self.at = (self.at + 1280 - 128) % 1280;
        let mut z = [Cpx::ZERO; 128];
        for (k, (band, turn)) in bands.iter().zip(&t.synthesis.0).enumerate() {
            z[t.large.rev[k]] = *band * *turn;
        }
        t.large.run(&mut z);
        let newest = &mut self.v[self.at..self.at + 128];
        for ((v, z), turn) in newest.iter_mut().zip(&z).zip(&t.synthesis.1) {
            *v = z.re * turn.re - z.im * turn.im;
        }
        // Of each block one half: the first of the even ones, the second of
        // the odd ones.
        out[..BANDS].fill(0.0);
        for block in 0..10 {
            let from = (self.at + 128 * block + 64 * (block % 2)) % 1280;
            let v = &self.v[from..from + BANDS];
            let w = &t.window[BANDS * block..BANDS * (block + 1)];
            for ((out, v), w) in out.iter_mut().zip(v).zip(w) {
                *out += v * w;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transforms_are_the_sums_of_the_standard() {
        use std::f64::consts::PI;
        let samples: Vec<f32> = (0..64)
            .map(|i| ((i * 37 % 101) as f32 - 50.0) / 60.0)
            .collect();
        let mut bank = Analysis::new();
        bank.run(&samples[..32]);
        let got = bank.run(&samples[32..]);
        let t = banks();
        // x[n], the newest first; what came before is silence.
        let x = |n: usize| {
            if n < 64 {
                f64::from(samples[63 - n])
            } else {
                0.0
            }
        };
        for (k, got) in got.iter().enumerate() {
            let (mut re, mut im) = (0.0, 0.0);
            for n in 0..64 {
                let u: f64 = (0..5)
                    .map(|j| x(n + 64 * j) * f64::from(t.window[2 * (n + 64 * j)]))
                    .sum();
                let angle = PI / 64.0 * (k as f64 + 0.5) * (2.0 * n as f64 - 0.5);
                re += u * 2.0 * angle.cos();
                im += u * 2.0 * angle.sin();
            }
            let (re, im) = (re * 32_768.0, im * 32_768.0);
            assert!((f64::from(got.re) - re).abs() < 0.05, "{k}: {got:?} {re}");
            assert!((f64::from(got.im) - im).abs() < 0.05, "{k}: {got:?} {im}");
        }
    }

    #[test]
    fn a_tone_goes_through_both_banks_at_its_level() {
        let tone =
            |i: usize, rate: f64| (2.0 * std::f64::consts::PI * 3000.0 * i as f64 / rate).sin();
        let (mut into, mut out_of) = (Analysis::new(), Synthesis::new());
        let (mut out, mut loudest) = (Vec::new(), 0.0f32);
        for slot in 0..200 {
            let samples: Vec<f32> = (0..32)
                .map(|i| 0.5 * tone(slot * 32 + i, 24_000.0) as f32)
                .collect();
            let low = into.run(&samples);
            loudest = low.iter().map(|x| x.power()).fold(loudest, f32::max);
            let mut bands = [Cpx::ZERO; BANDS];
            bands[..LOW].copy_from_slice(&low);
            let mut pcm = [0.0; BANDS];
            out_of.run(&bands, &mut pcm);
            out.extend(pcm);
        }
        // A tone at full scale has an energy of 2^40 (half of it a quarter).
        assert!((37.0..39.0).contains(&loudest.log2()), "{}", loudest.log2());
        // The same tone at twice the rate, somewhat later.
        let tail = &out[2000..];
        let best = (0..1024)
            .map(|delay| {
                tail.iter()
                    .enumerate()
                    .map(|(i, &o)| (f64::from(o) - 0.5 * tone(4096 + i - delay, 48_000.0)).abs())
                    .fold(0.0, f64::max)
            })
            .fold(f64::MAX, f64::min);
        assert!(best < 2e-3, "off by {best}");
    }
}
