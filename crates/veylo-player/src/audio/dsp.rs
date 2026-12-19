//! Cinema audio DSP for the output: Dialogue Boost, Smart Night Mode
//! (dynamic range compression) and Headphone Spatial Audio (a 5.1/7.1 ->
//! binaural virtualiser and a stereo crossfeed). Pure Rust, no allocation on
//! the per-sample path, every state guarded against NaN / infinities.
//!
//! The work is split by where the signal has the layout it needs:
//!
//! * [`SourceDsp`] runs where frames are pushed, on the *source* layout at the
//!   stream rate, because the centre channel and the surround positions only
//!   exist before the stereo downmix;
//! * [`NightMode`] runs in the device callback on what is about to be heard,
//!   at the device rate, right before volume and the soft limiter.
//!
//! Every setting change ramps (gain smoothing, crossfades), so turning a
//! feature on or off mid-playback never clicks.

use super::mix::{
    centre_index, layout, stereo_downmix_norm, stereo_downmix_peak, Pos, CENTRE_DOWNMIX_WEIGHT,
};

const K: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Highest Dialogue Boost, in dB.
pub const MAX_DIALOGUE_BOOST_DB: f32 = 12.0;

/// Lowest ReplayGain / loudness trim, in dB.
pub const MIN_REPLAY_GAIN_DB: f32 = -24.0;
/// Highest ReplayGain / loudness trim, in dB.
pub const MAX_REPLAY_GAIN_DB: f32 = 12.0;

/// Number of bands in the 5-band graphic/peaking EQ.
pub const EQ_BANDS: usize = 5;
/// Centre frequencies of the 5-band graphic/peaking EQ, in Hz.
pub const EQ_FREQS_HZ: [f32; EQ_BANDS] = [60.0, 250.0, 1_000.0, 4_000.0, 12_000.0];
/// Lowest gain for each EQ band, in dB.
pub const MIN_EQ_GAIN_DB: f32 = -12.0;
/// Highest gain for each EQ band, in dB.
pub const MAX_EQ_GAIN_DB: f32 = 12.0;

/// User-facing audio enhancement settings.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AudioDspSettings {
    /// Discrete center-channel boost (0.0..=12.0 dB) for multichannel,
    /// plus gentle vocal-band (300 Hz - 3.4 kHz) presence boost on stereo.
    pub dialogue_boost_db: f32,
    /// Smart Night Mode (envelope-following Dynamic Range Compression).
    pub night_mode: bool,
    /// Headphone Spatial Audio (5.1->2.0 binaural ITD/ILD + natural crossfeed).
    pub spatial_audio: bool,
    /// ReplayGain / loudness trim (-24.0..=12.0 dB). 0.0 is an exact bypass.
    pub replay_gain_db: f32,
    /// 5-band graphic/peaking EQ gains in dB (60 Hz, 250 Hz, 1 kHz, 4 kHz,
    /// 12 kHz), each clamped to -12.0..=12.0 dB. All zeros is an exact bypass.
    pub eq_gains_db: [f32; EQ_BANDS],
}

impl Default for AudioDspSettings {
    fn default() -> Self {
        Self {
            dialogue_boost_db: 0.0,
            night_mode: false,
            spatial_audio: false,
            replay_gain_db: 0.0,
            eq_gains_db: [0.0; EQ_BANDS],
        }
    }
}

impl AudioDspSettings {
    /// The settings with `dialogue_boost_db` clamped to
    /// `0.0..=`[`MAX_DIALOGUE_BOOST_DB`], `replay_gain_db` clamped to
    /// [`MIN_REPLAY_GAIN_DB`]`..=`[`MAX_REPLAY_GAIN_DB`], and each EQ band
    /// clamped to [`MIN_EQ_GAIN_DB`]`..=`[`MAX_EQ_GAIN_DB`] (NaN / infinite
    /// values become 0).
    pub fn sanitized(self) -> Self {
        let db = if self.dialogue_boost_db.is_finite() {
            self.dialogue_boost_db.clamp(0.0, MAX_DIALOGUE_BOOST_DB)
        } else {
            0.0
        };
        let replay_gain_db = if self.replay_gain_db.is_finite() {
            self.replay_gain_db
                .clamp(MIN_REPLAY_GAIN_DB, MAX_REPLAY_GAIN_DB)
        } else {
            0.0
        };
        let mut eq_gains_db = [0.0; EQ_BANDS];
        for (dst, src) in eq_gains_db.iter_mut().zip(self.eq_gains_db) {
            *dst = if src.is_finite() {
                src.clamp(MIN_EQ_GAIN_DB, MAX_EQ_GAIN_DB)
            } else {
                0.0
            };
        }
        Self {
            dialogue_boost_db: db,
            replay_gain_db,
            eq_gains_db,
            ..self
        }
    }
}

/// Values this small (far below audibility, but still normal floats) are
/// flushed to zero before a filter's feedback path could decay them into
/// subnormals.
fn flush_denormal(v: f32) -> f32 {
    if v.abs() < 1e-30 {
        0.0
    } else {
        v
    }
}

fn finite_or_zero(x: f32) -> f32 {
    if x.is_finite() {
        x
    } else {
        0.0
    }
}

fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

/// Sanitised sample rate (`0` would divide by zero in every coefficient).
fn rate_hz(rate: u32) -> f32 {
    rate.max(1_000) as f32
}

/// One-pole smoothing / time-constant coefficient: `exp(-1 / (secs * rate))`.
fn time_coef(secs: f32, rate: u32) -> f32 {
    (-1.0 / (secs * rate_hz(rate))).exp()
}

// ---------------------------------------------------------------------------
// Building blocks
// ---------------------------------------------------------------------------

/// First-order low-pass: `y += a * (x - y)`. Unity gain at DC.
#[derive(Debug, Clone, Copy)]
struct OnePoleLp {
    a: f32,
    y: f32,
}

impl OnePoleLp {
    fn new(cutoff_hz: f32, rate: u32) -> Self {
        let fs = rate_hz(rate);
        let fc = cutoff_hz.min(0.45 * fs);
        Self {
            a: 1.0 - (-std::f32::consts::TAU * fc / fs).exp(),
            y: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        self.y = flush_denormal(self.y + self.a * (x - self.y));
        if !self.y.is_finite() {
            self.y = 0.0;
        }
        self.y
    }

    fn reset(&mut self) {
        self.y = 0.0;
    }
}

/// Room for the longest delay (0.55 ms) at 192 kHz, plus interpolation.
const DELAY_CAP: usize = 128;

/// Fixed ring-buffer delay line with a fractional (linearly interpolated)
/// delay. No allocation: the buffer is an inline array.
#[derive(Debug, Clone, Copy)]
struct FracDelay {
    buf: [f32; DELAY_CAP],
    pos: usize,
    whole: usize,
    frac: f32,
}

impl FracDelay {
    fn new(secs: f32, rate: u32) -> Self {
        let samples = (secs * rate_hz(rate)).clamp(0.0, (DELAY_CAP - 2) as f32);
        Self {
            buf: [0.0; DELAY_CAP],
            pos: 0,
            whole: samples.floor() as usize,
            frac: samples.fract(),
        }
    }

    #[cfg(test)]
    fn delay_samples(&self) -> f32 {
        self.whole as f32 + self.frac
    }

    fn process(&mut self, x: f32) -> f32 {
        self.buf[self.pos] = finite_or_zero(x);
        let at = |back: usize| self.buf[(self.pos + DELAY_CAP - back) % DELAY_CAP];
        let a = at(self.whole);
        let b = at(self.whole + 1);
        self.pos = (self.pos + 1) % DELAY_CAP;
        a + (b - a) * self.frac
    }

