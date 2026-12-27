//! Sample rate conversion: a windowed sinc in many positions, as every good
//! converter is. Pulls interleaved frames from a queue, keeps its state from
//! one call to the next (so blocks join without a seam) and allocates nothing
//! after it was made.
//!
//! False tones stay about 80 dB below the sound; it is flat to within half a
//! decibel up to 19 kHz between 44.1 and 48 kHz. At the same rate the input
//! passes through as it is.

use std::collections::VecDeque;
use std::f64::consts::PI;
use std::sync::OnceLock;

/// Input frames an output frame is made of. Towards a lower rate the filter
/// has to cut lower and is as many times longer.
const TAPS: usize = 40;
/// From 192 to 44.1 kHz.
const MOST_TAPS: usize = 176;
/// Positions between two input frames the filter is worked out for; those in
/// between are drawn from the two around them.
const PHASES: usize = 256;
/// Where the filter cuts, against half the lower rate.
const CUT: f64 = 0.965;
/// Shape of the window: false tones 80 dB down.
const KAISER_BETA: f64 = 8.0;

/// Result of one [`Resampler::fill`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillResult {
    /// Output frames written from the start of `out`.
    pub written: usize,
    /// Input frames taken from the source queue.
    pub consumed: usize,
}

/// Modified Bessel function of the first kind, order 0 (Kaiser window).
fn bessel_i0(x: f64) -> f64 {
    let (mut sum, mut term) = (1.0, 1.0);
    let half = x / 2.0;
    for k in 1..40 {
        term *= half / f64::from(k);
        sum += term * term;
        if term * term < sum * 1e-14 {
            break;
        }
    }
    sum
}

/// Half of the window, from its middle to its end.
fn window(at: f64) -> f64 {
    const STEPS: usize = 2048;
    static HALF: OnceLock<Vec<f64>> = OnceLock::new();
    let half = HALF.get_or_init(|| {
        (0..=STEPS + 1)
            .map(|i| {
                let r = (i as f64 / STEPS as f64).min(1.0);
                bessel_i0(KAISER_BETA * (1.0 - r * r).sqrt()) / bessel_i0(KAISER_BETA)
            })
            .collect()
    });
    let p = at.abs().min(1.0) * STEPS as f64;
    let i = p as usize;
    half[i] + (half[i + 1] - half[i]) * (p - i as f64)
}

/// Streaming resampler pulling interleaved frames from a queue. The ratio
/// (`step` = input frames per output frame) may change between calls.
#[derive(Debug, Clone)]
pub struct Resampler {
    channels: usize,
    /// What the filter was made for (0: not made yet).
    step: f64,
    taps: usize,
    /// [`PHASES`] + 1 positions of `taps` coefficients.
    filter: Vec<f32>,
    /// Per channel a ring of [`MOST_TAPS`] input samples, written twice, so
    /// the last ones are always in one piece.
    history: Vec<f32>,
    newest: usize,
    /// Position of the next output frame after the first of the two input
    /// frames in the middle of the filter.
    frac: f64,
    /// The history holds the input: the rate was converted since the start.
    running: bool,
}

