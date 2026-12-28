//! The inverse transform (IMDCT) that AC-3, AAC and Vorbis end in: half as many lines as samples
//! become the sound of one block, by way of a Fourier transform of a quarter of them.

use std::f64::consts::TAU;

/// `sum + a * b`: in one step where every processor of the kind has one for it (elsewhere asking for
/// that is a call into a library, a hundred times as slow).
#[inline(always)]
pub(super) fn add_product(sum: f32, a: f32, b: f32) -> f32 {
    if cfg!(any(target_arch = "aarch64", target_feature = "fma")) {
        a.mul_add(b, sum)
    } else {
        sum + a * b
    }
}

pub(super) struct Imdct {
    /// How far each value turns before the Fourier transform, and once more after it.
    cos: Vec<f32>,
    sin: Vec<f32>,
    /// Where each value goes: its number with the bits backwards.
    places: Vec<u32>,
    /// The waves of each stage from the third on: as many cosines as half of its length, then as
    /// many sines.
    waves: Vec<f32>,
    /// The values, real and imaginary parts apart: so the processor takes four of them at a time.
    re: Vec<f32>,
    im: Vec<f32>,
}
impl Imdct {
    /// For blocks of `n` samples, a power of two from 16 on.
    pub(super) fn new(n: usize) -> Self {
        let quarter = n / 4;
        let turn = |k: usize| TAU * (k as f64 + 0.125) / n as f64;
        let bits = quarter.trailing_zeros();
        let mut waves = Vec::new();
        let mut half = 4;
        while half < quarter {
            let angle = |k: usize| TAU * k as f64 / (2 * half) as f64;
            waves.extend((0..half).map(|k| angle(k).cos() as f32));
            waves.extend((0..half).map(|k| angle(k).sin() as f32));
            half *= 2;
        }
        Self {
            cos: (0..quarter).map(|k| -turn(k).cos() as f32).collect(),
            sin: (0..quarter).map(|k| -turn(k).sin() as f32).collect(),
            places: (0..quarter as u32)
                .map(|k| k.reverse_bits() >> (32 - bits))
                .collect(),
            waves,
            re: vec![0.; quarter],
            im: vec![0.; quarter],
        }
    }

    fn fourier(&mut self) {
        // The first two stages in one: their waves only change places and signs.
        let fours = self.re.as_chunks_mut::<4>().0.iter_mut();
        for (r, i) in fours.zip(self.im.as_chunks_mut::<4>().0) {
            let (r0, r1, r2, r3) = (r[0] + r[1], r[0] - r[1], r[2] + r[3], r[2] - r[3]);
            let (i0, i1, i2, i3) = (i[0] + i[1], i[0] - i[1], i[2] + i[3], i[2] - i[3]);
            *r = [r0 + r2, r1 - i3, r0 - r2, r1 + i3];
            *i = [i0 + i2, i1 + r3, i0 - i2, i1 - r3];
        }
        let (mut half, mut waves) = (4, &self.waves[..]);
        while half < self.re.len() {
            let (cos, rest) = waves.split_at(half);
            let (sin, rest) = rest.split_at(half);
            let blocks = self.re.chunks_exact_mut(2 * half);
            for (r, i) in blocks.zip(self.im.chunks_exact_mut(2 * half)) {
                let ((r0, r1), (i0, i1)) = (r.split_at_mut(half), i.split_at_mut(half));
                let first = r0.iter_mut().zip(i0);
                let second = r1.iter_mut().zip(i1);
                for (((r0, i0), (r1, i1)), (c, s)) in first.zip(second).zip(cos.iter().zip(sin)) {
                    let re = add_product(*r1 * c, -*i1, *s);
                    let im = add_product(*r1 * s, *i1, *c);
                    (*r1, *i1) = (*r0 - re, *i0 - im);
                    (*r0, *i0) = (*r0 + re, *i0 + im);
                }
            }
            (half, waves) = (2 * half, rest);
        }
    }

    /// The middle half of a block of `n` samples, out of `n / 2` lines: `out[i]` is
    /// `-sum(lines[k] * cos(2 pi / n * (i + n / 2 + 1 / 2) * (k + 1 / 2)))`. The rest of the block is
    /// the same waves backwards.
    pub(super) fn half(&mut self, lines: &[f32], out: &mut [f32]) {
        let quarter = self.re.len();
        let pairs = lines[..2 * quarter].as_chunks::<2>().0;
        let turns = self.cos.iter().zip(&self.sin).zip(&self.places);
        for ((ahead, back), ((c, s), place)) in pairs.iter().zip(pairs.iter().rev()).zip(turns) {
            let (one, two, place) = (ahead[0], back[1], *place as usize);
            self.re[place] = two * c - one * s;
            self.im[place] = two * s + one * c;
        }
        self.fourier();
        // From the middle outwards on both sides at once: each gives the other its second value.
        for k in 0..quarter / 2 {
            let (a, b) = (quarter / 2 - 1 - k, quarter / 2 + k);
            let turned = |i: usize| {
                let (re, im) = (self.re[i], self.im[i]);
                let (c, s) = (self.cos[i], self.sin[i]);
                (im * s - re * c, im * c + re * s)
            };
            let ((a0, b1), (b0, a1)) = (turned(a), turned(b));
            (out[2 * a], out[2 * a + 1]) = (a0, a1);
            (out[2 * b], out[2 * b + 1]) = (b0, b1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_is_what_the_definition_says() {
        for n in [16, 32, 64, 128, 256, 512, 2048, 4096] {
            let mut seed = 7u32;
            let lines: Vec<f32> = (0..n / 2)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    (seed >> 16) as f32 / 65_536. - 0.5
                })
                .collect();
            let mut out = vec![0.; n / 2];
            Imdct::new(n).half(&lines, &mut out);
            for i in (0..n / 2).step_by(n / 16) {
                let at = TAU / n as f64 * (i as f64 + n as f64 / 2. + 0.5);
                let wave = |(k, v): (usize, &f32)| f64::from(*v) * (at * (k as f64 + 0.5)).cos();
                let want = -lines.iter().enumerate().map(wave).sum::<f64>();
                let is = f64::from(out[i]);
                assert!((is - want).abs() < 1e-3, "{n}: {i} is {is}, not {want}");
            }
        }
    }
}