    fn reset(&mut self) {
        self.buf = [0.0; DELAY_CAP];
        self.pos = 0;
    }
}

/// RBJ peaking-EQ biquad, transposed direct form II.
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn peaking(rate: u32, f0: f32, q: f32, gain_db: f32) -> Self {
        let fs = f64::from(rate_hz(rate));
        let f0 = f64::from(f0).min(0.45 * fs);
        let a = 10f64.powf(f64::from(gain_db) / 40.0);
        let w0 = std::f64::consts::TAU * f0 / fs;
        let alpha = w0.sin() / (2.0 * f64::from(q));
        let cos = w0.cos();
        let a0 = 1.0 + alpha / a;
        Self {
            b0: ((1.0 + alpha * a) / a0) as f32,
            b1: (-2.0 * cos / a0) as f32,
            b2: ((1.0 - alpha * a) / a0) as f32,
            a1: (-2.0 * cos / a0) as f32,
            a2: ((1.0 - alpha / a) / a0) as f32,
            z1: 0.0,
            z2: 0.0,
        }
    }

    /// New coefficients, filter state kept (smooth retuning).
    fn retune(&mut self, other: &Biquad) {
        self.b0 = other.b0;
        self.b1 = other.b1;
        self.b2 = other.b2;
        self.a1 = other.a1;
        self.a2 = other.a2;
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        // A decaying tail must not sink into subnormals (100x slower on
        // many CPUs, in the audio path).
        self.z1 = flush_denormal(self.b1 * x - self.a1 * y + self.z2);
        self.z2 = flush_denormal(self.b2 * x - self.a2 * y);
        if !(y.is_finite() && self.z1.is_finite() && self.z2.is_finite()) {
            self.reset();
            return 0.0;
        }
        y
    }

    fn reset(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
}

// ---------------------------------------------------------------------------
// Dialogue Boost
// ---------------------------------------------------------------------------

/// Centre of the stereo vocal presence boost.
const VOCAL_FREQ_HZ: f32 = 1_500.0;
const VOCAL_Q: f32 = 0.85;
/// The stereo EQ gets this share of the Dialogue Boost in dB...
const VOCAL_GAIN_SHARE: f32 = 0.65;
/// ...and never more than this.
const VOCAL_MAX_DB: f32 = 8.0;
/// Below this Dialogue Boost the stereo EQ stays out of the path.
const VOCAL_MIN_BOOST_DB: f32 = 0.1;
/// The stereo EQ gain moves at most this far per pushed block.
const VOCAL_STEP_DB: f32 = 0.5;
/// Time constant of the centre-gain smoothing.
const CENTRE_SMOOTH_SECS: f32 = 0.015;
/// Time constant of the ReplayGain linear-gain smoothing.
const REPLAY_GAIN_SMOOTH_SECS: f32 = 0.015;
/// Quality factor for each band of the 5-band peaking EQ.
const EQ_Q: f32 = 1.0;
/// Each EQ band moves at most this far per pushed block.
const EQ_STEP_DB: f32 = 0.5;
/// Maximum channels processed inline by the 5-band EQ (no allocation).
const MAX_EQ_CHANNELS: usize = 8;

/// Target gain of the stereo vocal-band EQ for a Dialogue Boost.
fn vocal_eq_db(boost_db: f32) -> f32 {
    if boost_db > VOCAL_MIN_BOOST_DB {
        (boost_db * VOCAL_GAIN_SHARE).min(VOCAL_MAX_DB)
    } else {
        0.0
    }
}

// ---------------------------------------------------------------------------
// Headphone Spatial Audio
// ---------------------------------------------------------------------------

/// Interaural time delay of a front speaker (+-30 deg) to the far ear.
pub const FRONT_ITD_SECS: f32 = 0.000_22;
/// Interaural time delay of a surround speaker (+-110 deg) to the far ear.
pub const SURROUND_ITD_SECS: f32 = 0.000_55;
/// Head-shadow low-pass on the far ear.
const HEAD_SHADOW_HZ: f32 = 2_500.0;
/// Pinna / rear high shelf corner on the surrounds.
const REAR_SHELF_HZ: f32 = 6_000.0;
/// Level of the surrounds above [`REAR_SHELF_HZ`] (-6 dB): front/back depth.
const REAR_SHELF_GAIN: f32 = 0.5;
/// Broadband far-ear level of a front speaker.
const FAR_FRONT: f32 = 0.7;
/// Broadband far-ear level of a surround speaker.
const FAR_SURROUND: f32 = 0.6;
/// LFE level in both ears (anchors the bass that a stereo downmix drops).
const LFE_LEVEL: f32 = 0.35;

/// Crossfeed: delay, low-pass corner and level of the opposite channel.
const CROSSFEED_SECS: f32 = 0.000_30;
const CROSSFEED_HZ: f32 = 700.0;
const CROSSFEED_DB: f32 = -9.0;

/// Spatial on/off crossfade length.
const SPATIAL_FADE_SECS: f32 = 0.03;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Left,
    Right,
    Centre,
    RearCentre,
    Lfe,
    SurroundLeft,
    SurroundRight,
}

fn role(pos: Pos) -> Role {
    match pos {
        Pos::FrontLeft => Role::Left,
        Pos::FrontRight => Role::Right,
        Pos::FrontCentre => Role::Centre,
        Pos::RearCentre => Role::RearCentre,
        Pos::Lfe => Role::Lfe,
        Pos::RearLeft | Pos::SideLeft | Pos::Other(true) => Role::SurroundLeft,
        Pos::RearRight | Pos::SideRight | Pos::Other(false) => Role::SurroundRight,
    }
}

/// 5.1 / 7.1 -> 2.0 binaural virtualiser: every speaker reaches the near
/// ear directly and the far ear late (ITD) and duller (ILD head shadow);
/// surrounds lose some top end (rear depth); centre and LFE sit in the
/// middle of the head.
#[derive(Debug, Clone)]
struct Binaural {
    routes: Vec<(usize, Role)>,
    routes_for: usize,
    norm: f32,
    /// Front left heard at the right ear, and vice versa.
    front_to_r: FracDelay,
    front_to_l: FracDelay,
    sur_to_r: FracDelay,
    sur_to_l: FracDelay,
    shadow_front_r: OnePoleLp,
    shadow_front_l: OnePoleLp,
    shadow_sur_r: OnePoleLp,
    shadow_sur_l: OnePoleLp,
    shelf_l: OnePoleLp,
    shelf_r: OnePoleLp,
}

impl Binaural {
    fn new(rate: u32) -> Self {
        let front = FracDelay::new(FRONT_ITD_SECS, rate);
        let sur = FracDelay::new(SURROUND_ITD_SECS, rate);
        let shadow = OnePoleLp::new(HEAD_SHADOW_HZ, rate);
        let shelf = OnePoleLp::new(REAR_SHELF_HZ, rate);
        Self {
            routes: Vec::with_capacity(16),
            routes_for: 0,
            norm: 1.0,
            front_to_r: front,
            front_to_l: front,
            sur_to_r: sur,
            sur_to_l: sur,
            shadow_front_r: shadow,
            shadow_front_l: shadow,
            shadow_sur_r: shadow,
            shadow_sur_l: shadow,
            shelf_l: shelf,
            shelf_r: shelf,
        }
    }