impl Resampler {
    pub fn new(channels: usize) -> Self {
        assert!(channels > 0, "channel count must be non-zero");
        window(0.0);
        Self {
            channels,
            step: 0.0,
            taps: 0,
            filter: vec![0.0; (PHASES + 1) * MOST_TAPS],
            history: vec![0.0; channels * 2 * MOST_TAPS],
            newest: 0,
            frac: 0.0,
            running: false,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Forget all history (e.g. after a seek).
    pub fn reset(&mut self) {
        self.running = false;
        self.frac = 0.0;
    }

    /// Input frames between the next output frame and the queue head: the
    /// next output sample sits this many frames *before* the first queued one.
    pub fn lag_frames(&self) -> f64 {
        if self.running {
            (self.taps / 2 + 1) as f64 - self.frac
        } else {
            0.0
        }
    }

    /// Makes the filter for `step`, unless it is made for one within 0.2%.
    fn design(&mut self, step: f64) {
        if (step - self.step).abs() <= self.step * 0.002 {
            return;
        }
        let down = step.max(1.0);
        // (Whole eights, and an even number, around a middle.)
        let taps = ((TAPS as f64 * down / 8.0).ceil() as usize * 8).min(MOST_TAPS);
        let half = (taps / 2) as f64;
        // In turns of a sine per input frame, times two.
        let cut = CUT / down;
        for phase in 0..=PHASES {
            let row = &mut self.filter[phase * taps..(phase + 1) * taps];
            // How far the first tap is from the output's place. The sines of
            // equal steps follow from each other.
            let first = -(half - 1.0) - phase as f64 / PHASES as f64;
            let (mut sin, mut before) =
                ((PI * cut * first).sin(), (PI * cut * (first - 1.0)).sin());
            let twice = 2.0 * (PI * cut).cos();
            let mut sum = 0.0;
            for (n, h) in row.iter_mut().enumerate() {
                let d = first + n as f64;
                let sinc = if d.abs() < 1e-9 { cut } else { sin / (PI * d) };
                let value = sinc * window(d / half);
                sum += value;
                *h = value as f32;
                (sin, before) = (twice * sin - before, sin);
            }
            for h in row {
                *h = (f64::from(*h) / sum) as f32;
            }
        }
        // Another length has its middle elsewhere.
        if taps != self.taps {
            self.reset();
        }
        (self.taps, self.step) = (taps, step);
    }

    /// Takes one input frame into the history.
    fn load(&mut self, src: &mut VecDeque<f32>) {
        self.newest = (self.newest + 1) % MOST_TAPS;
        for ring in self.history.chunks_exact_mut(2 * MOST_TAPS) {
            let sample = src.pop_front().unwrap_or(0.0);
            ring[self.newest] = sample;
            ring[self.newest + MOST_TAPS] = sample;
        }
    }

    /// Fill `out` (interleaved, `channels` wide) from `src`, advancing `step`
    /// input frames per output frame. Stops early when `src` runs dry; the
    /// rest of `out` is left untouched. Nothing is taken before there is
    /// enough for a first frame.
    pub fn fill(&mut self, src: &mut VecDeque<f32>, out: &mut [f32], step: f64) -> FillResult {
        let ch = self.channels;
        let step = if step.is_finite() && step > 0.0 {
            step
        } else {
            1.0
        };
        let total = out.len() / ch;
        if step == 1.0 && !self.running {
            let frames = total.min(src.len() / ch);
            let samples = frames * ch;
            let (a, b) = src.as_slices();
            let first = samples.min(a.len());
            out[..first].copy_from_slice(&a[..first]);
            out[first..samples].copy_from_slice(&b[..samples - first]);
            src.drain(..samples);
            return FillResult {
                written: frames,
                consumed: frames,
            };
        }
        self.design(step);
        let (mut written, mut consumed) = (0, 0);
        if !self.running {
            // The first output frame is the first input frame.
            let ahead = self.taps / 2 + 1;
            if total == 0 || src.len() < ahead * ch {
                return FillResult { written, consumed };
            }
            for (ring, &first) in self.history.chunks_exact_mut(2 * MOST_TAPS).zip(src.iter()) {
                ring.fill(first);
            }
            for _ in 0..ahead {
                self.load(src);
            }
            consumed = ahead;
            self.frac = 0.0;
            self.running = true;
        }
        let taps = self.taps;
        for frame in out.chunks_exact_mut(ch) {
            while self.frac >= 1.0 {
                if src.len() < ch {
                    return FillResult { written, consumed };
                }
                self.load(src);
                consumed += 1;
                self.frac -= 1.0;
            }
            let place = self.frac * PHASES as f64;
            let phase = place as usize;
            let part = (place - phase as f64) as f32;
            let rows = &self.filter[phase * taps..(phase + 2) * taps];
            let (this, next) = rows.split_at(taps);
            let mut filter = [0.0f32; MOST_TAPS];
            for ((h, a), b) in filter.iter_mut().zip(this).zip(next) {
                *h = a + (b - a) * part;
            }
            let from = self.newest + MOST_TAPS + 1 - taps;
            for (out, ring) in frame
                .iter_mut()
                .zip(self.history.chunks_exact(2 * MOST_TAPS))
            {
                *out = dot(&filter[..taps], &ring[from..from + taps]);
            }
            self.frac += step;
            written += 1;
        }
        FillResult { written, consumed }
    }
}

/// The sum of the products, eight at a time.
#[inline(always)]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let mut sums = [0.0f32; 8];
    for (a, b) in a.chunks_exact(8).zip(b.chunks_exact(8)) {
        for ((sum, a), b) in sums.iter_mut().zip(a).zip(b) {
            *sum += a * b;
        }
    }
    sums.iter().sum()
}

/// Sample-rate conversion of pushed blocks (a track whose rate differs from
/// the output stream's, e.g. after switching tracks), without a seam between
/// them. A trailing partial frame of a block is ignored.
#[derive(Debug, Clone)]
pub struct RateConverter {
    from: u32,
    to: u32,
    resampler: Resampler,
    pending: VecDeque<f32>,
}

impl RateConverter {
    /// `channels`, `from` and `to` must be non-zero.
    pub fn new(channels: usize, from: u32, to: u32) -> Self {
        assert!(from > 0 && to > 0, "sample rates must be non-zero");
        Self {
            from,
            to,
            resampler: Resampler::new(channels),
            pending: VecDeque::new(),
        }
    }

