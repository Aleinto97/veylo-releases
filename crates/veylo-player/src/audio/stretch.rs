//! Pitch-preserving playback speed: a streaming WSOLA (Waveform Similarity
//! Overlap-Add) time-stretcher.
//!
//! Output is built from Hann-windowed segments of the input, `hop` frames
//! apart, overlapping by half (the two halves of a periodic Hann window sum
//! to exactly 1). The segments are taken `hop * speed` input frames apart,
//! so the output plays `speed` times faster at the original pitch. Each
//! segment may slide up to `seek` frames from its nominal position: the
//! offset whose waveform best matches the natural continuation of the
//! previous segment (normalised cross-correlation on the channel sum, a
//! coarse decimated pass refined sample-exactly) is used, so the overlap-add
//! stays phase-coherent and speech and music play without echo or warble.
//!
//! Latency is one hop plus the search window (~25 ms). Nothing allocates
//! once the buffers have grown to their working size.

use std::collections::VecDeque;

/// Speeds within this distance of 1.0 bypass the stretcher entirely.
pub const BYPASS_TOLERANCE: f64 = 0.005;
/// Slowest speed the stretcher is used for.
pub const MIN_SPEED: f64 = 0.25;
/// Fastest speed the stretcher is used for.
pub const MAX_SPEED: f64 = 4.0;

/// Hop (half the Hann window) in seconds.
const HOP_SECS: f64 = 0.015;
/// Largest segment shift searched either way, in seconds (covers a period
/// of anything down to 100 Hz).
const SEEK_SECS: f64 = 0.010;
/// Lag step (and sample decimation of 2) of the coarse search pass.
const COARSE_STEP: usize = 4;
/// Compact the input buffer once this many hops are dead at its front.
const COMPACT_HOPS: usize = 8;

/// Whether `speed` plays without time-stretching.
pub fn is_unity(speed: f64) -> bool {
    !speed.is_finite() || (speed - 1.0).abs() < BYPASS_TOLERANCE
}

/// Streaming WSOLA over interleaved frames of a fixed channel count.
#[derive(Debug, Clone)]
pub struct TimeStretch {
    channels: usize,
    hop: usize,
    seek: usize,
    /// Rising (first) and falling (second) half of a periodic Hann window
    /// of `2 * hop`: `rise[j] + fall[j] == 1`.
    rise: Vec<f32>,
    fall: Vec<f32>,
    /// Input frames (interleaved) from absolute frame `start` on.
    buf: Vec<f32>,
    /// Channel sum of `buf`, one value per frame, for the similarity search.
    mono: Vec<f32>,
    start: u64,
    /// The previous segment's falling half, still to be overlapped.
    acc: Vec<f32>,
    primed: bool,
    /// Absolute frame the falling half in `acc` continues from (its natural
    /// continuation, and the template the next segment is matched to).
    prev: u64,
    /// Nominal (unshifted) input position of the last placed segment.
    tau: f64,
}