    fn reset(&mut self) {
        for d in [
            &mut self.front_to_r,
            &mut self.front_to_l,
            &mut self.sur_to_r,
            &mut self.sur_to_l,
        ] {
            d.reset();
        }
        for lp in [
            &mut self.shadow_front_r,
            &mut self.shadow_front_l,
            &mut self.shadow_sur_r,
            &mut self.shadow_sur_l,
            &mut self.shelf_l,
            &mut self.shelf_r,
        ] {
            lp.reset();
        }
    }

    /// Route table for `channels`; only rebuilt (allocation-free once the
    /// capacity is there) when the channel count changes.
    fn prepare(&mut self, channels: usize) {
        if self.routes_for == channels {
            return;
        }
        self.routes.clear();
        self.routes
            .extend(layout(channels).iter().copied().map(role).enumerate());
        self.routes_for = channels;
        // Front speakers land at the near ear exactly as loud as in the
        // plain stereo downmix; the soft limiter rounds off the rare
        // coherent full-scale peak on every channel.
        self.norm = 1.0 / stereo_downmix_norm(channels);
    }

    fn frame(&mut self, f: &[f32]) -> (f32, f32) {
        let (mut fl, mut fr, mut c, mut lfe, mut sl, mut sr) = (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        for &(i, role) in &self.routes {
            let x = finite_or_zero(f.get(i).copied().unwrap_or(0.0));
            match role {
                Role::Left => fl += x,
                Role::Right => fr += x,
                Role::Centre => c += x,
                Role::RearCentre => {
                    sl += K * x;
                    sr += K * x;
                }
                Role::Lfe => lfe += x,
                Role::SurroundLeft => sl += x,
                Role::SurroundRight => sr += x,
            }
        }
        // Rear depth: surrounds -6 dB above ~6 kHz.
        let sl_lp = self.shelf_l.process(sl);
        let sr_lp = self.shelf_r.process(sr);
        let sl = K * (sl_lp + REAR_SHELF_GAIN * (sl - sl_lp));
        let sr = K * (sr_lp + REAR_SHELF_GAIN * (sr - sr_lp));
        // Far ear: late (ITD) and head-shadowed (ILD).
        let fr_at_l = self.shadow_front_l.process(self.front_to_l.process(fr));
        let fl_at_r = self.shadow_front_r.process(self.front_to_r.process(fl));
        let sr_at_l = self.shadow_sur_l.process(self.sur_to_l.process(sr));
        let sl_at_r = self.shadow_sur_r.process(self.sur_to_r.process(sl));
        let mid = CENTRE_DOWNMIX_WEIGHT * c + LFE_LEVEL * lfe;
        let l = fl + FAR_FRONT * fr_at_l + mid + sl + FAR_SURROUND * sr_at_l;
        let r = fr + FAR_FRONT * fl_at_r + mid + sr + FAR_SURROUND * sl_at_r;
        (finite_or_zero(l * self.norm), finite_or_zero(r * self.norm))
    }
}

/// Bauer/Meier-style headphone crossfeed for stereo: each ear also hears
/// the other channel, delayed, low-passed and at -9 dB, as from speakers.
#[derive(Debug, Clone, Copy)]
struct Crossfeed {
    l_to_r: FracDelay,
    r_to_l: FracDelay,
    lp_l_to_r: OnePoleLp,
    lp_r_to_l: OnePoleLp,
    gain: f32,
    norm: f32,
}

impl Crossfeed {
    fn new(rate: u32) -> Self {
        let d = FracDelay::new(CROSSFEED_SECS, rate);
        let lp = OnePoleLp::new(CROSSFEED_HZ, rate);
        let gain = db_to_lin(CROSSFEED_DB);
        Self {
            l_to_r: d,
            r_to_l: d,
            lp_l_to_r: lp,
            lp_r_to_l: lp,
            gain,
            // Mono content gets louder by `1 + gain` at low frequencies.
            norm: 1.0 / (1.0 + gain),
        }
    }

    fn reset(&mut self) {
        self.l_to_r.reset();
        self.r_to_l.reset();
        self.lp_l_to_r.reset();
        self.lp_r_to_l.reset();
    }

    fn frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let (l, r) = (finite_or_zero(l), finite_or_zero(r));
        let r_at_l = self.lp_r_to_l.process(self.r_to_l.process(r));
        let l_at_r = self.lp_l_to_r.process(self.l_to_r.process(l));
        (
            (l + self.gain * r_at_l) * self.norm,
            (r + self.gain * l_at_r) * self.norm,
        )
    }
}

// ---------------------------------------------------------------------------
// Source-side DSP (push path)
// ---------------------------------------------------------------------------

/// Dialogue Boost, Spatial Audio, ReplayGain trim and 5-band graphic EQ on
/// the source layout, before and around the device remix. Settings take
/// effect on the next pushed frame and ramp in, so a change never clicks.
#[derive(Debug, Clone)]
pub struct SourceDsp {
    rate: u32,
    settings: AudioDspSettings,
    /// Linear centre gain now, and where it is heading.
    centre_gain: f32,
    centre_target: f32,
    centre_coef: f32,
    /// Stereo vocal EQ: gain in dB now, its filter.
    eq_db: f32,
    eq: Biquad,
    /// ReplayGain linear gain now, and where it is heading.
    replay_gain: f32,
    replay_target: f32,
    replay_coef: f32,
    /// 5-band graphic/peaking EQ: current gains in dB and per-channel filters.
    eq_band_db: [f32; EQ_BANDS],
    eq_bands: [[Biquad; EQ_BANDS]; MAX_EQ_CHANNELS],
    /// Spatial crossfade: 0 = plain downmix, 1 = fully spatial.
    spatial_mix: f32,
    spatial_step: f32,
    binaural: Binaural,
    crossfeed: Crossfeed,
}

