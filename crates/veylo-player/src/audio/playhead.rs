//! A smoothed device playhead for outputs that report presentation
//! timestamps (Android's AAudio `getTimestamp`).
//!
//! A timestamp says "frame F was (or will be) presented at monotonic time
//! T". Raw timestamps jitter: the HAL updates the position once per mixer
//! period (5-80 ms) and stamps it with the time it answered, or a period
//! late. A latency computed from each raw timestamp swings by that much, and
//! every swing past the master clock's jitter window
//! (`sync::AUDIO_JITTER_SECS`, 15 ms) stepped the clock, so the video
//! presenter saw pictures jump between early and late.
//!
//! The device consumes frames at its nominal rate against
//! `CLOCK_MONOTONIC` (crystal drift is a few ppm), so its playhead is a
//! line, `frame = offset + rate * t`, and only `offset` is unknown. Each
//! timestamp measures `offset`; [`Playhead`] averages the measurements
//! (evenly while warming up, then an exponential average that tracks drift),
//! ignores isolated outliers, and accepts a real step (an underrun stall, a
//! route change behind the stream's back) once several timestamps in a row
//! agree on it, as one adjustment.
//!
//! [`LatencyTracker`] turns the line and the stream's frame counters into
//! the latency the output reports with each chunk it renders.

/// Share of a timestamp's error folded into the estimate once warmed up:
/// about a 20-timestamp time constant (0.4 s at 20 ms writes), which cuts
/// a period's uniform jitter to a few percent of it while following drift.
const GAIN: f64 = 0.05;
/// Most one timestamp may move the estimate (seconds), outside a confirmed
/// step: the latency then never changes between two writes by more than a
/// fraction of the clock's 15 ms jitter window, even while warming up from
/// one stale first timestamp.
const MAX_CORRECTION_SECS: f64 = 0.004;
/// Errors below this are always treated as jitter (seconds).
const MIN_STEP_SECS: f64 = 0.030;
/// Errors above this are never treated as jitter (seconds).
const MAX_STEP_SECS: f64 = 0.150;
/// Outlier threshold in mean absolute errors, between the two bounds above:
/// a device with coarse timestamps gets a wider jitter band.
const STEP_DEVIATIONS: f64 = 4.0;
/// Mean absolute error assumed before any was measured (seconds).
const INITIAL_DEVIATION_SECS: f64 = 0.005;
/// Consecutive outliers agreeing with each other that confirm a real step.
const STEP_CONFIRM: u32 = 4;
/// Latency above this is treated as bogus and clamped.
const MAX_LATENCY_SECS: f64 = 2.0;
/// Output pipeline latency assumed past the stream's buffer before the
/// stream reported its first timestamp.
const FALLBACK_DEVICE_LATENCY_SECS: f64 = 0.020;
/// The most output latency past the buffer that a timestamp may teach the
/// fallback (HDMI and Bluetooth routes sit well inside it).
const MAX_FALLBACK_EXTRA_SECS: f64 = 0.5;
/// Share of a new reading folded into the remembered latency past the
/// buffer (the fallback): it is read every write and moves with the mixer's
/// bursts, so it is averaged over a few dozen writes.
const EXTRA_GAIN: f64 = 0.05;
/// Distinct timestamps whose median re-bases the timestamp frame counter
/// after a flush (see [`LatencyTracker::flushed`]).
const FLUSH_CALIBRATION_SAMPLES: usize = 8;

/// See the module docs. Times are `CLOCK_MONOTONIC` nanoseconds; frames are
/// the stream's frame counter.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Playhead {
    rate: f64,
    /// Time origin: the first timestamp's time since the last reset.
    base_ns: i64,
    /// Estimated frame presented at `base_ns`; `None` until a timestamp.
    offset: Option<f64>,
    /// Timestamps folded in since the estimate (re)started.
    samples: u32,
    /// Mean absolute error of the accepted timestamps (seconds).
    deviation: f64,
    /// Last timestamp seen, so a repeated (not updated) one counts once.
    last: Option<(i64, i64)>,
    /// A run of agreeing outliers: their mean offset and count.
    pending: Option<(f64, u32)>,
    /// Steps accepted so far (diagnostics).
    steps: u64,
}

