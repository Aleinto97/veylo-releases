//! A/V sync stage: a shared [`MasterClock`] (driven by the audio output when
//! there is audio, by the wall clock otherwise) and [`AvSync`], which tells the
//! video presenter whether a frame is due, early or hopelessly late.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Slowest playback speed accepted by [`MasterClock::set_speed`].
pub const MIN_SPEED: f64 = 0.25;
/// Fastest playback speed accepted by [`MasterClock::set_speed`].
pub const MAX_SPEED: f64 = 4.0;

#[derive(Debug, Clone, Copy)]
struct ClockState {
    /// Media time (seconds) at `anchor_instant`.
    anchor_media: f64,
    /// Wall-clock instant the anchor was taken.
    anchor_instant: Instant,
    paused: bool,
    speed: f64,
    /// Media time of the next sample the audio output will hand to the device.
    audio_pos: f64,
    /// Media seconds between `audio_pos` and the sample currently audible
    /// (device latency plus the data just written).
    output_latency: f64,
    /// Fractional rate trim (`-MAX_SLEW..=MAX_SLEW`) that slews the clock
    /// towards the audio position instead of stepping it, so audio callback
    /// jitter never makes the video clock jump (or run backwards).
    slew: f64,
    /// Wall seconds after `anchor_instant` during which `slew` applies; past
    /// it the clock runs at exactly `speed` again. Bounds a trim meant for
    /// one callback period so a late burst (48 ms AAudio bursts) or an audio
    /// stall cannot keep it running and overshoot before the next snap.
    slew_window: f64,
    /// The timeline was just (re)set: the next audio advance establishes
    /// the output latency and snaps instead of slewing.
    fresh: bool,
    /// Times the audio stepped the clock instead of slewing it (diagnostics).
    snaps: u64,
}

impl ClockState {
    fn now_media(&self, now: Instant) -> f64 {
        if self.paused {
            self.anchor_media
        } else {
            let elapsed = now
                .saturating_duration_since(self.anchor_instant)
                .as_secs_f64();
            let slewed = elapsed.min(self.slew_window);
            self.anchor_media + self.speed * (elapsed + slewed * self.slew)
        }
    }

    /// Re-anchor at `media`, keeping whatever is left of the slew window.
    fn anchor(&mut self, media: f64, now: Instant) {
        let elapsed = now
            .saturating_duration_since(self.anchor_instant)
            .as_secs_f64();
        self.slew_window = (self.slew_window - elapsed).max(0.0);
        if self.slew_window == 0.0 {
            self.slew = 0.0;
        }
        self.anchor_media = media;
        self.anchor_instant = now;
    }

    /// Re-anchor exactly at `media` and stop any slew (start, seek, pause,
    /// or a real audio discontinuity).
    fn snap(&mut self, media: f64, now: Instant) {
        self.anchor(media, now);
        self.slew = 0.0;
        self.slew_window = 0.0;
    }

    /// The audio output handed `played_secs` more media time to the device.
    ///
    /// Audio callbacks arrive in bursts (PipeWire wakes the ALSA writer a few
    /// ms early or late around its period), so the audible time computed per
    /// callback wobbles by a few ms against the smooth wall clock. Errors
    /// under [`AUDIO_JITTER_SECS`] (and under 3/4 of the callback) are not
    /// stepped into the clock: it keeps
    /// running from where it is and is slewed (rate-trimmed) to remove
    /// [`AUDIO_SLEW_GAIN`] of the error over the next callback period, so it
    /// stays monotonic and converges on the audible time within a few
    /// callbacks. Bigger errors (start, underrun, seek, real drift) snap.
    fn advance_audio(&mut self, played_secs: f64, now: Instant) {
        self.audio_pos += played_secs;
        let target = (self.audio_pos - self.output_latency).max(0.0);
        let predicted = self.now_media(now);
        let err = target - predicted;
        let fresh = std::mem::take(&mut self.fresh);
        // Jitter shifts a callback by a fraction of its period; an error of
        // a whole callback (or more) is a real gap and snaps.
        let window = AUDIO_JITTER_SECS.min(played_secs * AUDIO_JITTER_PERIOD_SHARE);
        if !fresh && self.anchor_media > 0.0 && err.abs() < window {
            // The next callback comes after `played_secs` more media time:
            // remove the gain's share of the error over that span.
            let slew = (err * AUDIO_SLEW_GAIN / played_secs).clamp(-MAX_SLEW, MAX_SLEW);
            self.anchor(predicted.max(0.0), now);
            self.slew = slew;
            // The trim covers the next callback period only (in wall time),
            // capped, then the clock returns to rate 1.0 by itself.
            self.slew_window = (played_secs / self.speed.max(MIN_SPEED)).min(MAX_SLEW_WINDOW_SECS);
        } else {
            self.snap(target, now);
            self.snaps = self.snaps.wrapping_add(1);
        }
    }
}