    /// Converts `channels` interleaved channels from `from` Hz to `to` Hz.
    pub fn matches(&self, channels: usize, from: u32, to: u32) -> bool {
        self.resampler.channels() == channels && self.from == from && self.to == to
    }

    /// Convert `input` and append everything that can be produced so far
    /// to `out`.
    pub fn process_into(&mut self, input: &[f32], out: &mut Vec<f32>) {
        let ch = self.resampler.channels();
        let whole = input.len() / ch * ch;
        self.pending.extend(input[..whole].iter().copied());
        let step = f64::from(self.from) / f64::from(self.to);
        loop {
            let frames = self.pending.len() / ch + 4;
            let room = (frames as f64 / step).ceil() as usize + 2;
            let base = out.len();
            out.resize(base + room * ch, 0.0);
            let r = self
                .resampler
                .fill(&mut self.pending, &mut out[base..], step);
            out.truncate(base + r.written * ch);
            if r.written < room {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn queue(v: &[f32]) -> VecDeque<f32> {
        v.iter().copied().collect()
    }

    fn sine(freq: f64, rate: f64, frames: usize) -> Vec<f32> {
        let w = 2.0 * PI * freq / rate;
        (0..frames).map(|i| (w * i as f64).sin() as f32).collect()
    }

    fn convert(input: &[f32], from: f64, to: f64) -> Vec<f32> {
        let mut out = vec![0.0; (input.len() as f64 * to / from) as usize + 8];
        let r = Resampler::new(1).fill(&mut queue(input), &mut out, from / to);
        out.truncate(r.written);
        out
    }

    /// Level of `freq` in the middle of `samples`, in dB against full scale.
    fn level(samples: &[f32], freq: f64, rate: f64) -> f64 {
        let body = &samples[400..samples.len() - 400];
        let n = body.len() as f64;
        let (mut re, mut im, mut all) = (0.0, 0.0, 0.0);
        for (i, &s) in body.iter().enumerate() {
            // (A window: a strong tone nearby must not leak in.)
            let w = 0.355_768 - 0.487_396 * (2.0 * PI * i as f64 / n).cos()
                + 0.144_232 * (4.0 * PI * i as f64 / n).cos()
                - 0.012_604 * (6.0 * PI * i as f64 / n).cos();
            let angle = 2.0 * PI * freq / rate * i as f64;
            re += f64::from(s) * w * angle.cos();
            im += f64::from(s) * w * angle.sin();
            all += w;
        }
        20.0 * (2.0 * (re * re + im * im).sqrt() / all).max(1e-12).log10()
    }

    #[test]
    fn the_same_rate_passes_through_in_any_pieces() {
        for ch in [1usize, 2, 6] {
            let input: Vec<f32> = (0..997 * ch).map(|i| (i as f32 * 0.37).sin()).collect();
            let mut r = Resampler::new(ch);
            // (Small, so that the ring's seam moves through the data.)
            let mut src: VecDeque<f32> = VecDeque::with_capacity(16);
            let mut rest = input.as_slice();
            let mut got = Vec::new();
            for want in [1usize, 3, 7, 64, 5, 129, 2].into_iter().cycle() {
                let (now, later) = rest.split_at((want * 3 * ch).min(rest.len()));
                src.extend(now);
                rest = later;
                let mut out = vec![0.0f32; want * ch];
                let res = r.fill(&mut src, &mut out, 1.0);
                assert_eq!(res.written, res.consumed);
                assert_eq!(r.lag_frames(), 0.0);
                got.extend_from_slice(&out[..res.written * ch]);
                if res.written == 0 {
                    break;
                }
            }
            assert_eq!(got, input);
        }
    }

    /// 10 kHz on a Mac at 44.1 kHz had one at 6.1 kHz beside it, 29 dB down.
    #[test]
    fn no_false_tones_beside_the_sound() {
        for (from, to) in [
            (48_000.0, 44_100.0),
            (44_100.0, 48_000.0),
            (24_000.0, 48_000.0),
        ] {
            for freq in [1000.0, 5000.0, 10_000.0, 15_000.0, 18_000.0] {
                if freq > 0.41 * from {
                    continue;
                }
                let out = convert(&sine(freq, from, 24_000), from, to);
                let own = level(&out, freq, to);
                assert!(own.abs() < 0.5, "{from} to {to}: {freq} Hz at {own:.2} dB");
                // Where the converter's own images would be heard.
                for image in 1..=3 {
                    let at = (freq - f64::from(image) * from).abs() % to;
                    let at = at.min(to - at);
                    if (at - freq).abs() < 50.0 {
                        continue;
                    }
                    let false_tone = level(&out, at, to);
                    assert!(
                        false_tone < -75.0,
                        "{from} to {to}: {freq} Hz gives {at:.0} Hz at {false_tone:.1} dB"
                    );
                }
            }
        }
    }

    #[test]
    fn what_the_lower_rate_cannot_carry_is_gone() {
        // 96 kHz onto 48 kHz: a 30 kHz tone would fold back to 18 kHz.
        let out = convert(&sine(30_000.0, 96_000.0, 24_000), 96_000.0, 48_000.0);
        assert!(level(&out, 18_000.0, 48_000.0) < -75.0);
        let out = convert(&sine(18_000.0, 96_000.0, 24_000), 96_000.0, 48_000.0);
        assert!(level(&out, 18_000.0, 48_000.0).abs() < 0.5);
        // As far as it goes.
        let out = convert(&sine(60_000.0, 192_000.0, 48_000), 192_000.0, 44_100.0);
        assert!(out.iter().skip(400).all(|s| s.abs() < 1e-3));
        let out = convert(&sine(1000.0, 192_000.0, 48_000), 192_000.0, 44_100.0);
        assert!(level(&out, 1000.0, 44_100.0).abs() < 0.1);
    }

    #[test]
    fn a_tone_keeps_its_place_in_time() {
        for (from, to) in [
            (48_000.0, 44_100.0),
            (44_100.0, 48_000.0),
            (96_000.0, 48_000.0),
        ] {
            let out = convert(&sine(700.0, from, 6000), from, to);
            for (n, s) in out.iter().enumerate().skip(40) {
                let want = (2.0 * PI * 700.0 * n as f64 / to).sin();
                assert!((f64::from(*s) - want).abs() < 1e-3, "{n}: {s} {want}");
            }
        }
    }

    #[test]
    fn blocks_join_without_a_seam() {
        for step in [48.0 / 44.1, 44.1 / 48.0, 2.0] {
            let input = sine(440.0, 48_000.0, 4000);
            let mut whole = vec![0.0; 8000];
            let r = Resampler::new(1).fill(&mut queue(&input), &mut whole, step);
            // The same pushed in chunks and pulled in odd-sized pieces.
            let mut split = Resampler::new(1);
            let (mut src, mut got, mut taken) = (VecDeque::new(), Vec::new(), 0);
            for chunk in input.chunks(137) {
                src.extend(chunk);
                loop {
                    let mut piece = [0.0; 61];
                    let r = split.fill(&mut src, &mut piece, step);
                    got.extend_from_slice(&piece[..r.written]);
                    taken += r.consumed;
                    if r.written < 61 {
                        break;
                    }
                }
            }
            assert_eq!((got.len(), taken), (r.written, r.consumed));
            assert_eq!(got, whole[..r.written]);
            // Output frame n belongs at n steps of input.
            let place = got.len() as f64 * step;
            assert!((taken as f64 - split.lag_frames() - place).abs() < 1e-6);
        }
    }

    #[test]
    fn nothing_is_taken_before_there_is_enough() {
        let mut r = Resampler::new(2);
        let mut src = queue(&[1.0; 20]);
        let mut out = vec![9.0; 8];
        let nothing = FillResult {
            written: 0,
            consumed: 0,
        };
        assert_eq!(r.fill(&mut src, &mut out, 0.9), nothing);
        assert_eq!((src.len(), &out[..]), (20, &[9.0; 8][..]));
        assert_eq!(r.fill(&mut src, &mut [], 0.9), nothing);
        src.extend([1.0; 80]);
        let got = r.fill(&mut src, &mut out, 0.9);
        assert_eq!(got.written, 4);
        assert!(got.consumed > TAPS / 2);
        assert!((r.lag_frames() - (got.consumed as f64 - 4.0 * 0.9)).abs() < 1e-9);
        // A level that stands stays what it is.
        assert!(out.iter().all(|s| (s - 1.0).abs() < 1e-6), "{out:?}");
        r.reset();
        assert_eq!(r.lag_frames(), 0.0);
        // Garbage step falls back to 1.0 rather than looping forever.
        assert_eq!(r.fill(&mut src, &mut out, f64::NAN).written, 4);
    }

    #[test]
    fn pushed_blocks_are_converted_without_a_seam() {
        // A 1 kHz sine at 44.1 kHz pushed in odd-sized blocks onto 48 kHz.
        let (from, to) = (44_100u32, 48_000u32);
        let input: Vec<f32> = sine(1000.0, f64::from(from), from as usize / 4)
            .into_iter()
            .flat_map(|s| [s, -s])
            .collect();
        let mut conv = RateConverter::new(2, from, to);
        assert!(conv.matches(2, from, to) && !conv.matches(1, from, to));
        let mut out = Vec::new();
        for block in input.chunks(2 * 1_021) {
            conv.process_into(block, &mut out);
        }
        // A partial frame is ignored, not mis-aligned.
        conv.process_into(&[0.3], &mut out);
        let want = input.len() / 2 * to as usize / from as usize;
        assert!(want - out.len() / 2 <= TAPS, "{} vs {want}", out.len() / 2);
        for (n, f) in out.chunks_exact(2).enumerate().skip(40) {
            let ideal = (2.0 * PI * 1000.0 * n as f64 / f64::from(to)).sin() as f32;
            let off = (f[0] - ideal).abs().max((f[1] + ideal).abs());
            assert!(off < 1e-3, "{n}: {off}");
        }
    }
}