impl Playhead {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            rate: f64::from(rate.max(1)),
            base_ns: 0,
            offset: None,
            samples: 0,
            deviation: INITIAL_DEVIATION_SECS,
            last: None,
            pending: None,
            steps: 0,
        }
    }

    /// The stream (re)started, was flushed or resumed: the old line no
    /// longer describes it.
    pub(crate) fn reset(&mut self) {
        *self = Self {
            steps: self.steps,
            ..Self::new(self.rate as u32)
        };
    }

    /// Whether a timestamp has been folded in since the last reset.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn is_valid(&self) -> bool {
        self.offset.is_some()
    }

    /// Real steps accepted so far.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn steps(&self) -> u64 {
        self.steps
    }

    /// Start the line at "frame `frame` is presented at `time_ns`", an
    /// estimate that is not a timestamp (what the output reported so far),
    /// unless a line exists. Timestamps then move it at most
    /// [`MAX_CORRECTION_SECS`] each, or step it once if they all disagree.
    pub(crate) fn seed(&mut self, frame: f64, time_ns: i64) {
        if self.offset.is_none() {
            self.base_ns = time_ns;
            self.offset = Some(frame);
            self.samples = 0;
        }
    }

    /// Fold in "frame `frame` is presented at `time_ns`". A timestamp equal
    /// to the last one, or not newer, is ignored.
    pub(crate) fn observe(&mut self, frame: i64, time_ns: i64) {
        if let Some((last_frame, last_time)) = self.last {
            if time_ns <= last_time || frame == last_frame {
                return;
            }
        }
        self.last = Some((frame, time_ns));
        let Some(offset) = self.offset else {
            self.base_ns = time_ns;
            self.offset = Some(frame as f64);
            self.samples = 1;
            return;
        };
        let measured = frame as f64 - self.rate * (time_ns - self.base_ns) as f64 * 1e-9;
        let err = measured - offset;
        let threshold =
            (self.deviation * STEP_DEVIATIONS).clamp(MIN_STEP_SECS, MAX_STEP_SECS) * self.rate;
        if err.abs() <= threshold {
            self.pending = None;
            self.samples = self.samples.saturating_add(1);
            let gain = (1.0 / f64::from(self.samples)).max(GAIN);
            let most = MAX_CORRECTION_SECS * self.rate;
            self.offset = Some(offset + (gain * err).clamp(-most, most));
            self.deviation += GAIN * (err.abs() / self.rate - self.deviation);
            return;
        }
        // An outlier: a glitch, or the first sign of a real step.
        self.pending = match self.pending {
            Some((mean, n)) if (measured - mean).abs() <= threshold => {
                let n = n + 1;
                Some((mean + (measured - mean) / f64::from(n), n))
            }
            _ => Some((measured, 1)),
        };
        if let Some((mean, n)) = self.pending {
            if n >= STEP_CONFIRM {
                self.offset = Some(mean);
                self.samples = n;
                self.pending = None;
                self.steps = self.steps.wrapping_add(1);
            }
        }
    }

    /// The (fractional) frame being presented at `now_ns`, extrapolated
    /// along the smoothed line; `None` before the first timestamp.
    pub(crate) fn presented(&self, now_ns: i64) -> Option<f64> {
        self.offset
            .map(|offset| offset + self.rate * (now_ns - self.base_ns) as f64 * 1e-9)
    }
}

/// Latency past the buffer's frames that the playhead may sit before
/// `read` is believed a stall rather than noise of the line (seconds).
const STALL_TOLERANCE_SECS: f64 = 0.010;

/// The latency an output reports, from its frame counters and timestamps.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LatencyTracker {
    rate: f64,
    /// The smoothed presentation line since the last (re)start.
    playhead: Playhead,
    /// Output latency past the stream's buffer (frames the mixer has read
    /// but the device has not presented yet), averaged: the fallback
    /// whenever no fresh timestamp exists (after a start, seek or resume),
    /// so the reported latency does not step by the difference to a fixed
    /// guess and snap the clock.
    hw_extra: Option<f64>,
    /// `CLOCK_MONOTONIC` time of the last (re)start: a timestamp older than
    /// it describes frames played before a pause or flush.
    started_ns: i64,
    /// Frames added to a timestamp's frame position to put it on the
    /// `written` / `read` counters. 0 until the first flush.
    ///
    /// A flush moves `read` up to `written` (the dropped frames count as
    /// read), but the legacy AAudio path keeps its timestamp position on a
    /// separate monotonic counter that does not take that jump. Taken as
    /// is, every seek would push the presented frame further behind
    /// `written` by what the buffer and the pipeline held: the latency, and
    /// so the A/V offset, would grow with each seek until the clock seemed
    /// stalled.
    ts_offset: i64,
    /// While re-learning [`Self::ts_offset`] after a flush: the offsets
    /// measured so far and the last timestamp they came from.
    calibration: Option<Calibration>,
    /// Flushes seen (diagnostics and tests).
    flushes: u64,
}