/// Audio-clock errors below this are callback jitter and are slewed out;
/// anything larger snaps the clock to the audio position.
const AUDIO_JITTER_SECS: f64 = 0.015;
/// The jitter window is at most this share of the callback's length.
const AUDIO_JITTER_PERIOD_SHARE: f64 = 0.75;
/// Share of a jitter error removed per audio callback period.
const AUDIO_SLEW_GAIN: f64 = 0.25;
/// Largest rate trim applied while slewing (25 % of the period, i.e. at most
/// a few ms of a ~21 ms callback period: invisible in frame timing).
const MAX_SLEW: f64 = 0.25;
/// Longest wall time one slew trim stays applied.
const MAX_SLEW_WINDOW_SECS: f64 = 0.1;

/// Thread-safe playback clock in media seconds.
///
/// Between updates it interpolates with [`Instant`] (scaled by the speed), so
/// readers see a smooth, monotonic time; while paused it is frozen. The audio
/// output re-anchors it with [`MasterClock::sync_to_audio_pts`] /
/// [`MasterClock::advance_audio`] so video follows what is actually heard.
#[derive(Debug)]
pub struct MasterClock {
    state: Mutex<ClockState>,
}

impl Default for MasterClock {
    fn default() -> Self {
        Self::new()
    }
}