impl TimeStretch {
    /// A stretcher for `channels` interleaved channels at `sample_rate` Hz.
    pub fn new(channels: usize, sample_rate: u32) -> Self {
        assert!(channels > 0, "channel count must be non-zero");
        let rate = f64::from(sample_rate.max(8_000));
        let hop = ((rate * HOP_SECS).round() as usize).max(16);
        let seek = ((rate * SEEK_SECS).round() as usize).max(COARSE_STEP);
        let n = (2 * hop) as f64;
        let w = |i: usize| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / n).cos()) as f32;
        let rise: Vec<f32> = (0..hop).map(w).collect();
        // Exactly complementary, so a constant passes through unchanged.
        let fall: Vec<f32> = rise.iter().map(|r| 1.0 - r).collect();
        Self {
            channels,
            hop,
            seek,
            rise,
            fall,
            buf: Vec::new(),
            mono: Vec::new(),
            start: 0,
            acc: vec![0.0; hop * channels],
            primed: false,
            prev: 0,
            tau: 0.0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Output frames produced per stretch step.
    pub fn hop(&self) -> usize {
        self.hop
    }

    /// Forget everything (seek, or after a drain).
    pub fn reset(&mut self) {
        self.buf.clear();
        self.mono.clear();
        self.start = 0;
        self.primed = false;
        self.prev = 0;
        self.tau = 0.0;
    }

    /// Holding input that has not been played yet.
    pub fn is_active(&self) -> bool {
        self.primed || !self.mono.is_empty()
    }

    fn end(&self) -> u64 {
        self.start + self.mono.len() as u64
    }

    /// Input (media) frames taken in but not yet represented by output: the
    /// stretcher's contribution to the output latency and the buffer level.
    pub fn held_frames(&self) -> f64 {
        let end = self.end() as f64;
        if self.primed {
            (end - (self.tau + self.hop as f64)).max(0.0)
        } else {
            self.mono.len() as f64
        }
    }

    fn pull(&mut self, src: &mut VecDeque<f32>, frames: usize) {
        let ch = self.channels;
        for _ in 0..frames {
            let mut sum = 0.0;
            for _ in 0..ch {
                let s = src.pop_front().unwrap_or(0.0);
                sum += s;
                self.buf.push(s);
            }
            self.mono.push(sum);
        }
    }

    /// Input frames still missing before the next step can run.
    fn frames_needed(&self, speed: f64) -> usize {
        let end = self.end() as i64;
        let want = if self.primed {
            let centre = (self.tau + self.hop as f64 * speed).floor() as i64;
            centre + (self.seek + 2 * self.hop) as i64
        } else {
            // Priming takes one hop; the first step its window and search.
            let start = self.start as i64;
            let centre = (start + ((speed - 1.0) * self.hop as f64).floor() as i64).max(start);
            centre + (self.seek + 2 * self.hop) as i64
        };
        (want - end).max(1) as usize
    }

    /// Normalised similarity of the segment at `p` to the template at
    /// `prev`, every `dec`-th sample.
    fn score(&self, p: u64, dec: usize) -> f32 {
        let t = &self.mono[(self.prev - self.start) as usize..][..self.hop];
        let x = &self.mono[(p - self.start) as usize..][..self.hop];
        let (mut dot, mut energy) = (0.0f32, 0.0f32);
        for j in (0..self.hop).step_by(dec) {
            dot += t[j] * x[j];
            energy += x[j] * x[j];
        }
        if energy <= f32::EPSILON {
            0.0
        } else {
            dot / energy.sqrt()
        }
    }

    /// Best segment start in `lo..=hi`, preferring `centre` on ties.
    fn best_start(&self, lo: u64, hi: u64, centre: u64) -> u64 {
        let mut best = centre;
        let mut best_score = self.score(centre, 2);
        let mut p = lo;
        while p <= hi {
            let s = self.score(p, 2);
            if s > best_score {
                best = p;
                best_score = s;
            }
            p += COARSE_STEP as u64;
        }
        let from = best.saturating_sub(COARSE_STEP as u64 - 1).max(lo);
        let to = (best + COARSE_STEP as u64 - 1).min(hi);
        let mut fine = best;
        let mut fine_score = self.score(best, 1);
        for p in from..=to {
            let s = self.score(p, 1);
            if s > fine_score {
                fine = p;
                fine_score = s;
            }
        }
        fine
    }

    /// One WSOLA step: append `hop` frames to `out`. `false` (nothing done)
    /// when more input is needed first.
    fn step(&mut self, speed: f64, out: &mut VecDeque<f32>) -> bool {
        let (ch, hop) = (self.channels, self.hop);
        if !self.primed {
            if self.mono.len() < hop {
                return false;
            }
            // Pretend a segment ended just before the first frame: its
            // falling half is the input itself, so output starts at full
            // level and continues the audio already played seamlessly.
            for (j, f) in self.fall.iter().enumerate() {
                for c in 0..ch {
                    self.acc[j * ch + c] = self.buf[j * ch + c] * f;
                }
            }
            self.prev = self.start;
            self.tau = self.start as f64 - hop as f64;
            self.primed = true;
        }
        let tau = self.tau + hop as f64 * speed;
        let centre = tau.floor().max(self.start as f64) as u64;
        let hi = centre + self.seek as u64;
        if hi + 2 * hop as u64 > self.end() {
            return false;
        }
        let lo = centre.saturating_sub(self.seek as u64).max(self.start);
        let p = self.best_start(lo, hi, centre);
        let at = (p - self.start) as usize * ch;
        for j in 0..hop {
            let r = self.rise[j];
            for c in 0..ch {
                let i = j * ch + c;
                out.push_back(self.acc[i] + self.buf[at + i] * r);
            }
        }
        let tail = at + hop * ch;
        for j in 0..hop {
            let f = self.fall[j];
            for c in 0..ch {
                let i = j * ch + c;
                self.acc[i] = self.buf[tail + i] * f;
            }
        }
        self.prev = p + hop as u64;
        self.tau = tau;
        // Everything before the next search window and template is dead.
        let keep = (self.tau.floor() as i64 - self.seek as i64)
            .max(self.start as i64)
            .min(self.prev as i64) as u64;
        let dead = (keep - self.start) as usize;
        if dead >= COMPACT_HOPS * hop {
            self.buf.drain(..dead * ch);
            self.mono.drain(..dead);
            self.start = keep;
        }
        true
    }

    /// Append at least `want` output frames to `out` (in whole hops), taking
    /// input from `src` as needed. Returns the input frames taken; stops
    /// early when `src` runs dry.
    pub fn process(
        &mut self,
        src: &mut VecDeque<f32>,
        out: &mut VecDeque<f32>,
        speed: f64,
        want: usize,
    ) -> usize {
        let speed = if speed.is_finite() {
            speed.clamp(MIN_SPEED, MAX_SPEED)
        } else {
            1.0
        };
        let mut taken = 0;
        let mut produced = 0;
        while produced < want {
            if self.step(speed, out) {
                produced += self.hop;
                continue;
            }
            let n = self.frames_needed(speed).min(src.len() / self.channels);
            if n == 0 {
                break;
            }
            self.pull(src, n);
            taken += n;
        }
        taken
    }

    /// Hand everything held to `out` unstretched and reset. The pending
    /// falling half plus the input it continues from is exactly that input
    /// (the window halves sum to 1), so this is seamless. Returns the
    /// frames appended.
    pub fn drain(&mut self, out: &mut VecDeque<f32>) -> usize {
        let from = if self.primed { self.prev } else { self.start };
        let at = ((from - self.start) as usize * self.channels).min(self.buf.len());
        out.extend(self.buf[at..].iter().copied());
        let n = (self.buf.len() - at) / self.channels;
        self.reset();
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn stereo_sine(freq: f64, frames: usize) -> Vec<f32> {
        let w = std::f64::consts::TAU * freq / f64::from(RATE);
        (0..frames)
            .flat_map(|i| {
                let s = (0.5 * (w * i as f64).sin()) as f32;
                [s, s]
            })
            .collect()
    }

    /// Stretch `input` completely (fed in uneven chunks) and drain. Also
    /// returns the stretched frames before the drain and the input frames
    /// they stand for.
    fn stretch(input: &[f32], speed: f64) -> (Vec<f32>, usize, usize, f64) {
        let mut ts = TimeStretch::new(2, RATE);
        let mut src = VecDeque::new();
        let mut out = VecDeque::new();
        let mut taken = 0;
        for chunk in input.chunks(2 * 997) {
            src.extend(chunk.iter().copied());
            taken += ts.process(&mut src, &mut out, speed, usize::MAX);
        }
        assert!(src.len() < 2, "all input taken");
        taken += src.len() / 2;
        let stretched = out.len() / 2;
        let represented = taken as f64 - ts.held_frames();
        ts.drain(&mut out);
        assert!(!ts.is_active());
        (out.into_iter().collect(), taken, stretched, represented)
    }

    /// Frequency from rising zero crossings of the left channel.
    fn frequency(stereo: &[f32]) -> f64 {
        let left: Vec<f32> = stereo.iter().step_by(2).copied().collect();
        let ups: Vec<usize> = left
            .windows(2)
            .enumerate()
            .filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0)
            .map(|(i, _)| i)
            .collect();
        let (first, last) = (ups[0], ups[ups.len() - 1]);
        (ups.len() - 1) as f64 * f64::from(RATE) / (last - first) as f64
    }

    #[test]
    fn stretch_scales_length_and_keeps_pitch() {
        let frames = RATE as usize * 2;
        let input = stereo_sine(440.0, frames);
        for speed in [0.5, 1.5, 2.0, 0.25, 4.0] {
            let (out, taken, stretched, represented) = stretch(&input, speed);
            assert_eq!(taken, frames);
            // The stretched part is exactly 1/speed of the media it covers
            // (the accounting the output latency and buffer level use).
            let want = represented / speed;
            assert!(
                (stretched as f64 - want).abs() <= 1.0,
                "{speed}x: {stretched} frames for {represented} media frames"
            );
            // In all: 1/speed of the input, except that the last search
            // window and segment held at the end drain unstretched.
            let ts = TimeStretch::new(2, RATE);
            let held = (ts.seek + 2 * ts.hop) as f64 + ts.hop as f64 * speed;
            let slack = held * (1.0 / speed - 1.0).abs() + ts.seek as f64 + 1.0;
            let got = (out.len() / 2) as f64;
            let ideal = frames as f64 / speed;
            assert!(
                (got - ideal).abs() <= slack,
                "{speed}x: {got} frames, want ~{ideal} (+-{slack})"
            );
            let f = frequency(&out);
            assert!((f - 440.0).abs() < 440.0 * 0.02, "{speed}x: {f} Hz");
            // Phase-coherent overlap: no clicks. A 440 Hz sine at 0.5 moves
            // at most 0.029 per sample; allow a little search slack.
            let max_step = out
                .chunks_exact(2)
                .collect::<Vec<_>>()
                .windows(2)
                .map(|w| (w[1][0] - w[0][0]).abs())
                .fold(0.0f32, f32::max);
            assert!(max_step < 0.045, "{speed}x: jump {max_step}");
            // Level is kept (no comb-filter dips).
            let peak = out.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!((peak - 0.5).abs() < 0.03, "{speed}x: peak {peak}");
        }
    }

    #[test]
    fn stretch_keeps_constants_and_channels_apart() {
        let mut ts = TimeStretch::new(2, RATE);
        let input: Vec<f32> = (0..RATE as usize / 2).flat_map(|_| [0.25, -0.5]).collect();
        let mut src: VecDeque<f32> = input.iter().copied().collect();
        let mut out = VecDeque::new();
        ts.process(&mut src, &mut out, 1.7, 4_800);
        assert!(out.len() / 2 >= 4_800);
        for f in out.iter().copied().collect::<Vec<_>>().chunks_exact(2) {
            assert!(
                (f[0] - 0.25).abs() < 1e-6 && (f[1] + 0.5).abs() < 1e-6,
                "{f:?}"
            );
        }
        assert!(ts.held_frames() > 0.0);
        ts.reset();
        assert!(!ts.is_active());
        assert_eq!(ts.held_frames(), 0.0);
    }

    #[test]
    fn drain_is_a_seamless_continuation() {
        // Stretch a ramp-free sine for a while, then drain: the drained
        // input continues the stretched output without a jump.
        let input = stereo_sine(220.0, RATE as usize / 2);
        let mut ts = TimeStretch::new(2, RATE);
        let mut src: VecDeque<f32> = input.iter().copied().collect();
        let mut out = VecDeque::new();
        ts.process(&mut src, &mut out, 1.3, 3_000);
        let stretched = out.len() / 2;
        ts.drain(&mut out);
        let v: Vec<f32> = out.iter().step_by(2).copied().collect();
        let around = &v[stretched - 8..stretched + 8];
        let max_step = around
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0f32, f32::max);
        assert!(max_step < 0.02, "jump at the drain boundary: {max_step}");
    }

    #[test]
    fn bypass_tolerance() {
        assert!(is_unity(1.0));
        assert!(is_unity(1.004));
        assert!(is_unity(0.996));
        assert!(is_unity(f64::NAN));
        assert!(!is_unity(1.01));
        assert!(!is_unity(0.5));
    }

    #[test]
    fn short_input_is_held_then_drained() {
        let mut ts = TimeStretch::new(1, RATE);
        let mut src: VecDeque<f32> = (0..100).map(|i| i as f32).collect();
        let mut out = VecDeque::new();
        assert_eq!(ts.process(&mut src, &mut out, 2.0, 10), 100);
        assert!(out.is_empty());
        assert_eq!(ts.held_frames(), 100.0);
        assert_eq!(ts.drain(&mut out), 100);
        assert_eq!(
            out.iter().copied().collect::<Vec<_>>(),
            (0..100).map(|i| i as f32).collect::<Vec<_>>()
        );
    }
}