/// Offsets measured after a flush (see [`LatencyTracker::flushed`]).
#[derive(Debug, Clone, Copy, Default)]
struct Calibration {
    samples: [f64; FLUSH_CALIBRATION_SAMPLES],
    len: usize,
    last: Option<(i64, i64)>,
}

impl LatencyTracker {
    pub(crate) fn new(rate: u32) -> Self {
        Self {
            rate: f64::from(rate.max(1)),
            playhead: Playhead::new(rate),
            hw_extra: None,
            started_ns: 0,
            ts_offset: 0,
            calibration: None,
            flushes: 0,
        }
    }

    /// The stream was flushed (a seek): its frame counters jumped, its
    /// timestamp counter may not have. Until [`FLUSH_CALIBRATION_SAMPLES`]
    /// fresh timestamps re-base the latter against the latency past the
    /// buffer measured before (a property of the route, which a flush does
    /// not change), the latency is the buffer level plus that latency.
    pub(crate) fn flushed(&mut self) {
        self.flushes = self.flushes.wrapping_add(1);
        self.playhead.reset();
        self.calibration = Some(Calibration::default());
    }

    /// Flushes seen so far.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn flushes(&self) -> u64 {
        self.flushes
    }

    /// Whether timestamps are being re-based after a flush.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn calibrating(&self) -> bool {
        self.calibration.is_some()
    }

    /// Fold a post-flush timestamp into the calibration; `true` once the
    /// offset is learnt (the timestamp can then be used).
    fn calibrate(&mut self, read: i64, frame: i64, time: i64, now_ns: i64) -> bool {
        let Some(cal) = self.calibration.as_mut() else {
            return true;
        };
        if cal.last.is_some_and(|(f, t)| f == frame || t >= time) {
            return false;
        }
        cal.last = Some((frame, time));
        let extra = self.hw_extra.unwrap_or(FALLBACK_DEVICE_LATENCY_SECS);
        let presented_now = frame as f64 + self.rate * (now_ns - time) as f64 * 1e-9;
        let offset = read as f64 - extra * self.rate - presented_now;
        if !offset.is_finite() {
            return false;
        }
        cal.samples[cal.len] = offset;
        cal.len += 1;
        if cal.len < FLUSH_CALIBRATION_SAMPLES {
            return false;
        }
        let mut samples = cal.samples;
        samples.sort_by(f64::total_cmp);
        let median = samples[samples.len() / 2];
        self.ts_offset = median.round() as i64;
        self.calibration = None;
        // The line restarts on the re-based counter.
        self.playhead.reset();
        false
    }

    /// The stream (re)started: the frames-to-time line starts over (a pause
    /// or a flush broke it), the latency past the buffer is remembered.
    pub(crate) fn restarted(&mut self, now_ns: i64) {
        self.started_ns = now_ns;
        self.playhead.reset();
    }

    /// Seconds until a frame written now is heard, at `now_ns`: `written`
    /// and `read` are the stream's frame counters, `timestamp` the presented
    /// frame and its time when `getTimestamp` answered.
    pub(crate) fn latency(
        &mut self,
        written: i64,
        read: i64,
        timestamp: Option<(i64, i64)>,
        now_ns: i64,
    ) -> f64 {
        let queued = ((written - read).max(0) as f64 / self.rate).min(MAX_LATENCY_SECS);
        let fallback = |extra: Option<f64>| {
            (queued + extra.unwrap_or(FALLBACK_DEVICE_LATENCY_SECS)).clamp(0.0, MAX_LATENCY_SECS)
        };
        let fresh = timestamp.filter(|&(_, time)| time > 0 && time >= self.started_ns);
        if let Some((frame, time)) = fresh {
            if !self.calibrate(read, frame, time, now_ns) {
                // Still re-basing after a flush: the buffer level plus the
                // latency past it, never the uncorrected timestamp.
                return fallback(self.hw_extra);
            }
        } else if self.calibration.is_some() {
            return fallback(self.hw_extra);
        }
        if let Some((frame, time)) = fresh.map(|(f, t)| (f.saturating_add(self.ts_offset), t)) {
            // The first timestamp since a (re)start corrects what was
            // reported until now instead of replacing it: one stale first
            // timestamp would step the latency by up to a mixer period.
            let reported = fallback(self.hw_extra);
            self.playhead
                .seed(written as f64 - reported * self.rate, now_ns);
            self.playhead.observe(frame, time);
        }
        let Some(presented) = self.playhead.presented(now_ns) else {
            return fallback(self.hw_extra);
        };
        let extra = (read as f64 - presented) / self.rate;
        if extra < -STALL_TOLERANCE_SECS {
            // The line says frames were heard that the mixer has not even
            // read: the device stalled (an underrun) and the line has not
            // re-learnt yet. What the buffer holds plus the usual latency
            // past it is right meanwhile.
            return fallback(self.hw_extra);
        }
        let extra = extra.clamp(0.0, MAX_FALLBACK_EXTRA_SECS);
        self.hw_extra = Some(match self.hw_extra {
            Some(e) => e + EXTRA_GAIN * (extra - e),
            None => extra,
        });
        // Frames still in the buffer cannot have been heard yet.
        let latency = (written as f64 - presented) / self.rate;
        latency.clamp(0.0, MAX_LATENCY_SECS).max(queued)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A tiny deterministic generator (tests must not depend on `rand`).
    pub(crate) struct Lcg(pub u64);

    impl Lcg {
        /// Uniform in `0.0..1.0`.
        pub(crate) fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 11) as f64 / (1u64 << 53) as f64
        }
    }

    /// A timestamp as a coarse HAL reports it at `t_ns`: the position is
    /// updated once per `period_ns` (so up to a period stale) and stamped
    /// with the query time give or take `noise_ns`; the true playhead is
    /// `true_offset + rate * t`.
    pub(crate) fn coarse_timestamp(
        rng: &mut Lcg,
        t_ns: i64,
        rate: u32,
        true_offset: f64,
        period_ns: i64,
        noise_ns: i64,
    ) -> (i64, i64) {
        let updated = t_ns - t_ns.rem_euclid(period_ns);
        let frame = true_offset + f64::from(rate) * updated as f64 * 1e-9;
        let noise = ((rng.next() * 2.0 - 1.0) * noise_ns as f64) as i64;
        (frame as i64, t_ns + noise)
    }

    #[test]
    fn exact_timestamps_give_the_exact_playhead() {
        let mut p = Playhead::new(48_000);
        assert!(!p.is_valid());
        assert_eq!(p.presented(0), None);
        p.observe(1_000, 1_000_000_000);
        assert!(p.is_valid());
        // 10 ms later: 480 frames further.
        let at = p.presented(1_010_000_000).unwrap();
        assert!((at - 1_480.0).abs() < 1e-6, "{at}");
        p.observe(1_960, 1_020_000_000);
        let at = p.presented(1_030_000_000).unwrap();
        assert!((at - 2_440.0).abs() < 1e-6, "{at}");
        // A repeated timestamp is folded in once; an older one is ignored.
        p.observe(1_960, 1_020_000_000);
        p.observe(0, 900_000_000);
        let at = p.presented(1_030_000_000).unwrap();
        assert!((at - 2_440.0).abs() < 1e-6, "{at}");
    }

    #[test]
    fn coarse_jittery_timestamps_become_a_smooth_playhead() {
        const RATE: u32 = 48_000;
        let mut rng = Lcg(7);
        let mut p = Playhead::new(RATE);
        let true_offset = 123_456.0;
        let mut worst = 0.0f64;
        // 20 ms writes for 60 s; a 40 ms mixer period and ±3 ms stamps.
        for i in 0..3_000i64 {
            let t = 1_000_000_000 + i * 20_000_000;
            let (frame, time) =
                coarse_timestamp(&mut rng, t, RATE, true_offset, 40_000_000, 3_000_000);
            p.observe(frame, time);
            if i > 100 {
                let truth = true_offset + f64::from(RATE) * t as f64 * 1e-9;
                let err = (p.presented(t).unwrap() - truth) / f64::from(RATE);
                worst = worst.max(err.abs());
            }
        }
        // Raw timestamps are off by up to 43 ms; the estimate stays within
        // a few ms of the true playhead (its bias is half the period's
        // staleness, a constant that never moves the clock).
        assert!(worst < 0.030, "worst {worst}");
        assert_eq!(p.steps(), 0);
    }

    #[test]
    fn a_lone_glitch_is_ignored_and_a_real_step_is_taken_once() {
        const RATE: u32 = 48_000;
        let mut p = Playhead::new(RATE);
        let ts = |i: i64, offset: f64| {
            let t = i * 20_000_000;
            ((offset + f64::from(RATE) * t as f64 * 1e-9) as i64, t)
        };
        for i in 1..50 {
            let (f, t) = ts(i, 0.0);
            p.observe(f, t);
        }
        // One timestamp 200 ms off: ignored.
        let (f, t) = ts(50, -9_600.0);
        p.observe(f, t);
        let (f, t) = ts(51, 0.0);
        p.observe(f, t);
        let at = p.presented(t).unwrap();
        assert!((at - f as f64).abs() < 1.0, "{at} vs {f}");
        assert_eq!(p.steps(), 0);
        // A 150 ms stall (the device played silence): every later timestamp
        // agrees, and the estimate steps once, after STEP_CONFIRM of them.
        let stall = -7_200.0;
        for i in 52..52 + i64::from(STEP_CONFIRM) - 1 {
            let (f, t) = ts(i, stall);
            p.observe(f, t);
            assert_eq!(p.steps(), 0);
        }
        for i in 52 + i64::from(STEP_CONFIRM) - 1..200 {
            let (f, t) = ts(i, stall);
            p.observe(f, t);
        }
        assert_eq!(p.steps(), 1);
        let (f, t) = ts(200, stall);
        let at = p.presented(t).unwrap();
        assert!((at - f as f64).abs() < 1.0, "{at} vs {f}");
    }

    #[test]
    fn reset_forgets_the_line_but_keeps_the_step_count() {
        let mut p = Playhead::new(48_000);
        p.observe(0, 1);
        p.steps = 3;
        p.reset();
        assert!(!p.is_valid());
        assert_eq!(p.steps(), 3);
        // The first timestamp after a reset is taken as is, even if far off.
        p.observe(10_000_000, 2_000_000_000);
        assert!((p.presented(2_000_000_000).unwrap() - 10_000_000.0).abs() < 1e-6);
    }

    /// One write of a simulated AAudio stream (see [`SimOutput`]).
    #[derive(Debug, Clone, Copy)]
    pub(crate) struct SimWrite {
        pub now_ns: i64,
        pub written: i64,
        pub read: i64,
        pub timestamp: (i64, i64),
        /// Seconds until a frame written now is really heard.
        pub true_latency: f64,
        /// The frame really presented at `now_ns`.
        pub presented: f64,
    }

    /// A blocking-write output: the writer keeps `buffer` frames queued and
    /// wakes (up to `wake_jitter_ns` late) whenever the mixer has read a
    /// `chunk`; the device presents frames `extra` after the mixer reads
    /// them, and its timestamps come from [`coarse_timestamp`]. A stall of
    /// `stall_ns` at `stall_at_ns` (an underrun, a route change) freezes the
    /// device for that long.
    pub(crate) struct SimOutput {
        pub rate: u32,
        pub chunk: i64,
        pub buffer: i64,
        pub extra: i64,
        pub ts_period_ns: i64,
        pub ts_noise_ns: i64,
        pub wake_jitter_ns: i64,
        pub stall_at_ns: Option<i64>,
        pub stall_ns: i64,
        pub rng: Lcg,
        pub writes: i64,
    }

    impl SimOutput {
        pub(crate) const START_NS: i64 = 1_000_000_000;

        pub(crate) fn new(seed: u64) -> Self {
            Self {
                rate: 48_000,
                chunk: 960,
                buffer: 4_800,
                extra: 1_440,
                ts_period_ns: 40_000_000,
                ts_noise_ns: 3_000_000,
                wake_jitter_ns: 6_000_000,
                stall_at_ns: None,
                stall_ns: 0,
                rng: Lcg(seed),
                writes: 0,
            }
        }

        /// Device time played by wall time `t_ns`.
        fn device_ns(&self, t_ns: i64) -> i64 {
            let played = t_ns - Self::START_NS;
            match self.stall_at_ns {
                Some(at) if t_ns >= at => (played - self.stall_ns).max(at - Self::START_NS),
                _ => played,
            }
        }

        pub(crate) fn presented(&self, t_ns: i64) -> f64 {
            f64::from(self.rate) * self.device_ns(t_ns) as f64 * 1e-9
        }

        pub(crate) fn next(&mut self) -> SimWrite {
            let period = self.chunk * 1_000_000_000 / i64::from(self.rate);
            let jitter = (self.rng.next() * self.wake_jitter_ns as f64) as i64;
            let mut now_ns = Self::START_NS + self.writes * period + jitter;
            if self.stall_at_ns.is_some_and(|at| now_ns >= at) {
                now_ns += self.stall_ns;
            }
            self.writes += 1;
            let presented = self.presented(now_ns);
            let read = presented as i64 + self.extra;
            let read = read - read.rem_euclid(self.chunk);
            // Room for exactly one chunk.
            let written = read + self.buffer - self.chunk;
            // The timestamp: the position as of the last update.
            let updated = now_ns - (now_ns - Self::START_NS).rem_euclid(self.ts_period_ns);
            let noise = ((self.rng.next() * 2.0 - 1.0) * self.ts_noise_ns as f64) as i64;
            let timestamp = (self.presented(updated) as i64, now_ns + noise);
            SimWrite {
                now_ns,
                written,
                read,
                timestamp,
                true_latency: (written as f64 - presented) / f64::from(self.rate),
                presented,
            }
        }
    }

    /// What the output reported before the playhead was smoothed: the raw
    /// timestamp extrapolated to now, never below what the buffer holds.
    pub(crate) fn raw_latency(w: &SimWrite, rate: u32) -> f64 {
        let rate = f64::from(rate);
        let (frame, time) = w.timestamp;
        let presented = frame as f64 + (w.now_ns - time) as f64 * 1e-9 * rate;
        let queued = (w.written - w.read) as f64 / rate;
        ((w.written as f64 - presented) / rate)
            .clamp(0.0, MAX_LATENCY_SECS)
            .max(queued)
    }

    #[test]
    fn latency_follows_the_smoothed_playhead() {
        let mut sim = SimOutput::new(11);
        let mut t = LatencyTracker::new(sim.rate);
        t.restarted(SimOutput::START_NS);
        let (mut min, mut max) = (f64::MAX, f64::MIN);
        let (mut raw_min, mut raw_max) = (f64::MAX, f64::MIN);
        for i in 0..3_000 {
            let w = sim.next();
            let l = t.latency(w.written, w.read, Some(w.timestamp), w.now_ns);
            if i > 100 {
                // The error that would move the clock (its target is the
                // frame presented now, `written` minus the latency).
                let err = l - w.true_latency;
                min = min.min(err);
                max = max.max(err);
                let raw = raw_latency(&w, sim.rate) - w.true_latency;
                raw_min = raw_min.min(raw);
                raw_max = raw_max.max(raw);
            }
        }
        // Raw timestamps swing the latency by most of the 40 ms period, past
        // the clock's 15 ms jitter window; smoothed, the error is a near
        // constant bias that wobbles by a few ms only.
        assert!(
            raw_max - raw_min > 0.020,
            "raw error spans {raw_min}..{raw_max}"
        );
        assert!(max - min < 0.006, "smoothed error spans {min}..{max}");
        assert!(max.abs() < 0.030 && min.abs() < 0.030, "{min}..{max}");
    }

    #[test]
    fn latency_between_and_without_timestamps_stays_on_the_line() {
        let mut sim = SimOutput::new(3);
        let mut t = LatencyTracker::new(sim.rate);
        t.restarted(SimOutput::START_NS);
        for _ in 0..200 {
            let w = sim.next();
            t.latency(w.written, w.read, Some(w.timestamp), w.now_ns);
        }
        // getTimestamp fails for a while (it may, between HAL updates): the
        // line is extrapolated instead of falling back to the buffer level.
        for _ in 0..50 {
            let w = sim.next();
            let l = t.latency(w.written, w.read, None, w.now_ns);
            assert!(
                (l - w.true_latency).abs() < 0.025,
                "{l} vs {}",
                w.true_latency
            );
        }
    }

    /// Feeds `writes` exact timestamps 20 ms apart from `start_ns`: the
    /// device presents frames `extra` after reading them and `queued` sit in
    /// the buffer. Returns the latencies reported.
    fn feed(
        t: &mut LatencyTracker,
        start_ns: i64,
        writes: i64,
        queued: i64,
        extra: i64,
    ) -> Vec<f64> {
        (0..writes)
            .map(|k| {
                let now = start_ns + k * 20_000_000;
                let presented = 1_000_000 + k * 960;
                let read = presented + extra;
                t.latency(read + queued, read, Some((presented, now)), now)
            })
            .collect()
    }

    #[test]
    fn latency_fallback_remembers_the_measured_device_latency() {
        const RATE: u32 = 48_000;
        let mut t = LatencyTracker::new(RATE);
        t.restarted(1_000_000_000);
        // Before any timestamp: the buffer (4800 queued = 100 ms) plus 20 ms.
        let l = t.latency(9600, 4800, None, 1_000_000_000);
        assert!((l - 0.120).abs() < 1e-9, "{l}");
        // Timestamps: the device is 30 ms behind the mixer, 130 ms in all.
        // The reported latency moves there without a step, then stays.
        let reported = feed(&mut t, 1_100_000_000, 300, 4800, 1440);
        let mut last = 0.120;
        for &l in &reported {
            assert!(
                (l - last).abs() <= MAX_CORRECTION_SECS + 1e-9,
                "{last} -> {l}"
            );
            last = l;
        }
        assert!((last - 0.130).abs() < 1e-6, "{last}");
        // After a seek (restart) the stale timestamp is ignored and the
        // fallback uses the measured 30 ms, not the 20 ms guess.
        t.restarted(10_000_000_000);
        let l = t.latency(2400, 0, Some((3360, 1_100_000_000)), 10_000_000_000);
        assert!((l - (0.050 + 0.030)).abs() < 1e-3, "{l}");
        let l = t.latency(2400, 0, None, 10_000_000_000);
        assert!((l - 0.080).abs() < 1e-3, "{l}");
    }

    #[test]
    fn latency_never_reads_below_what_the_buffer_holds() {
        // A line 5 ms past `read` (noise; the device cannot present what the
        // mixer has not read): the buffer level is the floor.
        let mut t = LatencyTracker::new(48_000);
        let reported = feed(&mut t, 1_000_000_000, 300, 2400, -240);
        let last = *reported.last().unwrap();
        assert!((last - 0.050).abs() < 1e-9, "{last}");
        // Timestamps far past `read` (a stall the line has not re-learnt,
        // or garbage): the buffer plus the usual latency past it.
        let mut t = LatencyTracker::new(48_000);
        let l = t.latency(4800, 2400, Some((4320, 5)), 5);
        assert!((l - 0.070).abs() < 1e-9, "{l}");
        // A bogus timestamp is bounded.
        let mut t = LatencyTracker::new(48_000);
        let l = t.latency(4800, 2400, Some((-1_000_000, 5)), 5);
        assert!((0.050..=MAX_LATENCY_SECS).contains(&l), "{l}");
        let l = t.latency(4800, 2400, None, 10);
        assert!((0.050..=MAX_LATENCY_SECS).contains(&l), "{l}");
    }

    #[test]
    fn a_stall_reads_the_buffer_until_the_line_relearns() {
        let mut sim = SimOutput::new(5);
        sim.stall_at_ns = Some(SimOutput::START_NS + 3_000_000_000);
        sim.stall_ns = 150_000_000;
        let mut t = LatencyTracker::new(sim.rate);
        t.restarted(SimOutput::START_NS);
        let mut worst_after = 0.0f64;
        for i in 0..600 {
            let w = sim.next();
            let l = t.latency(w.written, w.read, Some(w.timestamp), w.now_ns);
            if i > 100 {
                // Never as far off as the 150 ms stall, at any point.
                worst_after = worst_after.max((l - w.true_latency).abs());
            }
        }
        assert!(worst_after < 0.040, "{worst_after}");
        assert_eq!(t.playhead.steps(), 1);
    }

    /// A legacy-path AAudio stream around flushes: writes every 20 ms, the
    /// device presents frames `EXTRA` after the mixer reads them, `QUEUED`
    /// sit in the buffer. A flush drops the buffer and the pipeline and
    /// moves `read` up to `written`, while the timestamp counter carries on
    /// from the last position it reported (it never takes that jump).
    struct FlushSim {
        now: i64,
        /// The presented frame on the `read` / `written` counters.
        presented: i64,
        /// How far the timestamp counter lags those counters.
        ts_lag: i64,
    }

    impl FlushSim {
        const EXTRA: i64 = 1_440;
        const QUEUED: i64 = 4_800;
        /// Seconds until a frame written now is heard.
        const TRUE_LATENCY: f64 = (Self::EXTRA + Self::QUEUED) as f64 / 48_000.0;

        fn write(&mut self, t: &mut LatencyTracker) -> f64 {
            self.now += 20_000_000;
            self.presented += 960;
            let read = self.presented + Self::EXTRA;
            let written = read + Self::QUEUED;
            let ts = (self.presented - self.ts_lag, self.now);
            t.latency(written, read, Some(ts), self.now)
        }

        /// Flush, telling the tracker when `notify` (the fix) and restart.
        fn flush(&mut self, t: &mut LatencyTracker, notify: bool) {
            let written = self.presented + Self::EXTRA + Self::QUEUED;
            let presented = written - Self::EXTRA;
            self.ts_lag += presented - self.presented;
            self.presented = presented;
            self.now += 5_000_000;
            if notify {
                t.flushed();
            }
            t.restarted(self.now);
        }
    }

    #[test]
    fn rapid_flushes_never_grow_the_latency() {
        let run = |notify: bool| {
            let mut t = LatencyTracker::new(48_000);
            let mut sim = FlushSim {
                now: 1_000_000_000,
                presented: 1_000_000,
                ts_lag: 0,
            };
            t.restarted(sim.now);
            for _ in 0..300 {
                sim.write(&mut t);
            }
            let mut worst = 0.0f64;
            let mut last = 0.0;
            // Twelve +10 s taps in a row, each playing 0.8 s before the next.
            for _ in 0..12 {
                sim.flush(&mut t, notify);
                for _ in 0..40 {
                    last = sim.write(&mut t);
                    worst = worst.max((last - FlushSim::TRUE_LATENCY).abs());
                }
            }
            (t, worst, last)
        };
        // Before the fix: each flush left the timestamp counter another
        // buffer-plus-pipeline behind, so the reported latency (the A/V
        // offset) grew seek after seek up to the cap, and a step that large
        // read as a stalled clock.
        let (_, _, stale) = run(false);
        assert!(stale > 1.0, "un-rebased latency {stale}");
        // Re-based after each flush: within a millisecond of the truth.
        let (t, worst, last) = run(true);
        assert_eq!(t.flushes(), 12);
        assert!(!t.calibrating());
        assert!(worst < 0.001, "worst error {worst}");
        assert!((last - FlushSim::TRUE_LATENCY).abs() < 0.001, "{last}");
    }

    #[test]
    fn a_flush_before_any_timestamp_is_rebased_against_the_fallback() {
        let mut t = LatencyTracker::new(48_000);
        let mut sim = FlushSim {
            now: 1_000_000_000,
            presented: 1_000_000,
            ts_lag: 0,
        };
        t.restarted(sim.now);
        // Seeked before the stream reported anything: no measured latency.
        sim.flush(&mut t, true);
        assert!(t.calibrating());
        let mut reported = Vec::new();
        for _ in 0..60 {
            reported.push(sim.write(&mut t));
        }
        assert!(!t.calibrating());
        // The 20 ms guess past the buffer stands in for the 30 ms truth:
        // off by that difference at most, never by the flushed frames.
        for l in reported {
            assert!(
                (l - FlushSim::TRUE_LATENCY).abs() <= 0.011,
                "{l} vs {}",
                FlushSim::TRUE_LATENCY
            );
        }
    }

    #[test]
    fn calibration_ignores_repeated_and_stale_timestamps() {
        let mut t = LatencyTracker::new(48_000);
        t.restarted(1_000);
        t.flushed();
        // The same timestamp over and over is one sample: still calibrating.
        for k in 0..20 {
            let l = t.latency(
                10_000 + k * 960,
                5_200 + k * 960,
                Some((4_000, 2_000)),
                3_000,
            );
            assert!(
                (l - (0.100 + FALLBACK_DEVICE_LATENCY_SECS)).abs() < 1e-9,
                "{l}"
            );
        }
        assert!(t.calibrating());
        // A timestamp from before the restart is ignored too.
        t.latency(10_000, 5_200, Some((4_000, 500)), 3_000);
        assert!(t.calibrating());
    }
}
