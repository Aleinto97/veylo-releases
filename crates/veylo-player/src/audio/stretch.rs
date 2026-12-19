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

/// Accumulators of the correlation kernels: independent partial sums break
/// the add dependency chain and let the compiler use full-width SIMD (SSE2,
/// NEON, or AVX2 where the CPU has it).
const LANES: usize = 16;

/// Dot product of two equal-length slices with `LANES` partial sums.
#[inline(always)]
fn dot(a: &[f32], b: &[f32]) -> f32 {
    let n = a.len().min(b.len());
    let (a, b) = (&a[..n], &b[..n]);
    let mut acc = [0.0f32; LANES];
    let (ca, cb) = (a.chunks_exact(LANES), b.chunks_exact(LANES));
    let (ra, rb) = (ca.remainder(), cb.remainder());
    for (x, y) in ca.zip(cb) {
        for i in 0..LANES {
            acc[i] += x[i] * y[i];
        }
    }
    let mut tail = 0.0f32;
    for (x, y) in ra.iter().zip(rb) {
        tail += x * y;
    }
    reduce(&acc) + tail
}

/// Sum of squares with eight partial sums, in f64 (the squares are exact).
#[inline(always)]
fn energy(a: &[f32]) -> f64 {
    let mut acc = [0.0f64; 8];
    let c = a.chunks_exact(8);
    let r = c.remainder();
    for x in c {
        for i in 0..8 {
            acc[i] += f64::from(x[i]) * f64::from(x[i]);
        }
    }
    let mut tail = 0.0;
    for &x in r {
        tail += f64::from(x) * f64::from(x);
    }
    ((acc[0] + acc[4]) + (acc[1] + acc[5])) + ((acc[2] + acc[6]) + (acc[3] + acc[7])) + tail
}

#[inline(always)]
fn reduce(acc: &[f32; LANES]) -> f32 {
    let mut half = [0.0f32; LANES / 2];
    for i in 0..LANES / 2 {
        half[i] = acc[i] + acc[i + LANES / 2];
    }
    let mut quarter = [0.0f32; LANES / 4];
    for i in 0..LANES / 4 {
        quarter[i] = half[i] + half[i + LANES / 4];
    }
    (quarter[0] + quarter[2]) + (quarter[1] + quarter[3])
}

/// Normalised similarity: the correlation over the segment's norm (the
/// template's norm is the same for every candidate).
#[inline(always)]
fn similarity(dot: f32, energy: f64) -> f32 {
    let energy = energy as f32;
    if energy <= f32::EPSILON {
        0.0
    } else {
        dot / energy.sqrt()
    }
}

/// Scores of the `steps + 1` coarse candidates: candidate `k` correlates
/// `template` with `window[COARSE_STEP / 2 * k..]`. Energies slide along the
/// window (add the samples entering, drop those leaving).
#[inline(always)]
fn scan_grid_impl(template: &[f32], window: &[f32], steps: usize, scores: &mut Vec<f32>) {
    const SHIFT: usize = COARSE_STEP / 2;
    let n = template.len();
    scores.clear();
    let mut e = energy(&window[..n]);
    for k in 0..=steps {
        let at = SHIFT * k;
        scores.push(similarity(dot(template, &window[at..at + n]), e));
        if k < steps {
            for i in 0..SHIFT {
                let (gone, came) = (window[at + i], window[at + n + i]);
                e += f64::from(came) * f64::from(came) - f64::from(gone) * f64::from(gone);
            }
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn scan_grid_avx2(template: &[f32], window: &[f32], steps: usize, scores: &mut Vec<f32>) {
    scan_grid_impl(template, window, steps, scores)
}

/// Fills `scores` (reused scratch: the device callback never allocates).
fn scan_grid(template: &[f32], window: &[f32], steps: usize, scores: &mut Vec<f32>) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the CPU supports AVX2 (checked just above).
            return unsafe { scan_grid_avx2(template, window, steps, scores) };
        }
    }
    scan_grid_impl(template, window, steps, scores)
}