impl MasterClock {
    /// A running clock at 0 s, speed 1.0.
    pub fn new() -> Self {
        Self {
            state: Mutex::new(ClockState {
                anchor_media: 0.0,
                anchor_instant: Instant::now(),
                paused: false,
                speed: 1.0,
                audio_pos: 0.0,
                output_latency: 0.0,
                slew: 0.0,
                slew_window: 0.0,
                fresh: true,
                snaps: 0,
            }),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ClockState> {
        // A panic while holding the lock cannot leave the plain-data state
        // inconsistent, so recover instead of propagating the poison.
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Jump to `secs` (startup or seek). Also resets the audio position.
    pub fn set_time(&self, secs: f64) {
        let secs = sanitize(secs);
        let mut st = self.lock();
        st.snap(secs, Instant::now());
        st.audio_pos = secs;
        st.fresh = true;
    }

    /// Current media time in seconds.
    pub fn current_time(&self) -> f64 {
        self.lock().now_media(Instant::now())
    }

    /// Freeze (`true`) or resume (`false`) the clock. Idempotent.
    pub fn set_paused(&self, paused: bool) {
        let now = Instant::now();
        let mut st = self.lock();
        if st.paused == paused {
            return;
        }
        let media = st.now_media(now);
        st.snap(media, now);
        st.paused = paused;
    }

    pub fn is_paused(&self) -> bool {
        self.lock().paused
    }

    /// `(current_time, speed, paused)` read under one lock, so the three
    /// never come from different moments (a pause or speed change racing
    /// the read cannot tear them) and a reader pays one lock, not three.
    pub fn snapshot(&self) -> (f64, f64, bool) {
        let now = Instant::now();
        let st = self.lock();
        (st.now_media(now), st.speed, st.paused)
    }

    /// Set the playback speed, clamped to `0.25..=4.0`. Non-finite values are
    /// ignored. The current time is preserved across the change.
    pub fn set_speed(&self, speed: f64) {
        if !speed.is_finite() {
            return;
        }
        let speed = speed.clamp(MIN_SPEED, MAX_SPEED);
        let now = Instant::now();
        let mut st = self.lock();
        let media = st.now_media(now);
        st.anchor(media, now);
        st.speed = speed;
    }

    pub fn speed(&self) -> f64 {
        self.lock().speed
    }

    /// Media seconds between the audio write position and the sample being
    /// heard right now. [`MasterClock::advance_audio`] anchors the clock this
    /// far behind the write position. Negative/non-finite values become 0.
    /// Ignored while paused: a device callback racing a pause must not move
    /// the frozen timeline.
    pub fn set_output_latency(&self, secs: f64) {
        let secs = if secs.is_finite() { secs.max(0.0) } else { 0.0 };
        let mut st = self.lock();
        if !st.paused {
            st.output_latency = secs;
        }
    }

    pub fn output_latency(&self) -> f64 {
        self.lock().output_latency
    }

    /// The same as [`MasterClock::output_latency`] (diagnostics name).
    pub fn output_latency_secs(&self) -> f64 {
        self.output_latency()
    }

    /// Times the audio output stepped the clock (a start, seek, underrun
    /// or real drift) instead of slewing it.
    pub fn snap_count(&self) -> u64 {
        self.lock().snaps
    }

    /// Media time of the next sample the audio output will hand to the
    /// device (moved by [`MasterClock::advance_audio`],
    /// [`MasterClock::sync_to_audio_pts`] and [`MasterClock::set_time`]).
    pub fn audio_position(&self) -> f64 {
        self.lock().audio_pos
    }

    /// The audio output handed `samples_played` more frames (per channel, in
    /// media time at `sample_rate`) to the device: move the audio position
    /// forward and steer the clock to it (minus the output latency): small
    /// callback jitter is slewed out smoothly, bigger jumps snap.
    /// Ignored while paused or with a zero sample rate.
    pub fn advance_audio(&self, samples_played: u64, sample_rate: u32) {
        if sample_rate == 0 {
            return;
        }
        let now = Instant::now();
        let mut st = self.lock();
        if st.paused {
            return;
        }
        st.advance_audio(samples_played as f64 / f64::from(sample_rate), now);
    }

    /// Anchor the audio position (and the clock, minus the output latency) to
    /// a presentation timestamp, e.g. the first sample after a seek.
    ///
    /// Ignored while paused (like [`MasterClock::advance_audio`]): a device
    /// callback that raced a pause must not drift the frozen clock. Returns
    /// whether the clock was re-anchored, so the caller can retry later.
    pub fn sync_to_audio_pts(&self, pts_secs: f64) -> bool {
        let pts = sanitize(pts_secs);
        let now = Instant::now();
        let mut st = self.lock();
        if st.paused {
            return false;
        }
        st.audio_pos = pts;
        let media = (pts - st.output_latency).max(0.0);
        st.snap(media, now);
        st.fresh = true;
        st.snaps = st.snaps.wrapping_add(1);
        true
    }
}

fn sanitize(secs: f64) -> f64 {
    if secs.is_finite() {
        secs.max(0.0)
    } else {
        0.0
    }
}

/// What the presenter should do with a decoded video frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SyncAction {
    /// Show it now.
    PresentNow,
    /// Too early: sleep this long, then evaluate again.
    Wait(Duration),
    /// Too late to be worth showing.
    Drop,
}

/// Frames more than this far ahead of the clock wait (well under a 60 Hz
/// vsync, so 24 fps cadence does not wobble).
pub const EARLY_THRESHOLD_SECS: f64 = 0.002;
/// Frames more than this far behind the clock are dropped (in wall time:
/// above 1x it is scaled by the speed, see [`late_threshold`]).
pub const LATE_THRESHOLD_SECS: f64 = 0.080;
/// Longest single wait, so pause/seek/speed changes stay responsive.
pub const MAX_WAIT: Duration = Duration::from_millis(100);

/// Decides when video frames are shown relative to the [`MasterClock`].
#[derive(Debug, Clone)]
pub struct AvSync {
    clock: Arc<MasterClock>,
}

impl AvSync {
    pub fn new(clock: Arc<MasterClock>) -> Self {
        Self { clock }
    }

    pub fn clock(&self) -> &Arc<MasterClock> {
        &self.clock
    }

    /// Compare a frame's presentation time against the clock.
    pub fn evaluate(&self, frame_pts: f64) -> SyncAction {
        self.evaluate_with_lateness(frame_pts).0
    }

    /// [`AvSync::evaluate`], plus how far the frame is ahead of the clock in
    /// media seconds (negative when late; 0 for a non-finite timestamp).
    /// `-ahead * 1000.0` is the frame's lateness in ms.
    pub fn evaluate_with_lateness(&self, frame_pts: f64) -> (SyncAction, f64) {
        let (now, speed, paused) = self.clock.snapshot();
        let ahead = if frame_pts.is_finite() && now.is_finite() {
            frame_pts - now
        } else {
            0.0
        };
        (decide(frame_pts, now, speed, paused), ahead)
    }
}

fn decide(frame_pts: f64, now: f64, speed: f64, paused: bool) -> SyncAction {
    if !frame_pts.is_finite() {
        return SyncAction::PresentNow;
    }
    let ahead = frame_pts - now;
    if ahead > EARLY_THRESHOLD_SECS {
        if paused {
            // The clock will not move until resumed: poll at the cap.
            return SyncAction::Wait(MAX_WAIT);
        }
        // Media seconds -> wall seconds at the current speed.
        let wall = ahead / speed.max(MIN_SPEED);
        let wait = Duration::try_from_secs_f64(wall).unwrap_or(MAX_WAIT);
        SyncAction::Wait(wait.min(MAX_WAIT))
    } else if -ahead > late_threshold(speed) {
        SyncAction::Drop
    } else {
        SyncAction::PresentNow
    }
}

/// Media seconds behind the clock past which a frame is dropped at `speed`.
///
/// [`LATE_THRESHOLD_SECS`] is a wall-time budget; above 1x the clock covers
/// more media per wall second, so the media threshold grows with the speed
/// (2x keeps the same 80 ms of wall time instead of halving it). Slower
/// speeds keep the 1x threshold.
pub fn late_threshold(speed: f64) -> f64 {
    let speed = if speed.is_finite() { speed.max(1.0) } else { 1.0 };
    LATE_THRESHOLD_SECS * speed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread::sleep;

    const EPS: f64 = 0.03;

    fn approx(a: f64, b: f64, eps: f64) -> bool {
        (a - b).abs() <= eps
    }

    #[test]
    fn clock_starts_at_zero_and_runs() {
        let born = Instant::now();
        let c = MasterClock::new();
        assert!(!c.is_paused());
        assert_eq!(c.speed(), 1.0);
        let t0 = c.current_time();
        assert!(t0 >= 0.0 && t0 <= born.elapsed().as_secs_f64() + 1e-3);
        sleep(Duration::from_millis(50));
        let t1 = c.current_time();
        let wall = born.elapsed().as_secs_f64();
        assert!(t1 >= 0.045 && t1 <= wall + 1e-3, "t1 = {t1}, wall = {wall}");
        let d_born = Instant::now();
        let d = MasterClock::default();
        assert!(d.current_time() <= d_born.elapsed().as_secs_f64() + EPS);
    }

    #[test]
    fn clock_is_monotonic_while_playing() {
        let c = MasterClock::new();
        let mut last = c.current_time();
        for _ in 0..1000 {
            let t = c.current_time();
            assert!(t >= last);
            last = t;
        }
    }

    #[test]
    fn pause_freezes_and_resume_continues() {
        let c = MasterClock::new();
        c.set_time(10.0);
        c.set_paused(true);
        assert!(c.is_paused());
        let frozen = c.current_time();
        sleep(Duration::from_millis(40));
        assert_eq!(c.current_time(), frozen);
        // Idempotent pause does not move the anchor.
        c.set_paused(true);
        assert_eq!(c.current_time(), frozen);
        let resumed = Instant::now();
        c.set_paused(false);
        assert!(!c.is_paused());
        sleep(Duration::from_millis(40));
        let t = c.current_time();
        let wall = resumed.elapsed().as_secs_f64();
        assert!(
            t >= frozen + 0.035 && t <= frozen + wall + 1e-3,
            "t = {t}, frozen = {frozen}, wall = {wall}"
        );
    }

    #[test]
    fn seek_sets_time_and_works_while_paused() {
        let c = MasterClock::new();
        c.set_time(42.5);
        assert!(approx(c.current_time(), 42.5, EPS));
        c.set_paused(true);
        c.set_time(5.0);
        assert_eq!(c.current_time(), 5.0);
        c.set_time(-3.0);
        assert_eq!(c.current_time(), 0.0);
        c.set_time(f64::NAN);
        assert_eq!(c.current_time(), 0.0);
    }

    #[test]
    fn speed_is_clamped_and_scales_time() {
        let c = MasterClock::new();
        c.set_speed(10.0);
        assert_eq!(c.speed(), MAX_SPEED);
        c.set_speed(0.01);
        assert_eq!(c.speed(), MIN_SPEED);
        c.set_speed(f64::NAN);
        assert_eq!(c.speed(), MIN_SPEED);

        c.set_speed(2.0);
        let started = Instant::now();
        c.set_time(1.0);
        sleep(Duration::from_millis(50));
        let t = c.current_time();
        let wall = started.elapsed().as_secs_f64();
        assert!(
            t >= 1.090 && t <= 1.0 + 2.0 * wall + 2e-3,
            "t = {t}, wall = {wall}"
        );
    }

    #[test]
    fn speed_change_preserves_current_time() {
        let c = MasterClock::new();
        c.set_paused(true);
        c.set_time(3.0);
        c.set_speed(4.0);
        assert_eq!(c.current_time(), 3.0);
    }

    #[test]
    fn audio_advances_and_anchors_clock() {
        let c = MasterClock::new();
        c.set_paused(true);
        c.set_time(2.0);
        c.set_paused(false);
        c.advance_audio(48_000, 48_000);
        assert!(approx(c.current_time(), 3.0, EPS));
        c.advance_audio(22_050, 44_100);
        assert!(approx(c.current_time(), 3.5, EPS));
        // Zero rate is ignored.
        c.advance_audio(1_000, 0);
        assert!(approx(c.current_time(), 3.5, EPS));
    }

    #[test]
    fn audio_advance_ignored_while_paused() {
        let c = MasterClock::new();
        c.set_paused(true);
        c.set_time(1.0);
        c.advance_audio(48_000, 48_000);
        assert_eq!(c.current_time(), 1.0);
    }

    #[test]
    fn audio_sync_and_latency_cannot_drift_a_paused_clock() {
        let c = MasterClock::new();
        c.set_time(4.0);
        c.set_output_latency(0.05);
        c.set_paused(true);
        let frozen = c.current_time();
        let audio_pos = c.audio_position();
        let snaps = c.snap_count();

        // A device callback racing the pause: re-anchor, new latency, advance.
        assert!(!c.sync_to_audio_pts(9.0));
        c.set_output_latency(0.5);
        c.advance_audio(48_000, 48_000);
        sleep(Duration::from_millis(20));
        assert_eq!(c.current_time(), frozen);
        assert_eq!(c.audio_position(), audio_pos);
        assert_eq!(c.output_latency(), 0.05);
        assert_eq!(c.snap_count(), snaps);

        // Resumed: the same calls apply again, from the frozen time.
        c.set_paused(false);
        assert!(c.current_time() >= frozen && c.current_time() < frozen + 0.01);
        assert!(c.sync_to_audio_pts(9.0));
        c.set_output_latency(0.5);
        assert_eq!(c.output_latency(), 0.5);
        assert!(approx(c.audio_position(), 9.0, EPS));
    }

    #[test]
    fn sync_to_audio_pts_and_latency() {
        let c = MasterClock::new();
        c.sync_to_audio_pts(7.25);
        assert!(approx(c.current_time(), 7.25, EPS));
        c.set_output_latency(0.25);
        assert_eq!(c.output_latency(), 0.25);
        c.sync_to_audio_pts(8.0);
        assert!(approx(c.current_time(), 7.75, EPS));
        // Write position moves 0.5 s ahead; audible time follows minus latency.
        c.advance_audio(24_000, 48_000);
        assert!(approx(c.current_time(), 8.25, EPS));
        c.set_output_latency(-1.0);
        assert_eq!(c.output_latency(), 0.0);
    }

    #[test]
    fn clock_is_shareable_across_threads() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<MasterClock>();
        assert_send_sync::<AvSync>();

        let c = Arc::new(MasterClock::new());
        let handles: Vec<_> = (0..4)
            .map(|_| {
                let c = Arc::clone(&c);
                std::thread::spawn(move || {
                    for _ in 0..100 {
                        c.advance_audio(480, 48_000);
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        // 400 * 10 ms.
        assert!(approx(c.current_time(), 4.0, EPS));
    }

    fn running_state(media: f64, at: Instant) -> ClockState {
        ClockState {
            anchor_media: media,
            anchor_instant: at,
            paused: false,
            speed: 1.0,
            audio_pos: media,
            output_latency: 0.0,
            slew: 0.0,
            slew_window: 0.0,
            fresh: false,
            snaps: 0,
        }
    }

    #[test]
    fn audio_jitter_is_slewed_and_drift_snaps() {
        const PERIOD: f64 = 0.021_333;
        let t0 = Instant::now();
        let at = |secs: f64| t0 + Duration::from_secs_f64(secs);

        // A callback 4 ms early: the audio position is 4 ms ahead of the
        // wall clock. No step; the clock speeds up a little instead.
        let mut st = running_state(10.0, t0);
        st.advance_audio(PERIOD, at(PERIOD - 0.004));
        let now = at(PERIOD - 0.004);
        assert!(approx(st.now_media(now), 10.0 + PERIOD - 0.004, 1e-9));
        assert!(st.slew > 0.0);
        // Over the next period a quarter of the error is gone.
        let later = st.now_media(now + Duration::from_secs_f64(PERIOD));
        assert!(approx(later, 10.0 + 2.0 * PERIOD - 0.003, 1e-6), "{later}");

        // A callback 4 ms late: the clock never steps backwards.
        let mut st = running_state(10.0, t0);
        let late = at(PERIOD + 0.004);
        let before = st.now_media(late);
        st.advance_audio(PERIOD, late);
        assert!(st.now_media(late) >= before);
        assert!(st.slew < 0.0);
        let mut last = before;
        for i in 1..100 {
            let t = st.now_media(late + Duration::from_micros(i * 300));
            assert!(t >= last);
            last = t;
        }

        // Alternating ±4 ms bursts: the clock stays smooth and on time.
        let mut st = running_state(10.0, t0);
        let mut wall = 0.0;
        let mut media = 10.0;
        for i in 0..200 {
            wall += PERIOD + if i % 2 == 0 { 0.004 } else { -0.004 };
            media += PERIOD;
            let now = at(wall);
            let before = st.now_media(now);
            st.advance_audio(PERIOD, now);
            let after = st.now_media(now);
            assert!(after >= before - 1e-12, "stepped back at {i}");
            assert!((after - before).abs() < 1e-9, "stepped at {i}");
            assert!((after - media).abs() < AUDIO_JITTER_SECS, "off at {i}");
        }

        // Steady drift converges onto the audio position.
        let mut st = running_state(10.0, t0);
        st.audio_pos += 0.010;
        let mut wall = 0.0;
        for _ in 0..20 {
            wall += PERIOD;
            st.advance_audio(PERIOD, at(wall));
        }
        let now = at(wall);
        assert!(approx(st.now_media(now), st.audio_pos, 0.001));

        // Right after a resync the first advance snaps (it brings the new
        // output latency), even for a small offset.
        let mut st = running_state(10.0, t0);
        st.fresh = true;
        st.output_latency = 0.005;
        st.advance_audio(0.01, at(0.0));
        assert!(approx(st.now_media(at(0.0)), 10.005, 1e-9));
        assert!(!st.fresh);

        // A whole callback off (callbacks faster than real time): snap.
        let mut st = running_state(10.0, t0);
        st.advance_audio(0.01, at(0.0));
        assert!(approx(st.now_media(at(0.0)), 10.01, 1e-9));

        // More than 20 ms off (underrun, seek): snap at once.
        let mut st = running_state(10.0, t0);
        st.advance_audio(0.025, at(0.0));
        assert!(approx(st.now_media(at(0.0)), 10.025, 1e-9));
        assert_eq!(st.slew, 0.0);
        st.audio_pos -= 0.05;
        st.advance_audio(0.0, at(0.0));
        assert!(approx(st.now_media(at(0.0)), 9.975, 1e-9));
    }

    #[test]
    fn decide_present_wait_drop() {
        assert_eq!(decide(1.0, 1.0, 1.0, false), SyncAction::PresentNow);
        assert_eq!(decide(1.0015, 1.0, 1.0, false), SyncAction::PresentNow);
        match decide(1.004, 1.0, 1.0, false) {
            SyncAction::Wait(d) => assert!((d.as_secs_f64() - 0.004).abs() < 1e-6),
            other => panic!("expected Wait, got {other:?}"),
        }
        assert_eq!(decide(0.95, 1.0, 1.0, false), SyncAction::PresentNow);
        assert_eq!(decide(0.9, 1.0, 1.0, false), SyncAction::Drop);
        match decide(1.02, 1.0, 1.0, false) {
            SyncAction::Wait(d) => assert!((d.as_secs_f64() - 0.02).abs() < 1e-6),
            other => panic!("expected Wait, got {other:?}"),
        }
        // Waits are capped.
        assert_eq!(decide(5.0, 1.0, 1.0, false), SyncAction::Wait(MAX_WAIT));
        // At 2x, 40 ms of media is 20 ms of wall time.
        match decide(1.04, 1.0, 2.0, false) {
            SyncAction::Wait(d) => assert!((d.as_secs_f64() - 0.02).abs() < 1e-6),
            other => panic!("expected Wait, got {other:?}"),
        }
        // At 2x the late budget is 80 ms of wall time = 160 ms of media.
        assert_eq!(decide(0.88, 1.0, 2.0, false), SyncAction::PresentNow);
        assert_eq!(decide(0.83, 1.0, 2.0, false), SyncAction::Drop);
        // Below 1x the 1x threshold stays.
        assert_eq!(decide(0.95, 1.0, 0.5, false), SyncAction::PresentNow);
        assert_eq!(decide(0.9, 1.0, 0.5, false), SyncAction::Drop);
        assert_eq!(late_threshold(4.0), LATE_THRESHOLD_SECS * 4.0);
        assert_eq!(late_threshold(f64::NAN), LATE_THRESHOLD_SECS);
        // Paused and early: poll at the cap.
        assert_eq!(decide(1.02, 1.0, 1.0, true), SyncAction::Wait(MAX_WAIT));
        assert_eq!(decide(f64::NAN, 1.0, 1.0, false), SyncAction::PresentNow);
    }

    #[test]
    fn av_sync_against_live_clock() {
        let clock = Arc::new(MasterClock::new());
        clock.set_paused(true);
        clock.set_time(10.0);
        let sync = AvSync::new(Arc::clone(&clock));
        assert!(Arc::ptr_eq(sync.clock(), &clock));

        assert_eq!(sync.evaluate(10.0), SyncAction::PresentNow);
        assert_eq!(sync.evaluate(10.0015), SyncAction::PresentNow);
        assert_eq!(sync.evaluate(10.003), SyncAction::Wait(MAX_WAIT));
        assert_eq!(sync.evaluate(9.95), SyncAction::PresentNow);
        assert_eq!(sync.evaluate(9.9), SyncAction::Drop);
        assert_eq!(sync.evaluate(10.5), SyncAction::Wait(MAX_WAIT));

        clock.set_paused(false);
        match sync.evaluate(10.05) {
            SyncAction::Wait(d) => assert!(d <= Duration::from_millis(50)),
            other => panic!("expected Wait, got {other:?}"),
        }
        sleep(Duration::from_millis(60));
        assert_eq!(sync.evaluate(10.05), SyncAction::PresentNow);
        sleep(Duration::from_millis(100));
        assert_eq!(sync.evaluate(10.05), SyncAction::Drop);
    }

    #[test]
    fn snapshot_matches_the_single_getters() {
        let c = MasterClock::new();
        c.set_paused(true);
        c.set_time(12.5);
        c.set_speed(2.0);
        assert_eq!(c.snapshot(), (12.5, 2.0, true));
        c.set_paused(false);
        let (t, speed, paused) = c.snapshot();
        assert!((12.5..12.6).contains(&t), "t = {t}");
        assert_eq!(speed, 2.0);
        assert!(!paused);
        let later = c.current_time();
        assert!(later >= t);
    }

    #[test]
    fn lateness_and_snap_counts() {
        let clock = Arc::new(MasterClock::new());
        clock.set_paused(true);
        clock.set_time(10.0);
        let sync = AvSync::new(Arc::clone(&clock));
        let (action, ahead) = sync.evaluate_with_lateness(9.95);
        assert_eq!(action, SyncAction::PresentNow);
        assert!(approx(-ahead * 1000.0, 50.0, 1e-6), "late {}", -ahead * 1000.0);
        let (action, ahead) = sync.evaluate_with_lateness(9.9);
        assert_eq!(action, SyncAction::Drop);
        assert!(ahead < -0.08);
        assert_eq!(sync.evaluate_with_lateness(f64::NAN), (SyncAction::PresentNow, 0.0));

        let clock = MasterClock::new();
        assert_eq!(clock.snap_count(), 0);
        clock.sync_to_audio_pts(1.0);
        assert_eq!(clock.snap_count(), 1);
        // The first advance after a sync snaps (fresh timeline) ...
        clock.advance_audio(480, 48_000);
        assert_eq!(clock.snap_count(), 2);
        // ... a jump of a whole second snaps again.
        clock.advance_audio(48_000, 48_000);
        assert_eq!(clock.snap_count(), 3);
        clock.set_output_latency(0.025);
        assert!(approx(clock.output_latency_secs(), 0.025, 1e-12));
    }

    #[test]
    fn slew_expires_after_its_window() {
        const PERIOD: f64 = 0.021_333;
        let t0 = Instant::now();
        let at = |secs: f64| t0 + Duration::from_secs_f64(secs);

        // A callback 4 ms early starts a positive trim ...
        let mut st = running_state(10.0, t0);
        let now = at(PERIOD - 0.004);
        st.advance_audio(PERIOD, now);
        assert!(st.slew > 0.0);
        assert!(st.slew_window > 0.0 && st.slew_window <= MAX_SLEW_WINDOW_SECS);
        let start = st.now_media(now);
        let correction = st.slew * st.slew_window;
        // ... then the audio stalls for a whole second: the clock gains the
        // one-period correction and then runs at exactly 1x, instead of
        // running 1 s * (1 + slew) ahead.
        let stalled = st.now_media(now + Duration::from_secs(1));
        assert!(approx(stalled - start, 1.0 + correction, 1e-9), "{stalled}");
        assert!(correction < 0.004 * AUDIO_SLEW_GAIN + 1e-9);
        // After the window the rate is exactly 1.0.
        let a = st.now_media(now + Duration::from_millis(500));
        let b = st.now_media(now + Duration::from_millis(600));
        assert!(approx(b - a, 0.1, 1e-9));

        // A late callback (negative trim) stops slowing the clock too.
        let mut st = running_state(10.0, t0);
        let late = at(PERIOD + 0.004);
        st.advance_audio(PERIOD, late);
        assert!(st.slew < 0.0);
        let a = st.now_media(late + Duration::from_millis(300));
        let b = st.now_media(late + Duration::from_millis(400));
        assert!(approx(b - a, 0.1, 1e-9));

        // A speed change keeps only what is left of the window.
        let mut st = running_state(10.0, t0);
        let now = at(PERIOD - 0.004);
        st.advance_audio(PERIOD, now);
        let window = st.slew_window;
        let later = now + Duration::from_secs_f64(window / 2.0);
        let m = st.now_media(later);
        st.anchor(m, later);
        assert!(approx(st.slew_window, window / 2.0, 1e-9));
        let past = later + Duration::from_secs_f64(window);
        st.anchor(st.now_media(past), past);
        assert_eq!(st.slew_window, 0.0);
        assert_eq!(st.slew, 0.0);
    }
}