impl SourceDsp {
    pub fn new(sample_rate: u32) -> Self {
        let eq_bands = std::array::from_fn(|_| {
            std::array::from_fn(|b| Biquad::peaking(sample_rate, EQ_FREQS_HZ[b], EQ_Q, 0.0))
        });
        Self {
            rate: sample_rate,
            settings: AudioDspSettings::default(),
            centre_gain: 1.0,
            centre_target: 1.0,
            centre_coef: time_coef(CENTRE_SMOOTH_SECS, sample_rate),
            eq_db: 0.0,
            eq: Biquad::peaking(sample_rate, VOCAL_FREQ_HZ, VOCAL_Q, 0.0),
            replay_gain: 1.0,
            replay_target: 1.0,
            replay_coef: time_coef(REPLAY_GAIN_SMOOTH_SECS, sample_rate),
            eq_band_db: [0.0; EQ_BANDS],
            eq_bands,
            spatial_mix: 0.0,
            spatial_step: 1.0 / (SPATIAL_FADE_SECS * rate_hz(sample_rate)),
            binaural: Binaural::new(sample_rate),
            crossfeed: Crossfeed::new(sample_rate),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    /// Rebuild every rate-dependent coefficient (and clear filter state).
    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        if sample_rate == self.rate {
            return;
        }
        let settings = self.settings;
        let (gain, replay, mix) = (self.centre_gain, self.replay_gain, self.spatial_mix);
        *self = Self::new(sample_rate);
        self.set_settings(settings);
        self.centre_gain = gain;
        self.replay_gain = replay;
        self.spatial_mix = mix;
        self.eq_db = vocal_eq_db(settings.dialogue_boost_db);
        self.eq = Biquad::peaking(sample_rate, VOCAL_FREQ_HZ, VOCAL_Q, self.eq_db);
        self.eq_band_db = settings.eq_gains_db;
        self.retune_all_eq_bands(true);
    }

    pub fn settings(&self) -> AudioDspSettings {
        self.settings
    }

    pub fn set_settings(&mut self, settings: AudioDspSettings) {
        let s = settings.sanitized();
        self.settings = s;
        self.centre_target = db_to_lin(s.dialogue_boost_db);
        self.replay_target = db_to_lin(s.replay_gain_db);
    }

    fn retune_all_eq_bands(&mut self, reset_state: bool) {
        for (b, &db) in self.eq_band_db.iter().enumerate() {
            let coef = Biquad::peaking(self.rate, EQ_FREQS_HZ[b], EQ_Q, db);
            for ch in &mut self.eq_bands {
                if reset_state {
                    ch[b] = coef;
                } else {
                    ch[b].retune(&coef);
                }
            }
        }
    }

    /// Forget filter history (seek). Ramps settle at their targets.
    pub fn reset(&mut self) {
        self.centre_gain = self.centre_target;
        self.replay_gain = self.replay_target;
        self.eq.reset();
        self.binaural.reset();
        self.crossfeed.reset();
        self.spatial_mix = if self.settings.spatial_audio {
            1.0
        } else {
            0.0
        };
        self.eq_db = vocal_eq_db(self.settings.dialogue_boost_db);
        self.eq = Biquad::peaking(self.rate, VOCAL_FREQ_HZ, VOCAL_Q, self.eq_db);
        self.eq_band_db = self.settings.eq_gains_db;
        self.retune_all_eq_bands(true);
    }

    /// Spatial rendering applies to stereo and >= 5-channel sources on a
    /// stereo (headphone) output.
    fn spatial_applies(in_ch: usize, out_ch: usize) -> bool {
        out_ch == 2 && (in_ch == 2 || in_ch >= 5)
    }

    /// Nothing to do for this layout: the caller may take the plain path.
    pub fn is_idle(&self, in_ch: usize, out_ch: usize) -> bool {
        let centre =
            centre_index(in_ch).is_some() && (self.centre_gain != 1.0 || self.centre_target != 1.0);
        let eq = in_ch == 2
            && (self.eq_db != 0.0 || vocal_eq_db(self.settings.dialogue_boost_db) != 0.0);
        let spatial = Self::spatial_applies(in_ch, out_ch)
            && (self.settings.spatial_audio || self.spatial_mix > 0.0);
        let replay_gain = self.replay_gain != 1.0 || self.replay_target != 1.0;
        let graphic_eq = in_ch > 0
            && (self.eq_band_db.iter().any(|&g| g != 0.0)
                || self.settings.eq_gains_db.iter().any(|&g| g != 0.0));
        !(centre || eq || spatial || replay_gain || graphic_eq)
    }

    /// Stage 1, in place on interleaved source samples: the centre-channel
    /// boost (multichannel) or the vocal presence EQ (stereo), the 5-band
    /// graphic/peaking EQ, and the ReplayGain linear trim. When the source is
    /// about to be downmixed (`downmix`), every channel is scaled down so the
    /// boosted downmix keeps the same worst-case headroom.
    pub fn pre_mix(&mut self, buf: &mut [f32], in_ch: usize, downmix: bool) {
        if in_ch == 0 {
            return;
        }
        if let Some(fc) = centre_index(in_ch) {
            if self.centre_gain != self.centre_target || self.centre_gain != 1.0 {
                // Worst-case headroom is about the summed weights, whatever
                // the downmix divides by.
                let norm = stereo_downmix_peak(in_ch);
                let extra_w = CENTRE_DOWNMIX_WEIGHT;
                let coef = self.centre_coef;
                for frame in buf.chunks_exact_mut(in_ch) {
                    let g = &mut self.centre_gain;
                    *g = self.centre_target + (*g - self.centre_target) * coef;
                    if (*g - self.centre_target).abs() < 1e-5 {
                        *g = self.centre_target;
                    }
                    let h = if downmix {
                        norm / (norm + extra_w * (*g - 1.0)).max(1.0)
                    } else {
                        1.0
                    };
                    if h != 1.0 {
                        frame.iter_mut().for_each(|s| *s *= h);
                    }
                    frame[fc] *= *g;
                }
            }
        } else if in_ch == 2 {
            let target = vocal_eq_db(self.settings.dialogue_boost_db);
            if self.eq_db != target {
                let d = (target - self.eq_db).clamp(-VOCAL_STEP_DB, VOCAL_STEP_DB);
                self.eq_db += d;
                if (self.eq_db - target).abs() < 1e-4 {
                    self.eq_db = target;
                }
                self.eq.retune(&Biquad::peaking(
                    self.rate,
                    VOCAL_FREQ_HZ,
                    VOCAL_Q,
                    self.eq_db,
                ));
            }
            if self.eq_db == 0.0 {
                // 0 dB peaking is the identity: drop out of the path.
                self.eq.reset();
            } else {
                // Boost the centre-panned (mid) part only: voices come forward,
                // the stereo width (side) is untouched.
                for frame in buf.chunks_exact_mut(2) {
                    let mid = 0.5 * (frame[0] + frame[1]);
                    let side = 0.5 * (frame[0] - frame[1]);
                    let mid = self.eq.process(finite_or_zero(mid));
                    frame[0] = mid + side;
                    frame[1] = mid - side;
                }
            }
        }

        // 5-band graphic/peaking EQ (per channel, smoothed per block).
        let eq_ch = in_ch.min(MAX_EQ_CHANNELS);
        let mut any_active = false;
        for b in 0..EQ_BANDS {
            let target = self.settings.eq_gains_db[b];
            if self.eq_band_db[b] != target {
                let d = (target - self.eq_band_db[b]).clamp(-EQ_STEP_DB, EQ_STEP_DB);
                self.eq_band_db[b] += d;
                if (self.eq_band_db[b] - target).abs() < 1e-4 {
                    self.eq_band_db[b] = target;
                }
                let coef = Biquad::peaking(self.rate, EQ_FREQS_HZ[b], EQ_Q, self.eq_band_db[b]);
                for ch in &mut self.eq_bands {
                    ch[b].retune(&coef);
                }
            }
            if self.eq_band_db[b] == 0.0 {
                for ch in &mut self.eq_bands {
                    ch[b].reset();
                }
            } else {
                any_active = true;
            }
        }
        if any_active {
            // The bands in use, worked out once per block, not per sample.
            let mut active = [0usize; EQ_BANDS];
            let mut n = 0;
            for (b, db) in self.eq_band_db.iter().enumerate() {
                if *db != 0.0 {
                    active[n] = b;
                    n += 1;
                }
            }
            let active = &active[..n];
            for frame in buf.chunks_exact_mut(in_ch) {
                for (sample, bands) in frame.iter_mut().zip(self.eq_bands.iter_mut()).take(eq_ch) {
                    let mut x = finite_or_zero(*sample);
                    for &b in active {
                        x = bands[b].process(x);
                    }
                    *sample = x;
                }
            }
        }

        // ReplayGain / loudness linear trim (smoothed per frame).
        if self.replay_gain != self.replay_target || self.replay_gain != 1.0 {
            let coef = self.replay_coef;
            for frame in buf.chunks_exact_mut(in_ch) {
                let g = &mut self.replay_gain;
                *g = self.replay_target + (*g - self.replay_target) * coef;
                if (*g - self.replay_target).abs() < 1e-5 {
                    *g = self.replay_target;
                }
                for s in frame.iter_mut() {
                    *s = finite_or_zero(*s) * *g;
                }
            }
        }
    }

    /// Stage 2, after the remix to a stereo output: crossfade `stereo` (the
    /// plain downmix of `src`, 2 channels) towards the spatial rendering of
    /// `src` (source layout, after [`pre_mix`](Self::pre_mix)).
    pub fn spatial(&mut self, src: &[f32], in_ch: usize, stereo: &mut [f32]) {
        if !Self::spatial_applies(in_ch, 2) {
            return;
        }
        let on = self.settings.spatial_audio;
        if !on && self.spatial_mix == 0.0 {
            return;
        }
        let step = if on {
            self.spatial_step
        } else {
            -self.spatial_step
        };
        for (f, out) in src.chunks_exact(in_ch).zip(stereo.chunks_exact_mut(2)) {
            let (l, r) = if in_ch == 2 {
                self.crossfeed.frame(f[0], f[1])
            } else {
                self.binaural.prepare(in_ch);
                self.binaural.frame(f)
            };
            self.spatial_mix = (self.spatial_mix + step).clamp(0.0, 1.0);
            let m = self.spatial_mix;
            if m >= 1.0 {
                out[0] = l;
                out[1] = r;
            } else {
                out[0] += m * (l - out[0]);
                out[1] += m * (r - out[1]);
            }
        }
        if self.spatial_mix == 0.0 {
            self.binaural.reset();
            self.crossfeed.reset();
        }
    }
}

// ---------------------------------------------------------------------------
// Smart Night Mode (render path)
// ---------------------------------------------------------------------------

/// Compressor threshold (dBFS): 0.10 linear.
pub const NIGHT_THRESHOLD_DB: f32 = -20.0;
pub const NIGHT_RATIO: f32 = 4.5;
pub const NIGHT_KNEE_DB: f32 = 6.0;
pub const NIGHT_ATTACK_SECS: f32 = 0.005;
pub const NIGHT_RELEASE_SECS: f32 = 0.180;
/// Fixed make-up gain: quiet passages (dialogue) come up by this much.
pub const NIGHT_MAKEUP_DB: f32 = 6.0;
/// On/off crossfade length.
const NIGHT_FADE_SECS: f32 = 0.05;

/// Static gain curve: output level for an input level, both in dBFS, with a
/// quadratic soft knee around the threshold.
fn compress_db(level: f32) -> f32 {
    let over = level - NIGHT_THRESHOLD_DB;
    let slope = 1.0 / NIGHT_RATIO - 1.0;
    if 2.0 * over < -NIGHT_KNEE_DB {
        level
    } else if 2.0 * over.abs() <= NIGHT_KNEE_DB {
        let x = over + NIGHT_KNEE_DB / 2.0;
        level + slope * x * x / (2.0 * NIGHT_KNEE_DB)
    } else {
        NIGHT_THRESHOLD_DB + over / NIGHT_RATIO
    }
}

/// Stereo-linked, envelope-following downward compressor with make-up gain:
/// explosions come down, whispers come up. Feeds the output soft limiter.
#[derive(Debug, Clone)]
pub struct NightMode {
    rate: u32,
    enabled: bool,
    /// Crossfade between dry (0) and compressed (1).
    mix: f32,
    step: f32,
    env: f32,
    attack: f32,
    release: f32,
}

impl NightMode {
    pub fn new(sample_rate: u32) -> Self {
        Self {
            rate: sample_rate,
            enabled: false,
            mix: 0.0,
            step: 1.0 / (NIGHT_FADE_SECS * rate_hz(sample_rate)),
            env: 0.0,
            attack: time_coef(NIGHT_ATTACK_SECS, sample_rate),
            release: time_coef(NIGHT_RELEASE_SECS, sample_rate),
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.rate
    }

    pub fn set_sample_rate(&mut self, sample_rate: u32) {
        if sample_rate != self.rate {
            let (enabled, mix, env) = (self.enabled, self.mix, self.env);
            *self = Self::new(sample_rate);
            self.enabled = enabled;
            self.mix = mix;
            self.env = env;
        }
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if enabled && !self.enabled && self.mix == 0.0 {
            self.env = 0.0;
        }
        self.enabled = enabled;
    }

    /// Anything to do (on, or still fading out)?
    pub fn is_active(&self) -> bool {
        self.enabled || self.mix > 0.0
    }

    /// Forget the envelope (seek); the on/off state settles at its target.
    pub fn reset(&mut self) {
        self.env = 0.0;
        self.mix = if self.enabled { 1.0 } else { 0.0 };
    }

    /// Gain for the current envelope (linear).
    fn gain(&self) -> f32 {
        let level = 20.0 * self.env.max(1e-6).log10();
        db_to_lin(compress_db(level) - level + NIGHT_MAKEUP_DB)
    }

    /// Compress interleaved `buf` of `channels` in place.
    pub fn process(&mut self, buf: &mut [f32], channels: usize) {
        if channels == 0 || !self.is_active() {
            return;
        }
        let step = if self.enabled { self.step } else { -self.step };
        // The envelope follows every frame, but the dB curve (`log10` and
        // `powf`) is evaluated once per control block and the linear gain
        // is interpolated across it: the envelope moves by a few percent
        // per 16 frames at most, so the gain is the same to well under
        // 0.01 dB, with ~94% fewer transcendentals in the audio callback.
        let mut prev_gain = self.gain();
        'blocks: for block in buf.chunks_mut(channels * NIGHT_CONTROL_FRAMES) {
            let frames = block.len() / channels;
            if frames == 0 {
                break;
            }
            // Pass 1: advance the envelope and the on/off crossfade over the
            // whole block, remembering the crossfade per frame.
            let mut mixes = [0.0f32; NIGHT_CONTROL_FRAMES];
            for (frame, m) in block.chunks_exact_mut(channels).zip(mixes.iter_mut()) {
                let mut peak = 0.0f32;
                for s in frame.iter_mut() {
                    if !s.is_finite() {
                        *s = 0.0;
                    }
                    peak = peak.max(s.abs());
                }
                let coef = if peak > self.env {
                    self.attack
                } else {
                    self.release
                };
                self.env = flush_denormal(peak + (self.env - peak) * coef);
                if !self.env.is_finite() {
                    self.env = 0.0;
                }
                self.mix = (self.mix + step).clamp(0.0, 1.0);
                *m = self.mix;
            }
            let end_gain = self.gain();
            // Pass 2: apply the interpolated gain.
            let inv = 1.0 / frames as f32;
            for (i, (frame, m)) in block.chunks_exact_mut(channels).zip(mixes).enumerate() {
                let gain = prev_gain + (end_gain - prev_gain) * ((i + 1) as f32 * inv);
                let g = 1.0 + m * (gain - 1.0);
                frame.iter_mut().for_each(|s| *s *= g);
                if m == 0.0 && !self.enabled {
                    // Faded out: the rest passes through untouched.
                    break 'blocks;
                }
            }
            prev_gain = end_gain;
        }
        if self.mix == 0.0 && !self.enabled {
            self.env = 0.0;
        }
    }
}

/// Frames per Smart Night Mode control block.
const NIGHT_CONTROL_FRAMES: usize = 16;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decaying_filters_never_go_subnormal() {
        let mut bq = Biquad::peaking(48_000, 1_000.0, 1.0, 6.0);
        let mut lp = OnePoleLp::new(500.0, 48_000);
        bq.process(1.0);
        lp.process(1.0);
        for _ in 0..200_000 {
            bq.process(0.0);
            lp.process(0.0);
        }
        for v in [bq.z1, bq.z2, lp.y] {
            assert!(v == 0.0 || v.is_normal(), "{v:e}");
        }
        let mut nm = NightMode::new(48_000);
        nm.set_enabled(true);
        let mut buf = vec![0.5f32; 2 * 480];
        nm.process(&mut buf, 2);
        for _ in 0..2_000 {
            let mut silence = vec![0.0f32; 2 * 480];
            nm.process(&mut silence, 2);
        }
        assert!(nm.env == 0.0 || nm.env.is_normal(), "{:e}", nm.env);
    }