/// Streaming WSOLA over interleaved frames of a fixed channel count.
#[derive(Debug, Clone)]
pub struct TimeStretch {
    channels: usize,
    hop: usize,
    seek: usize,
    /// Rising (first) and falling (second) half of a periodic Hann window
    /// of `2 * hop`: `rise[j] + fall[j] == 1`. Repeated per channel
    /// (`[j * channels + c]`) so the overlap-add is a plain element-wise loop.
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
    /// Search scratch, reused every hop: the template and the search window
    /// of the channel sum, every second sample (contiguous, so the
    /// correlation runs on plain slices).
    template: Vec<f32>,
    window: Vec<f32>,
    /// The decimated segment at the nominal position, and the coarse
    /// candidates' scores (search scratch, reused every hop).
    centre_dec: Vec<f32>,
    scores: Vec<f32>,
    /// One output hop, before it is appended to the caller's queue.
    chunk: Vec<f32>,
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
        // Frames the input buffers hold at most: a step at 4x needs the
        // search window and two hops past `4 * hop`, and up to
        // `COMPACT_HOPS` dead hops wait at the front before compaction.
        let work = (2 * seek + (COMPACT_HOPS + 8) * hop) * 2;
        let per_channel = |half: &[f32]| -> Vec<f32> {
            half.iter()
                .flat_map(|&v| std::iter::repeat_n(v, channels))
                .collect()
        };
        Self {
            channels,
            hop,
            seek,
            rise: per_channel(&rise),
            fall: per_channel(&fall),
            // Working size: the search span plus the compaction slack, so
            // the device callback never grows them.
            buf: Vec::with_capacity(work * channels),
            mono: Vec::with_capacity(work),
            start: 0,
            acc: vec![0.0; hop * channels],
            primed: false,
            prev: 0,
            tau: 0.0,
            template: Vec::with_capacity(hop / 2 + 1),
            window: Vec::with_capacity(seek + hop + 2),
            centre_dec: Vec::with_capacity(hop / 2 + 1),
            scores: Vec::with_capacity(seek / 2 + 2),
            chunk: Vec::with_capacity(hop * channels),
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
        let mut left = frames;
        while left > 0 {
            let head = src.as_slices().0;
            let whole = (head.len() / ch).min(left);
            if whole > 0 {
                // Whole frames in the contiguous front part: copy in bulk.
                self.take_frames(&head[..whole * ch]);
                src.drain(..whole * ch);
                left -= whole;
            } else {
                // A frame straddling the ring's seam.
                let mut sum = 0.0;
                for _ in 0..ch {
                    let s = src.pop_front().unwrap_or(0.0);
                    sum += s;
                    self.buf.push(s);
                }
                self.mono.push(sum);
                left -= 1;
            }
        }
    }

