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
    /// Running, but what shows the picture is not yet: see
    /// [`MasterClock::hold`].
    held: bool,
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
        if self.paused || self.held {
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

    /// Anchor the audio position at `pts` and the clock at the audible time.
    fn sync_to_audio(&mut self, pts: f64, now: Instant) {
        self.audio_pos = pts;
        let media = (pts - self.output_latency).max(0.0);
        self.snap(media, now);
        self.fresh = true;
        self.snaps = self.snaps.wrapping_add(1);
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
    /// [`MasterClock::present_lead`] as `f64` bits (wall seconds).
    present_lead_bits: std::sync::atomic::AtomicU64,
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
                held: false,
                speed: 1.0,
                audio_pos: 0.0,
                output_latency: 0.0,
                slew: 0.0,
                slew_window: 0.0,
                fresh: true,
                snaps: 0,
            }),
            present_lead_bits: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// How long before its time a picture is handed to the presenter (wall
    /// seconds, 0 by default). A presenter that queues pictures with their
    /// display time (Android's `eglPresentationTimeANDROID`) sets about
    /// its compositor's latency, so each picture reaches the screen on the
    /// refresh it belongs to instead of a couple of refreshes late; the
    /// due time of a picture is [`MasterClock::due_in`].
    pub fn set_present_lead(&self, secs: f64) {
        let secs = if secs.is_finite() {
            secs.clamp(0.0, MAX_PRESENT_LEAD_SECS)
        } else {
            0.0
        };
        self.present_lead_bits
            .store(secs.to_bits(), std::sync::atomic::Ordering::Relaxed);
    }

    /// See [`MasterClock::set_present_lead`].
    pub fn present_lead(&self) -> f64 {
        f64::from_bits(
            self.present_lead_bits
                .load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Wall seconds until the picture at `pts` is due (0 when due or late,
    /// paused, or for a non-finite `pts`).
    pub fn due_in(&self, pts: f64) -> f64 {
        let (now, speed, paused) = self.snapshot();
        if paused || !pts.is_finite() || !now.is_finite() {
            return 0.0;
        }
        ((pts - now) / speed.max(MIN_SPEED)).max(0.0)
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

    /// Keeps the time where it is while playback has begun but a pipeline that
    /// takes picture and sound together still comes up. Unlike a pause, the
    /// audio output goes on handing its sound over, and sets the time by it.
    pub fn hold(&self, held: bool) {
        let mut st = self.lock();
        if st.held != held {
            let now = Instant::now();
            let time = st.now_media(now);
            st.held = held;
            st.anchor(time, now);
        }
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
        let now = Instant::now();
        let mut st = self.lock();
        if st.paused {
            return false;
        }
        st.sync_to_audio(sanitize(pts_secs), now);
        true
    }

    /// What an audio device callback needs before it renders, read under one
    /// lock: `(paused, speed, audio_position)`.
    pub fn audio_view(&self) -> (bool, f64, f64) {
        let st = self.lock();
        (st.paused, st.speed, st.audio_pos)
    }

    /// Everything an audio device callback tells the clock, under one lock
    /// (the callback runs on a real-time thread; the video thread contends
    /// for the same lock): the output latency first (so a re-anchor uses
    /// this callback's latency, not the previous one's), then
    /// `resync_to` (an audio position to re-anchor at, as
    /// [`MasterClock::sync_to_audio_pts`]), then `frames` more frames played
    /// at `rate` (as [`MasterClock::advance_audio`]).
    ///
    /// Ignored while paused. Returns whether a requested re-anchor happened
    /// and the clock's time after the update.
    pub fn on_audio_callback(
        &self,
        resync_to: Option<f64>,
        latency: f64,
        frames: u64,
        rate: u32,
    ) -> (bool, f64) {
        let now = Instant::now();
        let mut st = self.lock();
        if st.paused {
            return (false, st.now_media(now));
        }
        st.output_latency = if latency.is_finite() {
            latency.max(0.0)
        } else {
            0.0
        };
        let synced = match resync_to {
            Some(pts) => {
                st.sync_to_audio(sanitize(pts), now);
                true
            }
            None => false,
        };
        if rate > 0 {
            st.advance_audio(frames as f64 / f64::from(rate), now);
        }
        (synced, st.now_media(now))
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
/// Longest [`MasterClock::set_present_lead`].
pub const MAX_PRESENT_LEAD_SECS: f64 = 0.060;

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
        let lead = self.clock.present_lead();
        (decide(frame_pts, now, speed, paused, lead), ahead)
    }
}

/// `lead`: wall seconds before its time a picture is handed over (see
/// [`MasterClock::set_present_lead`]); never while paused.
fn decide(frame_pts: f64, now: f64, speed: f64, paused: bool, lead: f64) -> SyncAction {
    if !frame_pts.is_finite() {
        return SyncAction::PresentNow;
    }
    let lead_media = if paused {
        0.0
    } else {
        lead * speed.max(MIN_SPEED)
    };
    let ahead = frame_pts - now - lead_media;
    if ahead > EARLY_THRESHOLD_SECS {
        if paused {
            // The clock will not move until resumed: poll at the cap.
            return SyncAction::Wait(MAX_WAIT);
        }
        // Media seconds -> wall seconds at the current speed.
        let wall = ahead / speed.max(MIN_SPEED);
        let wait = Duration::try_from_secs_f64(wall).unwrap_or(MAX_WAIT);
        SyncAction::Wait(wait.min(MAX_WAIT))
    } else if now - frame_pts > late_threshold(speed) {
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
    let speed = if speed.is_finite() {
        speed.max(1.0)
    } else {
        1.0
    };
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
        let resumed = Instant::now();
        c.set_paused(false);
        let t = c.current_time();
        // Bounded by the wall time that really passed, not by a guess at it.
        assert!(t >= frozen && t <= frozen + resumed.elapsed().as_secs_f64() + 1e-3);
        assert!(c.sync_to_audio_pts(9.0));
        c.set_output_latency(0.5);
        assert_eq!(c.output_latency(), 0.5);
        assert!(approx(c.audio_position(), 9.0, EPS));
    }

    #[test]
    fn one_audio_callback_update_uses_its_own_latency() {
        let c = MasterClock::new();
        c.set_time(1.0);
        c.set_output_latency(0.5);
        // Re-anchor at 10 s with this callback's 0.1 s latency (not the old
        // 0.5 s), then 0.2 s played: audible = 10.2 - 0.1.
        let (synced, now) = c.on_audio_callback(Some(10.0), 0.1, 9_600, 48_000);
        assert!(synced);
        assert!(approx(now, 10.1, EPS), "now = {now}");
        assert_eq!(c.output_latency(), 0.1);
        assert!(approx(c.audio_position(), 10.2, 1e-9));
        let (paused, speed, pos) = c.audio_view();
        assert!(!paused);
        assert_eq!(speed, 1.0);
        assert!(approx(pos, 10.2, 1e-9));
        // No re-anchor asked: only the advance.
        let (synced, _) = c.on_audio_callback(None, 0.1, 4_800, 48_000);
        assert!(!synced);
        assert!(approx(c.audio_position(), 10.3, 1e-9));
        // Paused: nothing moves.
        c.set_paused(true);
        let frozen = c.current_time();
        let (synced, now) = c.on_audio_callback(Some(50.0), 0.3, 48_000, 48_000);
        assert!(!synced);
        assert_eq!(now, frozen);
        assert!(approx(c.audio_position(), 10.3, 1e-9));
        assert_eq!(c.output_latency(), 0.1);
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
            held: false,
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
    fn present_lead_hands_pictures_over_early_but_never_moves_lateness() {
        // 30 ms lead: a picture 25 ms ahead is handed over now, one 40 ms
        // ahead waits the 10 ms beyond the lead.
        assert_eq!(
            decide(1.025, 1.0, 1.0, false, 0.030),
            SyncAction::PresentNow
        );
        match decide(1.040, 1.0, 1.0, false, 0.030) {
            SyncAction::Wait(d) => assert!((d.as_secs_f64() - 0.010).abs() < 1e-6, "{d:?}"),
            other => panic!("{other:?}"),
        }
        // At 2x the lead covers twice the media time.
        assert_eq!(
            decide(1.055, 1.0, 2.0, false, 0.030),
            SyncAction::PresentNow
        );
        // Lateness is measured against the clock alone.
        assert_eq!(decide(0.95, 1.0, 1.0, false, 0.030), SyncAction::PresentNow);
        assert_eq!(decide(0.9, 1.0, 1.0, false, 0.030), SyncAction::Drop);
        // Paused: no lead (the clock does not move).
        assert_eq!(
            decide(1.025, 1.0, 1.0, true, 0.030),
            SyncAction::Wait(MAX_WAIT)
        );
    }

    #[test]
    fn present_lead_is_clamped_and_due_in_follows_the_clock() {
        let c = MasterClock::new();
        assert_eq!(c.present_lead(), 0.0);
        c.set_present_lead(0.025);
        assert_eq!(c.present_lead(), 0.025);
        c.set_present_lead(5.0);
        assert_eq!(c.present_lead(), MAX_PRESENT_LEAD_SECS);
        c.set_present_lead(f64::NAN);
        assert_eq!(c.present_lead(), 0.0);
        c.set_time(10.0);
        c.set_paused(true);
        assert_eq!(c.due_in(10.5), 0.0);
        c.set_paused(false);
        let due = c.due_in(10.5);
        assert!(due > 0.45 && due <= 0.5, "{due}");
        assert_eq!(c.due_in(9.0), 0.0);
        assert_eq!(c.due_in(f64::NAN), 0.0);
    }

    #[test]
    fn decide_present_wait_drop() {
        assert_eq!(decide(1.0, 1.0, 1.0, false, 0.0), SyncAction::PresentNow);
        assert_eq!(decide(1.0015, 1.0, 1.0, false, 0.0), SyncAction::PresentNow);
        match decide(1.004, 1.0, 1.0, false, 0.0) {
            SyncAction::Wait(d) => assert!((d.as_secs_f64() - 0.004).abs() < 1e-6),
            other => panic!("expected Wait, got {other:?}"),
        }
        assert_eq!(decide(0.95, 1.0, 1.0, false, 0.0), SyncAction::PresentNow);
        assert_eq!(decide(0.9, 1.0, 1.0, false, 0.0), SyncAction::Drop);
        match decide(1.02, 1.0, 1.0, false, 0.0) {
            SyncAction::Wait(d) => assert!((d.as_secs_f64() - 0.02).abs() < 1e-6),
            other => panic!("expected Wait, got {other:?}"),
        }
        // Waits are capped.
        assert_eq!(
            decide(5.0, 1.0, 1.0, false, 0.0),
            SyncAction::Wait(MAX_WAIT)
        );
        // At 2x, 40 ms of media is 20 ms of wall time.
        match decide(1.04, 1.0, 2.0, false, 0.0) {
            SyncAction::Wait(d) => assert!((d.as_secs_f64() - 0.02).abs() < 1e-6),
            other => panic!("expected Wait, got {other:?}"),
        }
        // At 2x the late budget is 80 ms of wall time = 160 ms of media.
        assert_eq!(decide(0.88, 1.0, 2.0, false, 0.0), SyncAction::PresentNow);
        assert_eq!(decide(0.83, 1.0, 2.0, false, 0.0), SyncAction::Drop);
        // Below 1x the 1x threshold stays.
        assert_eq!(decide(0.95, 1.0, 0.5, false, 0.0), SyncAction::PresentNow);
        assert_eq!(decide(0.9, 1.0, 0.5, false, 0.0), SyncAction::Drop);
        assert_eq!(late_threshold(4.0), LATE_THRESHOLD_SECS * 4.0);
        assert_eq!(late_threshold(f64::NAN), LATE_THRESHOLD_SECS);
        // Paused and early: poll at the cap.
        assert_eq!(
            decide(1.02, 1.0, 1.0, true, 0.0),
            SyncAction::Wait(MAX_WAIT)
        );
        assert_eq!(
            decide(f64::NAN, 1.0, 1.0, false, 0.0),
            SyncAction::PresentNow
        );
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

        // Running: the clock follows wall time, and a busy machine can sleep far longer than
        // asked (a macOS CI runner overslept 60 ms by more than 70). So nothing here assumes how
        // long a sleep took: each answer is checked against how far ahead of the clock the same
        // reading says the frame was, and the frame must go from waiting to dropped as time passes.
        clock.set_paused(false);
        let pts = 10.05;
        let check = || {
            let (action, ahead) = sync.evaluate_with_lateness(pts);
            if ahead > EARLY_THRESHOLD_SECS {
                match action {
                    SyncAction::Wait(d) => assert!(
                        d <= MAX_WAIT && d.as_secs_f64() <= ahead + 1e-6,
                        "waits {d:?} for a frame {ahead} s ahead"
                    ),
                    other => panic!("{ahead} s ahead: expected Wait, got {other:?}"),
                }
            } else if -ahead > late_threshold(1.0) {
                assert_eq!(action, SyncAction::Drop, "{ahead} s ahead");
            } else {
                assert_eq!(action, SyncAction::PresentNow, "{ahead} s ahead");
            }
            action
        };
        let started = std::time::Instant::now();
        let mut seen = vec![check()];
        while *seen.last().unwrap() != SyncAction::Drop {
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "the running clock never passed the frame: {seen:?}"
            );
            sleep(Duration::from_millis(4));
            let action = check();
            // Time only moves forward: never back to waiting, never back from dropped.
            let rank = |a: &SyncAction| match a {
                SyncAction::Wait(_) => 0,
                SyncAction::PresentNow => 1,
                SyncAction::Drop => 2,
            };
            assert!(
                rank(&action) >= rank(seen.last().unwrap()),
                "{seen:?} then {action:?}"
            );
            if rank(&action) > rank(seen.last().unwrap()) {
                seen.push(action);
            }
        }
        // About 130 ms of wall time must have passed (50 ms ahead to 80 ms late), not less.
        assert!(
            started.elapsed() >= Duration::from_millis(120),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn snapshot_matches_the_single_getters() {
        let c = MasterClock::new();
        c.set_paused(true);
        c.set_time(12.5);
        c.set_speed(2.0);
        assert_eq!(c.snapshot(), (12.5, 2.0, true));
        let resumed = Instant::now();
        c.set_paused(false);
        let (t, speed, paused) = c.snapshot();
        let wall = resumed.elapsed().as_secs_f64();
        assert!(
            t >= 12.5 && t <= 12.5 + 2.0 * wall + 1e-3,
            "t = {t}, wall = {wall}"
        );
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
        assert!(
            approx(-ahead * 1000.0, 50.0, 1e-6),
            "late {}",
            -ahead * 1000.0
        );
        let (action, ahead) = sync.evaluate_with_lateness(9.9);
        assert_eq!(action, SyncAction::Drop);
        assert!(ahead < -0.08);
        assert_eq!(
            sync.evaluate_with_lateness(f64::NAN),
            (SyncAction::PresentNow, 0.0)
        );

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

    /// Drives a clock from a simulated Android output the way
    /// `audio::Inner::render` does (latency `chunk + device latency`, then
    /// advance by the chunk), with the device latency from `latency`.
    /// Returns the snaps after the first (fresh) advance and the largest
    /// distance between the clock and the media really heard.
    fn drive_android_clock(
        mut sim: crate::audio::playhead::tests::SimOutput,
        writes: usize,
        mut latency: impl FnMut(&crate::audio::playhead::tests::SimWrite) -> f64,
    ) -> (u64, f64) {
        let t0 = Instant::now();
        let at = |ns: i64| t0 + Duration::from_nanos(ns as u64);
        let rate = f64::from(sim.rate);
        let chunk = sim.chunk as f64 / rate;
        let media = |frame: f64| 10.0 + frame / rate;
        let first = sim.next();
        let mut st = running_state(media(first.presented), at(first.now_ns));
        st.audio_pos = media(first.written as f64);
        st.fresh = true;
        let mut w = first;
        let mut worst = 0.0f64;
        let mut snaps_after_first = 0;
        for i in 0..writes {
            if i > 0 {
                w = sim.next();
            }
            let now = at(w.now_ns);
            st.output_latency = chunk + latency(&w);
            let before = st.snaps;
            st.advance_audio(chunk, now);
            if i > 0 {
                snaps_after_first += st.snaps - before;
            }
            if i > 50 {
                worst = worst.max((st.now_media(now) - media(w.presented)).abs());
            }
        }
        (snaps_after_first, worst)
    }

    #[test]
    fn android_timestamp_jitter_never_snaps_the_clock() {
        use crate::audio::playhead::tests::{raw_latency, SimOutput};
        use crate::audio::playhead::LatencyTracker;

        // 60 s of 20 ms writes into a 100 ms buffer, timestamps updated
        // every 40 ms and stamped ±3 ms off, the writer waking up to 6 ms
        // late; then a deep buffer like power-saving mode's (600 ms, 80 ms
        // writes, timestamps updated every 60 ms).
        let normal = |seed| SimOutput::new(seed);
        let deep = |seed| {
            let mut sim = SimOutput::new(seed);
            sim.chunk = 3_840;
            sim.buffer = 28_800;
            sim.ts_period_ns = 60_000_000;
            sim
        };
        for (seed, make) in [
            (1, &normal as &dyn Fn(u64) -> SimOutput),
            (2, &normal),
            (3, &deep),
            (4, &deep),
        ] {
            let sim = make(seed);
            let rate = sim.rate;
            let bias = sim.ts_period_ns as f64 * 1e-9 / 2.0 + 0.010;
            let mut tracker = LatencyTracker::new(rate);
            tracker.restarted(SimOutput::START_NS);
            let (snaps, worst) = drive_android_clock(sim, 3_000, |w| {
                tracker.latency(w.written, w.read, Some(w.timestamp), w.now_ns)
            });
            assert_eq!(snaps, 0, "seed {seed}");
            // A near-constant bias: half the timestamp period, on average.
            assert!(worst < bias, "seed {seed}: {worst}");

            // The raw per-timestamp latency the output reported before
            // swings past the jitter window and snaps the clock.
            let (raw_snaps, _) = drive_android_clock(make(seed), 3_000, |w| raw_latency(w, rate));
            assert!(raw_snaps > 5, "seed {seed}: {raw_snaps}");
        }
    }

    #[test]
    fn a_real_android_latency_step_is_one_adjustment() {
        use crate::audio::playhead::tests::SimOutput;
        use crate::audio::playhead::LatencyTracker;

        // The device stalls 150 ms after 10 s (an underrun, a route change):
        // the clock steps back once, then follows smoothly again.
        let mut sim = SimOutput::new(9);
        sim.stall_at_ns = Some(SimOutput::START_NS + 10_000_000_000);
        sim.stall_ns = 150_000_000;
        let mut tracker = LatencyTracker::new(sim.rate);
        tracker.restarted(SimOutput::START_NS);
        let (snaps, worst) = drive_android_clock(sim, 1_500, |w| {
            tracker.latency(w.written, w.read, Some(w.timestamp), w.now_ns)
        });
        assert_eq!(snaps, 1);
        // Ahead by the stall only until the write that ends it.
        assert!(worst < 0.2, "{worst}");
    }
}