    const RATE: u32 = 48_000;

    fn sine(freq: f32, amp: f32, frames: usize, channels: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|n| {
                let v = amp * (std::f32::consts::TAU * freq * n as f32 / RATE as f32).sin();
                std::iter::repeat_n(v, channels)
            })
            .collect()
    }

    fn peak(buf: &[f32], ch: usize, c: usize, from_frame: usize) -> f32 {
        buf.chunks_exact(ch)
            .skip(from_frame)
            .map(|f| f[c].abs())
            .fold(0.0, f32::max)
    }

    #[test]
    fn settings_default_and_sanitize() {
        let d = AudioDspSettings::default();
        assert_eq!(d.dialogue_boost_db, 0.0);
        assert!(!d.night_mode && !d.spatial_audio);
        assert_eq!(d.replay_gain_db, 0.0);
        assert_eq!(d.eq_gains_db, [0.0; EQ_BANDS]);
        let s = AudioDspSettings {
            dialogue_boost_db: 40.0,
            replay_gain_db: 40.0,
            eq_gains_db: [50.0, -50.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY],
            ..d
        };
        let sanitized = s.sanitized();
        assert_eq!(sanitized.dialogue_boost_db, MAX_DIALOGUE_BOOST_DB);
        assert_eq!(sanitized.replay_gain_db, MAX_REPLAY_GAIN_DB);
        assert_eq!(
            sanitized.eq_gains_db,
            [MAX_EQ_GAIN_DB, MIN_EQ_GAIN_DB, 0.0, 0.0, 0.0]
        );
        let s = AudioDspSettings {
            dialogue_boost_db: f32::NAN,
            replay_gain_db: f32::NAN,
            ..d
        };
        assert_eq!(s.sanitized().dialogue_boost_db, 0.0);
        assert_eq!(s.sanitized().replay_gain_db, 0.0);
        let s = AudioDspSettings {
            dialogue_boost_db: -3.0,
            replay_gain_db: -99.0,
            ..d
        };
        assert_eq!(s.sanitized().dialogue_boost_db, 0.0);
        assert_eq!(s.sanitized().replay_gain_db, MIN_REPLAY_GAIN_DB);
        let s = AudioDspSettings {
            replay_gain_db: f32::INFINITY,
            ..d
        };
        assert_eq!(s.sanitized().replay_gain_db, 0.0);
        let s = AudioDspSettings {
            replay_gain_db: f32::NEG_INFINITY,
            ..d
        };
        assert_eq!(s.sanitized().replay_gain_db, 0.0);
    }

    #[test]
    fn idle_by_default() {
        let dsp = SourceDsp::new(RATE);
        for (i, o) in [(1, 2), (2, 2), (6, 2), (8, 2), (6, 6)] {
            assert!(dsp.is_idle(i, o));
        }
    }

    #[test]
    fn dialogue_boost_lifts_the_discrete_centre_only() {
        let mut dsp = SourceDsp::new(RATE);
        dsp.set_settings(AudioDspSettings {
            dialogue_boost_db: 12.0,
            ..Default::default()
        });
        dsp.reset(); // settle the gain ramp
        assert!(!dsp.is_idle(6, 6));
        // 5.1 passthrough (no downmix): FC x 10^(12/20), all else untouched.
        let frame = [0.1, 0.2, 0.05, 0.3, 0.4, 0.5];
        let mut buf: Vec<f32> = frame.repeat(8);
        dsp.pre_mix(&mut buf, 6, false);
        let g = db_to_lin(12.0);
        for f in buf.chunks_exact(6) {
            assert!((f[2] - 0.05 * g).abs() < 1e-6, "{f:?}");
            for c in [0, 1, 3, 4, 5] {
                assert_eq!(f[c], frame[c], "side/front channel {c} changed");
            }
        }
        // Downmixed: the centre gains 12 dB relative to the rest, and the
        // worst-case downmix sum keeps its headroom.
        let mut buf = vec![1.0f32; 6];
        dsp.pre_mix(&mut buf, 6, true);
        let h = buf[0];
        assert!(h < 1.0 && (buf[2] / h - g).abs() < 1e-4, "{buf:?}");
        let mix = super::super::mix::Remixer::new(6, 2).process(&buf);
        let bound = stereo_downmix_peak(6) / stereo_downmix_norm(6);
        assert!(mix.iter().all(|s| *s <= bound + 1e-5), "{mix:?}");
        // Stereo and quad have no discrete centre: left alone by this stage.
        let mut quad = vec![0.3f32; 16];
        dsp.pre_mix(&mut quad, 4, true);
        assert!(quad.iter().all(|s| *s == 0.3));
    }

    #[test]
    fn dialogue_boost_ramps_without_a_step() {
        let mut dsp = SourceDsp::new(RATE);
        dsp.set_settings(AudioDspSettings {
            dialogue_boost_db: 12.0,
            ..Default::default()
        });
        let mut buf = vec![0.0f32; 6 * 9_600];
        buf.chunks_exact_mut(6).for_each(|f| f[2] = 0.1);
        dsp.pre_mix(&mut buf, 6, false);
        let c: Vec<f32> = buf.chunks_exact(6).map(|f| f[2]).collect();
        assert!(c[0] < 0.11, "starts near unity: {}", c[0]);
        assert!(c.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] < 0.01));
        assert!((c[c.len() - 1] - 0.1 * db_to_lin(12.0)).abs() < 1e-4);
    }

    #[test]
    fn stereo_dialogue_boost_lifts_the_vocal_band() {
        let mut dsp = SourceDsp::new(RATE);
        dsp.set_settings(AudioDspSettings {
            dialogue_boost_db: 12.0,
            ..Default::default()
        });
        assert!(!dsp.is_idle(2, 2));
        let run = |dsp: &mut SourceDsp, freq: f32| {
            let mut out = Vec::new();
            for _ in 0..40 {
                let mut block = sine(freq, 0.1, 1_024, 2);
                dsp.pre_mix(&mut block, 2, false);
                out = block;
            }
            peak(&out, 2, 0, 256)
        };
        let voice = run(&mut dsp, 1_500.0);
        let want = 0.1 * db_to_lin(12.0 * VOCAL_GAIN_SHARE);
        assert!((voice - want).abs() < 0.01, "1.5 kHz {voice} vs {want}");
        dsp.reset();
        let bass = run(&mut dsp, 60.0);
        assert!((bass - 0.1).abs() < 0.01, "60 Hz untouched: {bass}");
        // Side-only (anti-phase) content keeps its level.
        dsp.reset();
        let mut side: Vec<f32> = sine(1_500.0, 0.1, 1_024, 2);
        side.chunks_exact_mut(2).for_each(|f| f[1] = -f[0]);
        let orig = side.clone();
        dsp.pre_mix(&mut side, 2, false);
        assert!(side.iter().zip(&orig).all(|(a, b)| (a - b).abs() < 1e-6));
        // Below 0.1 dB the EQ is out of the path entirely.
        let mut dsp = SourceDsp::new(RATE);
        dsp.set_settings(AudioDspSettings {
            dialogue_boost_db: 0.05,
            ..Default::default()
        });
        assert!(dsp.is_idle(2, 2));
    }

    #[test]
    fn night_mode_compresses_loud_and_lifts_quiet() {
        let steady = |amp: f32| {
            let mut nm = NightMode::new(RATE);
            nm.set_enabled(true);
            let mut out = Vec::new();
            for _ in 0..50 {
                let mut block = sine(1_000.0, amp, 1_024, 2);
                nm.process(&mut block, 2);
                out = block;
            }
            peak(&out, 2, 0, 0)
        };
        let loud = steady(0.9);
        let quiet = steady(0.05);
        assert!(loud < 0.5, "explosion tamed: {loud}");
        assert!(quiet > 0.08, "dialogue lifted: {quiet}");
        assert!(loud / quiet < 0.9 / 0.05 / 3.0, "range shrank");

        // Garbage in: never NaN/Inf, never louder than the input could make.
        let mut nm = NightMode::new(RATE);
        nm.set_enabled(true);
        let mut buf = vec![f32::NAN, f32::INFINITY, 1.0, -1.0, f32::NEG_INFINITY, 0.5];
        for _ in 0..1_000 {
            nm.process(&mut buf, 2);
            assert!(buf.iter().all(|s| s.is_finite() && s.abs() <= 2.0));
            buf.copy_from_slice(&[1.0, -1.0, 1.0, -1.0, f32::NAN, 0.5]);
        }
        // With the output limiter downstream the result never clips.
        let mut block = sine(80.0, 1.0, 48_000, 2);
        nm.process(&mut block, 2);
        let limited: Vec<f32> = block.iter().map(|s| super::super::soft_limit(*s)).collect();
        assert!(limited.iter().all(|s| s.abs() < 1.0));
    }

    #[test]
    fn night_mode_fades_in_and_out() {
        let mut nm = NightMode::new(RATE);
        let mut buf = vec![0.05f32; 2 * 480];
        nm.process(&mut buf, 2);
        assert!(buf.iter().all(|s| *s == 0.05), "off is bit-transparent");
        nm.set_enabled(true);
        let mut buf = vec![0.05f32; 2 * 4_800];
        nm.process(&mut buf, 2);
        assert!(buf[0] < 0.051, "fades in");
        assert!(buf.windows(2).all(|w| (w[1] - w[0]).abs() < 0.002));
        nm.set_enabled(false);
        assert!(nm.is_active(), "still fading out");
        let mut buf = vec![0.05f32; 2 * 4_800];
        nm.process(&mut buf, 2);
        assert!(!nm.is_active());
        assert_eq!(buf[buf.len() - 1], 0.05);
        assert_eq!(compress_db(-60.0), -60.0);
        assert!((compress_db(0.0) - (-20.0 + 20.0 / NIGHT_RATIO)).abs() < 1e-5);
    }

    #[test]
    fn binaural_has_itd_and_head_shadow() {
        let mut b = Binaural::new(RATE);
        b.prepare(6);
        // Impulse on the left surround (5.1 index 4).
        let mut l = Vec::new();
        let mut r = Vec::new();
        for n in 0..200 {
            let mut f = [0.0f32; 6];
            if n == 0 {
                f[4] = 1.0;
            }
            let (a, c) = b.frame(&f);
            l.push(a);
            r.push(c);
        }
        let first = |v: &[f32]| v.iter().position(|s| s.abs() > 1e-4).unwrap();
        let lag = first(&r) - first(&l);
        let itd = (SURROUND_ITD_SECS * RATE as f32).floor() as usize;
        assert!(lag == itd || lag == itd + 1, "surround ITD {lag}");
        let energy = |v: &[f32]| v.iter().map(|s| s * s).sum::<f32>();
        assert!(energy(&r) < 0.5 * energy(&l), "far ear shadowed");

        // Front left: shorter ITD.
        b.reset();
        let mut r = Vec::new();
        for n in 0..100 {
            let mut f = [0.0f32; 6];
            if n == 0 {
                f[0] = 1.0;
            }
            r.push(b.frame(&f).1);
        }
        let lag = first(&r);
        let itd = (FRONT_ITD_SECS * RATE as f32).floor() as usize;
        assert!(lag == itd || lag == itd + 1, "front ITD {lag}");

        // Centre: identical in both ears.
        b.reset();
        let (a, c) = b.frame(&[0.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
        assert!(a > 0.0 && a == c);

        // Reset leaves nothing ringing.
        b.frame(&[1.0; 6]);
        b.reset();
        assert_eq!(b.frame(&[0.0; 6]), (0.0, 0.0));
        let late: Vec<(f32, f32)> = (0..150).map(|_| b.frame(&[0.0; 6])).collect();
        assert!(late.iter().all(|p| *p == (0.0, 0.0)));
    }

    #[test]
    fn crossfeed_feeds_the_other_ear_late_and_soft() {
        let mut x = Crossfeed::new(RATE);
        let mut r = Vec::new();
        let mut l = Vec::new();
        for n in 0..2_000 {
            let (a, b) = x.frame(if n == 0 { 1.0 } else { 0.0 }, 0.0);
            l.push(a);
            r.push(b);
        }
        let d = (CROSSFEED_SECS * RATE as f32).floor() as usize;
        assert!(r[..d].iter().all(|s| *s == 0.0), "delayed");
        assert!(r[d..d + 3].iter().any(|s| *s > 0.0));
        // DC gain of the cross path is -9 dB of the direct one.
        let sum: f32 = r.iter().sum();
        assert!((sum / l[0] - db_to_lin(CROSSFEED_DB)).abs() < 0.01, "{sum}");
        x.reset();
        assert_eq!(x.frame(0.0, 0.0), (0.0, 0.0));
    }

    #[test]
    fn spatial_crossfades_in_and_resets() {
        let mut dsp = SourceDsp::new(RATE);
        dsp.set_settings(AudioDspSettings {
            spatial_audio: true,
            ..Default::default()
        });
        assert!(dsp.is_idle(6, 6), "no binaural onto a surround device");
        assert!(!dsp.is_idle(6, 2) && !dsp.is_idle(2, 2));
        // Left-only stereo: the right ear starts silent, fades into crossfeed.
        let src: Vec<f32> = (0..4_800).flat_map(|_| [0.5f32, 0.0]).collect();
        let mut out = src.clone();
        dsp.spatial(&src, 2, &mut out);
        assert_eq!(out[1], 0.0);
        let right_end = out[out.len() - 1];
        assert!(right_end > 0.05 && right_end < 0.5, "{right_end}");
        assert!(out.iter().all(|s| s.is_finite()));
        // Switching off fades back to the plain signal, then is a no-op.
        dsp.set_settings(AudioDspSettings::default());
        let mut out = src.clone();
        dsp.spatial(&src, 2, &mut out);
        assert_eq!(&out[out.len() - 2..], &[0.5, 0.0]);
        assert!(dsp.is_idle(2, 2));
        let mut out = src.clone();
        dsp.spatial(&src, 2, &mut out);
        assert_eq!(out, src);
    }

    #[test]
    fn source_dsp_survives_rate_changes_and_garbage() {
        let mut dsp = SourceDsp::new(44_100);
        dsp.set_settings(AudioDspSettings {
            dialogue_boost_db: 6.0,
            night_mode: true,
            spatial_audio: true,
            replay_gain_db: -6.0,
            eq_gains_db: [3.0, -3.0, 2.0, -2.0, 4.0],
        });
        dsp.set_sample_rate(192_000);
        assert_eq!(dsp.sample_rate(), 192_000);
        let mut src = [f32::NAN, 1.0, f32::INFINITY, 0.5, -1.0, 0.2].repeat(100);
        dsp.pre_mix(&mut src, 6, true);
        let mut out = vec![0.0f32; 200];
        dsp.spatial(&src, 6, &mut out);
        assert!(out.iter().all(|s| s.is_finite()));
        assert!(FracDelay::new(SURROUND_ITD_SECS, 192_000).delay_samples() < DELAY_CAP as f32);
    }

    #[test]
    fn replay_gain_scales_linearly_and_ramps() {
        // Default 0 dB is an exact no-op and stays idle.
        let mut dsp = SourceDsp::new(RATE);
        assert!(dsp.is_idle(2, 2));
        let orig = vec![0.25f32, -0.5, 0.1, 0.75];
        let mut buf = orig.clone();
        dsp.pre_mix(&mut buf, 2, false);
        assert_eq!(buf, orig);

        // Positive trim (+6 dB) settled via reset scales linearly by 10^(6/20).
        dsp.set_settings(AudioDspSettings {
            replay_gain_db: 6.0,
            ..Default::default()
        });
        assert!(!dsp.is_idle(2, 2));
        dsp.reset();
        let mut buf = vec![0.1f32, -0.2, 0.1, -0.2];
        dsp.pre_mix(&mut buf, 2, false);
        let g = db_to_lin(6.0);
        for (got, want) in buf.iter().zip([0.1 * g, -0.2 * g, 0.1 * g, -0.2 * g]) {
            assert!((got - want).abs() < 1e-6, "{got} vs {want}");
        }

        // Negative trim (-6 dB) ramps smoothly without a step.
        dsp.set_settings(AudioDspSettings {
            replay_gain_db: -6.0,
            ..Default::default()
        });
        let mut buf = vec![0.2f32; 2 * 9_600];
        dsp.pre_mix(&mut buf, 2, false);
        let left: Vec<f32> = buf.chunks_exact(2).map(|f| f[0]).collect();
        assert!(left[0] > 0.2 * db_to_lin(5.0), "starts near old gain");
        assert!(left.windows(2).all(|w| w[1] <= w[0] && w[0] - w[1] < 0.01));
        assert!((left[left.len() - 1] - 0.2 * db_to_lin(-6.0)).abs() < 1e-4);

        // Non-finite samples never leak NaN/Inf through ReplayGain.
        let mut garbage = vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.5];
        dsp.pre_mix(&mut garbage, 2, false);
        assert!(garbage.iter().all(|s| s.is_finite()));
        assert_eq!(garbage[0], 0.0);
        assert_eq!(garbage[1], 0.0);
        assert_eq!(garbage[2], 0.0);
        assert!(garbage[3] > 0.0);
    }

    #[test]
    fn five_band_eq_boosts_cuts_and_bypasses() {
        // Default all-zero bands are an exact bypass.
        let mut dsp = SourceDsp::new(RATE);
        assert!(dsp.is_idle(2, 2));
        let orig = sine(1_000.0, 0.2, 512, 2);
        let mut buf = orig.clone();
        dsp.pre_mix(&mut buf, 2, false);
        assert_eq!(buf, orig);

        // Boost 1 kHz by +6 dB: 1 kHz rises ~+6 dB while 60 Hz stays near unity.
        let mut eq = [0.0; EQ_BANDS];
        eq[2] = 6.0; // 1 kHz
        dsp.set_settings(AudioDspSettings {
            eq_gains_db: eq,
            ..Default::default()
        });
        assert!(!dsp.is_idle(2, 2));
        let run = |dsp: &mut SourceDsp, freq: f32| {
            let mut out = Vec::new();
            for _ in 0..32 {
                let mut block = sine(freq, 0.1, 1_024, 2);
                dsp.pre_mix(&mut block, 2, false);
                out = block;
            }
            peak(&out, 2, 0, 256)
        };
        let mid = run(&mut dsp, 1_000.0);
        let want_mid = 0.1 * db_to_lin(6.0);
        assert!((mid - want_mid).abs() < 0.015, "1 kHz {mid} vs {want_mid}");
        dsp.reset();
        let low = run(&mut dsp, 60.0);
        assert!((low - 0.1).abs() < 0.01, "60 Hz near unity: {low}");

        // Cut 250 Hz by -6 dB: 250 Hz drops ~-6 dB.
        let mut eq = [0.0; EQ_BANDS];
        eq[1] = -6.0; // 250 Hz
        dsp.set_settings(AudioDspSettings {
            eq_gains_db: eq,
            ..Default::default()
        });
        dsp.reset();
        let cut = run(&mut dsp, 250.0);
        let want_cut = 0.1 * db_to_lin(-6.0);
        assert!((cut - want_cut).abs() < 0.015, "250 Hz {cut} vs {want_cut}");

        // Returning all bands to 0.0 dB ramps back and becomes idle/bypass again.
        dsp.set_settings(AudioDspSettings::default());
        for _ in 0..20 {
            let mut block = sine(250.0, 0.1, 256, 2);
            dsp.pre_mix(&mut block, 2, false);
        }
        assert!(dsp.is_idle(2, 2));
        let mut buf = orig.clone();
        dsp.pre_mix(&mut buf, 2, false);
        assert_eq!(buf, orig);

        // Non-finite samples are sanitized and never poison the biquad state.
        let mut eq = [0.0; EQ_BANDS];
        eq[0] = 6.0;
        eq[4] = -6.0;
        dsp.set_settings(AudioDspSettings {
            eq_gains_db: eq,
            ..Default::default()
        });
        dsp.reset();
        let mut garbage = vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.25, 0.1, -0.1];
        dsp.pre_mix(&mut garbage, 2, false);
        assert!(garbage.iter().all(|s| s.is_finite()));
        let mut after = sine(60.0, 0.1, 256, 2);
        dsp.pre_mix(&mut after, 2, false);
        assert!(after.iter().all(|s| s.is_finite()));
    }

    #[test]
    fn five_band_eq_applies_to_higher_channels_after_stereo_to_surround_switch() {
        let mut dsp = SourceDsp::new(48_000);
        let mut eq = [0.0; EQ_BANDS];
        eq[2] = 6.0; // +6 dB at 1 kHz
        dsp.set_settings(AudioDspSettings {
            eq_gains_db: eq,
            ..Default::default()
        });
        // Settle the EQ gain while playing stereo (2 channels).
        for _ in 0..20 {
            let mut block = sine(1_000.0, 0.1, 256, 2);
            dsp.pre_mix(&mut block, 2, false);
        }
        // Switch mid-playback to 6 channels without changing EQ settings:
        // channel 2 (FC) must receive the same +6 dB boost as channel 0 (FL).
        let ch_rms = |samples: &[f32], ch: usize, c: usize| -> f32 {
            let n = samples.len() / ch;
            let s: f32 = samples.chunks_exact(ch).map(|f| f[c] * f[c]).sum();
            (s / n as f32).sqrt()
        };
        let mut block = sine(1_000.0, 0.1, 1024, 6);
        let orig_fc = ch_rms(&block, 6, 2);
        dsp.pre_mix(&mut block, 6, false);
        let boosted_fl = ch_rms(&block, 6, 0);
        let boosted_fc = ch_rms(&block, 6, 2);
        assert!(
            boosted_fc > orig_fc * 1.7,
            "FC channel should be boosted after 2->6 ch switch: {boosted_fc} vs {orig_fc}"
        );
        assert!(
            (boosted_fc - boosted_fl).abs() < 0.01,
            "FC ({boosted_fc}) and FL ({boosted_fl}) should match"
        );
    }
}