    /// Appends whole interleaved frames to the input buffers.
    fn take_frames(&mut self, samples: &[f32]) {
        let ch = self.channels;
        self.buf.extend_from_slice(samples);
        self.mono.reserve(samples.len() / ch);
        match ch {
            1 => self.mono.extend(samples.iter().map(|&s| 0.0 + s)),
            2 => self
                .mono
                .extend(samples.chunks_exact(2).map(|f| 0.0 + f[0] + f[1])),
            _ => self.mono.extend(samples.chunks_exact(ch).map(|f| {
                let mut sum = 0.0;
                for &s in f {
                    sum += s;
                }
                sum
            })),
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

    /// Best segment start in `lo..=hi`, preferring `centre` on ties.
    ///
    /// Coarse pass: every `COARSE_STEP`-th start, correlated on every second
    /// sample. The template and the window are decimated once into
    /// contiguous scratch, so each candidate is one dot product of two plain
    /// slices, and the candidates' energies slide along the window instead of
    /// being summed again. Fine pass: the starts around the coarse winner,
    /// sample-exact.
    fn best_start(&mut self, lo: u64, hi: u64, centre: u64) -> u64 {
        let hop = self.hop;
        let n = hop.div_ceil(2);
        let prev_at = (self.prev - self.start) as usize;
        let lo_at = (lo - self.start) as usize;
        let steps = ((hi - lo) / COARSE_STEP as u64) as usize;
        // Candidate k starts at `lo + COARSE_STEP * k`: its decimated
        // samples are `window[COARSE_STEP / 2 * k..][..n]`.
        let window_len = COARSE_STEP / 2 * steps + n;
        self.template.clear();
        self.template
            .extend(self.mono[prev_at..prev_at + hop].iter().step_by(2).copied());
        self.window.clear();
        self.window.extend(
            self.mono[lo_at..lo_at + 2 * window_len - 1]
                .iter()
                .step_by(2)
                .copied(),
        );
        // The nominal position need not sit on the coarse grid.
        let centre_at = (centre - self.start) as usize;
        self.centre_dec.clear();
        self.centre_dec.extend(
            self.mono[centre_at..centre_at + hop]
                .iter()
                .step_by(2)
                .copied(),
        );
        let mut best = centre;
        let mut best_score = similarity(
            dot(&self.template, &self.centre_dec),
            energy(&self.centre_dec),
        );
        scan_grid(&self.template, &self.window, steps, &mut self.scores);
        // `scores[k]` is candidate k's score; strictly greater wins, so the
        // earliest of equals (and `centre` over all) is kept.
        for (k, &s) in self.scores.iter().enumerate() {
            if s > best_score {
                best = lo + (COARSE_STEP * k) as u64;
                best_score = s;
            }
        }
        let from = best.saturating_sub(COARSE_STEP as u64 - 1).max(lo);
        let to = (best + COARSE_STEP as u64 - 1).min(hi);
        let template = &self.mono[prev_at..prev_at + hop];
        let fine = |p: u64| {
            let at = (p - self.start) as usize;
            let x = &self.mono[at..at + hop];
            similarity(dot(template, x), energy(x))
        };
        let mut found = best;
        let mut found_score = fine(best);
        for p in from..=to {
            let s = fine(p);
            if s > found_score {
                found = p;
                found_score = s;
            }
        }
        found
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
            for ((a, &x), &f) in self
                .acc
                .iter_mut()
                .zip(&self.buf[..hop * ch])
                .zip(&self.fall)
            {
                *a = x * f;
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
        let n = hop * ch;
        self.chunk.clear();
        self.chunk.extend(
            self.acc[..n]
                .iter()
                .zip(&self.buf[at..at + n])
                .zip(&self.rise[..n])
                .map(|((&a, &x), &r)| a + x * r),
        );
        out.extend(self.chunk.iter());
        let tail = at + n;
        for ((a, &x), &f) in self.acc[..n]
            .iter_mut()
            .zip(&self.buf[tail..tail + n])
            .zip(&self.fall[..n])
        {
            *a = x * f;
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
        out.extend(self.buf[at..].iter());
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

    /// The search this one replaced: strided scalar dot products with the
    /// energy summed again for every candidate.
    fn reference_score(mono: &[f32], prev: usize, p: usize, hop: usize, dec: usize) -> f32 {
        let t = &mono[prev..][..hop];
        let x = &mono[p..][..hop];
        let (mut dot, mut energy) = (0.0f32, 0.0f32);
        for j in (0..hop).step_by(dec) {
            dot += t[j] * x[j];
            energy += x[j] * x[j];
        }
        if energy <= f32::EPSILON {
            0.0
        } else {
            dot / energy.sqrt()
        }
    }

    fn reference_best(
        mono: &[f32],
        prev: usize,
        hop: usize,
        lo: usize,
        hi: usize,
        centre: usize,
    ) -> (usize, f32) {
        let mut best = centre;
        let mut best_score = reference_score(mono, prev, centre, hop, 2);
        let mut p = lo;
        while p <= hi {
            let s = reference_score(mono, prev, p, hop, 2);
            if s > best_score {
                best = p;
                best_score = s;
            }
            p += COARSE_STEP;
        }
        let from = best.saturating_sub(COARSE_STEP - 1).max(lo);
        let to = (best + COARSE_STEP - 1).min(hi);
        let mut fine = best;
        let mut fine_score = reference_score(mono, prev, best, hop, 1);
        for p in from..=to {
            let s = reference_score(mono, prev, p, hop, 1);
            if s > fine_score {
                fine = p;
                fine_score = s;
            }
        }
        (fine, fine_score)
    }

    #[test]
    fn search_picks_the_segment_the_scalar_search_did() {
        let mut state = 0x1234_5678u64;
        let mut noise = move || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 40) as f32 / (1u64 << 24) as f32) - 0.5
        };
        // Speech-like: a pitch with harmonics, an envelope and noise.
        let frames = RATE as usize * 3;
        let mono: Vec<f32> = (0..frames)
            .map(|i| {
                let t = i as f64 / f64::from(RATE);
                let env = 0.2 + 0.8 * (0.5 + 0.5 * (std::f64::consts::TAU * 3.1 * t).sin());
                let f0 = 130.0 + 20.0 * (std::f64::consts::TAU * 0.7 * t).sin();
                let tone = (std::f64::consts::TAU * f0 * t).sin() * 0.5
                    + (std::f64::consts::TAU * 2.0 * f0 * t).sin() * 0.3
                    + (std::f64::consts::TAU * 3.0 * f0 * t).sin() * 0.15;
                (tone * env) as f32 + 0.05 * noise()
            })
            .collect();
        let mut ts = TimeStretch::new(1, RATE);
        ts.buf = mono.clone();
        ts.mono = mono.clone();
        let (hop, seek) = (ts.hop, ts.seek);
        let (mut same, mut total) = (0, 0);
        let mut at = seek + 10;
        while at + 2 * hop + seek + 2 * hop + 10 < frames {
            ts.prev = at as u64;
            let centre = at + hop + (total * 37) % 300;
            let lo = centre - seek;
            let hi = centre + seek;
            let got = ts.best_start(lo as u64, hi as u64, centre as u64) as usize;
            let (want, want_score) = reference_best(&mono, at, hop, lo, hi, centre);
            total += 1;
            if got == want {
                same += 1;
            } else {
                // Only a near-tie may differ (summation order).
                let got_score = reference_score(&mono, at, got, hop, 1);
                assert!(
                    (got_score - want_score).abs() <= 1e-3 * want_score.abs().max(1.0),
                    "hop {total}: picked {got} ({got_score}), scalar search {want} ({want_score})"
                );
            }
            at += hop / 2 + 113;
        }
        assert!(total > 80, "{total}");
        assert!(same * 100 >= total * 97, "{same}/{total} identical picks");
    }
}
