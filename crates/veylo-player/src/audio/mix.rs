//! Pure sample plumbing for the audio output: channel remixing and a
//! streaming Catmull-Rom (cubic) resampler with an anti-alias low-pass when
//! it downsamples. No allocation on the real-time path.

use std::collections::VecDeque;

const K: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Speaker position of an interleaved channel, in the order symphonia emits
/// them (ascending `Channels` bit order) for a given channel count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pos {
    FrontLeft,
    FrontRight,
    FrontCentre,
    Lfe,
    RearLeft,
    RearRight,
    RearCentre,
    SideLeft,
    SideRight,
    /// Unknown extra channel: folded into the left or right side.
    Other(bool),
}

const LAYOUT_8: [Pos; 8] = [
    Pos::FrontLeft,
    Pos::FrontRight,
    Pos::FrontCentre,
    Pos::Lfe,
    Pos::RearLeft,
    Pos::RearRight,
    Pos::SideLeft,
    Pos::SideRight,
];

/// Speaker layout for `channels` interleaved channels. Counts 1..=8 are
/// static tables; larger counts (and 0, which gets the 8-channel layout)
/// are built once per distinct count and kept for the process lifetime, so
/// no call allocates after the first.
pub(crate) fn layout(channels: usize) -> &'static [Pos] {
    use Pos::*;
    static L1: [Pos; 1] = [FrontCentre];
    static L2: [Pos; 2] = [FrontLeft, FrontRight];
    static L3: [Pos; 3] = [FrontLeft, FrontRight, FrontCentre];
    static L4: [Pos; 4] = [FrontLeft, FrontRight, RearLeft, RearRight];
    static L5: [Pos; 5] = [FrontLeft, FrontRight, FrontCentre, RearLeft, RearRight];
    static L6: [Pos; 6] = [FrontLeft, FrontRight, FrontCentre, Lfe, RearLeft, RearRight];
    static L7: [Pos; 7] = [
        FrontLeft,
        FrontRight,
        FrontCentre,
        Lfe,
        RearCentre,
        SideLeft,
        SideRight,
    ];
    match channels {
        1 => &L1,
        2 => &L2,
        3 => &L3,
        4 => &L4,
        5 => &L5,
        6 => &L6,
        7 => &L7,
        8 => &LAYOUT_8,
        n => {
            use std::collections::HashMap;
            use std::sync::{Mutex, OnceLock, PoisonError};
            static WIDE: OnceLock<Mutex<HashMap<usize, &'static [Pos]>>> = OnceLock::new();
            let mut cache = WIDE
                .get_or_init(Default::default)
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            cache.entry(n).or_insert_with(|| {
                let mut v = LAYOUT_8.to_vec();
                v.extend((8..n).map(|i| Other(i % 2 == 0)));
                Box::leak(v.into_boxed_slice())
            })
        }
    }
}

/// (left, right) weight of a speaker in a stereo downmix. LFE is dropped.
fn stereo_weights(pos: Pos) -> (f32, f32) {
    match pos {
        Pos::FrontLeft => (1.0, 0.0),
        Pos::FrontRight => (0.0, 1.0),
        Pos::FrontCentre | Pos::RearCentre => (K, K),
        Pos::Lfe => (0.0, 0.0),
        Pos::RearLeft | Pos::SideLeft => (K, 0.0),
        Pos::RearRight | Pos::SideRight => (0.0, K),
        Pos::Other(true) => (K, 0.0),
        Pos::Other(false) => (0.0, K),
    }
}

/// Index of the discrete front-centre channel in an interleaved layout of
/// `channels` (`None` for mono, stereo and quad, which have none).
pub(crate) fn centre_index(channels: usize) -> Option<usize> {
    if channels < 3 {
        return None;
    }
    layout(channels).iter().position(|p| *p == Pos::FrontCentre)
}

/// The larger per-side sum of stereo downmix weights of `channels`, at
/// least 1: the worst-case (every channel coherent at full scale) peak of
/// the un-normalised downmix.
pub(crate) fn stereo_downmix_peak(channels: usize) -> f32 {
    let (l, r) = layout(channels)
        .iter()
        .map(|p| stereo_weights(*p))
        .fold((0.0f32, 0.0f32), |(a, b), (l, r)| (a + l, b + r));
    l.max(r).max(1.0)
}

/// The divisor [`Remixer`] applies to a stereo downmix of `channels`: the
/// larger per-side root of the summed squared weights, at least 1 (power
/// normalisation). Uncorrelated channels keep their loudness; 5.1 fronts
/// land at -3 dB instead of the -7.7 dB a full-scale (peak) normalisation
/// costs, and the rare coherent peak above full scale is rounded off by the
/// output's soft limiter.
pub(crate) fn stereo_downmix_norm(channels: usize) -> f32 {
    let (l, r) = layout(channels)
        .iter()
        .map(|p| stereo_weights(*p))
        .fold((0.0f32, 0.0f32), |(a, b), (l, r)| (a + l * l, b + r * r));
    l.max(r).sqrt().max(1.0)
}

/// Gain of the front centre in the stereo downmix (before normalisation).
pub(crate) const CENTRE_DOWNMIX_WEIGHT: f32 = K;

/// Where a source speaker `pos` lands on an output layout `out`: `(output
/// index, weight)` pairs. Present on the output: straight through. Missing:
/// folded into the nearest pair at -3 dB, or dropped (LFE).
fn route(pos: Pos, out: &[Pos]) -> Vec<(usize, f32)> {
    use Pos::*;
    let find = |p: Pos| out.iter().position(|q| *q == p);
    if let Some(o) = find(pos) {
        return vec![(o, 1.0)];
    }
    // Candidate (left, right) or single targets, nearest first.
    let fold_one = |cands: &[Pos]| cands.iter().find_map(|c| find(*c)).map(|o| vec![(o, K)]);
    let fold_pair = |pairs: &[(Pos, Pos)]| {
        pairs.iter().find_map(|(l, r)| match (find(*l), find(*r)) {
            (Some(a), Some(b)) => Some(vec![(a, K), (b, K)]),
            _ => None,
        })
    };
    let routed = match pos {
        Lfe => Some(Vec::new()),
        FrontCentre => fold_pair(&[(FrontLeft, FrontRight)]),
        RearCentre => fold_pair(&[
            (RearLeft, RearRight),
            (SideLeft, SideRight),
            (FrontLeft, FrontRight),
        ]),
        SideLeft | Other(true) => fold_one(&[RearLeft, FrontLeft]),
        SideRight | Other(false) => fold_one(&[RearRight, FrontRight]),
        RearLeft => fold_one(&[SideLeft, FrontLeft]),
        RearRight => fold_one(&[SideRight, FrontRight]),
        FrontLeft => fold_one(&[FrontCentre]),
        FrontRight => fold_one(&[FrontCentre]),
    };
    routed.unwrap_or_default()
}

/// Precomputed `out x in` mixing matrix between interleaved layouts.
///
/// * same count: identity;
/// * mono -> N: the mono signal on front left/right (or the single output);
/// * N -> mono: average of the non-LFE channels;
/// * N -> 2: an ITU-style stereo downmix (centre and surrounds at -3 dB,
///   LFE dropped), power-normalised (see [`stereo_downmix_norm`]);
/// * N -> 3+ (a multichannel device such as 5.1 / 7.1): speaker-position
///   routing. A source speaker the device also has goes straight to it; one
///   it lacks folds into its nearest neighbours at -3 dB (7.1 sides into the
///   5.1 rears, a rear centre into the rear pair, a centre into the front
///   pair on a quad device; an LFE the device lacks is dropped). Rows whose
///   weights sum above 1 are power-normalised (by the root of their
///   summed squares): a folded pair keeps its loudness, and the soft
///   limiter after the mix rounds off a coherent peak.
#[derive(Debug, Clone, PartialEq)]
pub struct Remixer {
    in_ch: usize,
    out_ch: usize,
    matrix: Vec<f32>,
    /// The matrix is the identity (same layout in and out).
    identity: bool,
    /// Non-zero `(input channel, weight)` taps of every output row, row
    /// after row; `row_ends[o]` is where row `o` stops.
    taps: Vec<(usize, f32)>,
    row_ends: Vec<usize>,
}

impl Remixer {
    /// `in_ch` and `out_ch` must be non-zero.
    pub fn new(in_ch: usize, out_ch: usize) -> Self {
        assert!(in_ch > 0 && out_ch > 0, "channel counts must be non-zero");
        let mut m = vec![0.0f32; in_ch * out_ch];
        let mut set = |o: usize, i: usize, w: f32| m[o * in_ch + i] = w;
        if in_ch == out_ch {
            for c in 0..in_ch {
                set(c, c, 1.0);
            }
        } else if in_ch == 1 {
            set(0, 0, 1.0);
            set(1.min(out_ch - 1), 0, 1.0);
        } else if out_ch == 1 {
            let pos = layout(in_ch);
            let n = pos.iter().filter(|p| **p != Pos::Lfe).count().max(1) as f32;
            for (i, p) in pos.iter().enumerate() {
                if *p != Pos::Lfe {
                    set(0, i, 1.0 / n);
                }
            }
        } else if out_ch >= 3 {
            let out_pos = layout(out_ch);
            for (i, p) in layout(in_ch).iter().enumerate() {
                for (o, w) in route(*p, out_pos) {
                    set(o, i, w);
                }
            }
            for row in m.chunks_exact_mut(in_ch) {
                let sum: f32 = row.iter().sum();
                if sum > 1.0 {
                    let norm = row.iter().map(|w| w * w).sum::<f32>().sqrt().max(1.0);
                    row.iter_mut().for_each(|w| *w /= norm);
                }
            }
        } else {
            let pos = layout(in_ch);
            let norm = stereo_downmix_norm(in_ch);
            for (i, p) in pos.iter().enumerate() {
                let (l, r) = stereo_weights(*p);
                set(0, i, l / norm);
                set(1, i, r / norm);
            }
        }
        let mut taps = Vec::new();
        let mut row_ends = Vec::with_capacity(out_ch);
        for row in m.chunks_exact(in_ch) {
            taps.extend(
                row.iter()
                    .enumerate()
                    .filter(|(_, w)| **w != 0.0)
                    .map(|(i, w)| (i, *w)),
            );
            row_ends.push(taps.len());
        }
        Self {
            in_ch,
            out_ch,
            identity: in_ch == out_ch,
            matrix: m,
            taps,
            row_ends,
        }
    }

    pub fn in_channels(&self) -> usize {
        self.in_ch
    }

    pub fn out_channels(&self) -> usize {
        self.out_ch
    }

    /// Mix whole input frames (a trailing partial frame is ignored) and
    /// append the result to `out`.
    pub fn process_into(&self, input: &[f32], out: &mut Vec<f32>) {
        let frames = input.len() / self.in_ch;
        if self.identity {
            out.extend_from_slice(&input[..frames * self.in_ch]);
            return;
        }
        let base = out.len();
        out.resize(base + frames * self.out_ch, 0.0);
        self.process_to_slice(input, &mut out[base..]);
    }

    /// Mix whole input frames into `out`, which holds at least as many
    /// output frames (the rest is left alone). Never allocates.
    pub fn process_to_slice(&self, input: &[f32], out: &mut [f32]) {
        let frames = (input.len() / self.in_ch).min(out.len() / self.out_ch);
        let (input, out) = (
            &input[..frames * self.in_ch],
            &mut out[..frames * self.out_ch],
        );
        if self.identity {
            out.copy_from_slice(input);
            return;
        }
        // The common downmixes as fixed-size dense kernels the compiler
        // unrolls and vectorises; anything else walks the sparse taps.
        match (self.in_ch, self.out_ch) {
            (6, 2) => self.dense::<6, 2>(input, out),
            (8, 2) => self.dense::<8, 2>(input, out),
            (8, 6) => self.dense::<8, 6>(input, out),
            _ => {
                for (frame, o) in input
                    .chunks_exact(self.in_ch)
                    .zip(out.chunks_exact_mut(self.out_ch))
                {
                    let mut start = 0;
                    for (slot, &end) in o.iter_mut().zip(&self.row_ends) {
                        let mut acc = 0.0f32;
                        for &(i, w) in &self.taps[start..end] {
                            acc += w * frame[i];
                        }
                        *slot = acc;
                        start = end;
                    }
                }
            }
        }
    }

    /// Dense `O x I` matrix kernel. Zero weights add `0 * x`, which leaves
    /// every finite sum unchanged.
    fn dense<const I: usize, const O: usize>(&self, input: &[f32], out: &mut [f32]) {
        let mut w = [[0.0f32; I]; O];
        for (row, m) in w.iter_mut().zip(self.matrix.chunks_exact(I)) {
            row.copy_from_slice(m);
        }
        for (f, o) in input.chunks_exact(I).zip(out.chunks_exact_mut(O)) {
            let f: &[f32; I] = f.try_into().expect("whole frame");
            for (slot, row) in o.iter_mut().zip(&w) {
                let mut acc = 0.0f32;
                for i in 0..I {
                    acc += row[i] * f[i];
                }
                *slot = acc;
            }
        }
    }

    pub fn process(&self, input: &[f32]) -> Vec<f32> {
        let mut out = Vec::new();
        self.process_into(input, &mut out);
        out
    }
}

/// Result of one [`Resampler::fill`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FillResult {
    /// Output frames written from the start of `out`.
    pub written: usize,
    /// Input frames taken from the source queue.
    pub consumed: usize,
}

/// Longest anti-alias FIR (taps, odd).
const AA_MAX_TAPS: usize = 63;
/// Steps up to this are treated as no downsampling: what folds back is
/// a sliver right at the top of the band.
const AA_MIN_STEP: f64 = 1.01;
/// Kaiser window shape: about 60 dB of stop-band rejection.
const AA_KAISER_BETA: f64 = 6.0;

/// Low-pass FIR in front of the cubic interpolation when it downsamples
/// (`step > 1`): the Catmull-Rom kernel alone passes everything above the
/// new Nyquist frequency straight through as aliasing. A Kaiser-windowed
/// sinc cut just below the output's Nyquist, with as many taps as the step
/// needs (15 to 63); inactive (and free) otherwise. Applied to each input
/// frame as it enters the interpolation history, so every resampler path
/// sees the same filtered stream. Never allocates after construction.
#[derive(Debug, Clone)]
struct AntiAlias {
    channels: usize,
    /// Taps in use; 0 when inactive.
    taps: usize,
    /// Step the coefficients were designed for (0 when inactive).
    step: f64,
    coefs: [f32; AA_MAX_TAPS],
    /// Per channel, a ring of `taps` inputs written twice (`i` and
    /// `i + taps`) so the newest `taps` are always one contiguous slice.
    hist: Vec<f32>,
    pos: usize,
    /// The history holds real input (else the first frame fills it, so the
    /// filter starts without a fade-in from zero).
    primed: bool,
}

/// Modified Bessel function of the first kind, order 0 (Kaiser window).
fn bessel_i0(x: f64) -> f64 {
    let mut sum = 1.0;
    let mut term = 1.0;
    let half = x / 2.0;
    for k in 1..32 {
        term *= half / k as f64;
        sum += term * term;
        if term * term < sum * 1e-12 {
            break;
        }
    }
    sum
}

impl AntiAlias {
    fn new(channels: usize) -> Self {
        Self {
            channels,
            taps: 0,
            step: 0.0,
            coefs: [0.0; AA_MAX_TAPS],
            hist: vec![0.0; channels * 2 * AA_MAX_TAPS],
            pos: 0,
            primed: false,
        }
    }

    fn active(&self) -> bool {
        self.taps > 0
    }

    /// Input frames the filter delays the signal by (its group delay).
    fn delay_frames(&self) -> f64 {
        if self.active() {
            (self.taps - 1) as f64 / 2.0
        } else {
            0.0
        }
    }

    fn reset(&mut self) {
        self.primed = false;
        self.pos = 0;
    }

    /// Design for `step` input frames per output frame (a no-op while the
    /// step stays within 0.2% of the current design).
    fn configure(&mut self, step: f64) {
        if step <= AA_MIN_STEP {
            if self.active() {
                self.taps = 0;
                self.step = 0.0;
                self.reset();
            }
            return;
        }
        if self.active() && (step - self.step).abs() <= self.step * 0.002 {
            return;
        }
        let taps = (((24.0 * step).ceil() as usize) | 1).clamp(15, AA_MAX_TAPS);
        // Cut-off (cycles per input sample) just under the new Nyquist.
        let fc = 0.5 / step * 0.92;
        let m = (taps - 1) as f64 / 2.0;
        let norm = bessel_i0(AA_KAISER_BETA);
        let mut sum = 0.0;
        for (n, c) in self.coefs[..taps].iter_mut().enumerate() {
            let x = n as f64 - m;
            let sinc = if x == 0.0 {
                2.0 * fc
            } else {
                (std::f64::consts::TAU * fc * x).sin() / (std::f64::consts::PI * x)
            };
            let r = x / m;
            let win = bessel_i0(AA_KAISER_BETA * (1.0 - r * r).max(0.0).sqrt()) / norm;
            let h = sinc * win;
            *c = h as f32;
            sum += h;
        }
        // Unity gain at DC.
        for c in &mut self.coefs[..taps] {
            *c = (f64::from(*c) / sum) as f32;
        }
        if taps != self.taps {
            self.reset();
        }
        self.taps = taps;
        self.step = step;
    }

    /// Filter one interleaved frame in place.
    fn filter(&mut self, frame: &mut [f32]) {
        let taps = self.taps;
        let span = 2 * AA_MAX_TAPS;
        if !self.primed {
            for (c, &x) in frame.iter().enumerate().take(self.channels) {
                self.hist[c * span..c * span + 2 * taps].fill(x);
            }
            self.primed = true;
        }
        let pos = self.pos;
        let coefs = &self.coefs[..taps];
        for (c, x) in frame.iter_mut().enumerate().take(self.channels) {
            let ring = &mut self.hist[c * span..(c + 1) * span];
            ring[pos] = *x;
            ring[pos + taps] = *x;
            let window = &ring[pos + 1..pos + 1 + taps];
            let mut acc = [0.0f32; 4];
            let (wc, cc) = (window.chunks_exact(4), coefs.chunks_exact(4));
            let (wr, cr) = (wc.remainder(), cc.remainder());
            for (w, k) in wc.zip(cc) {
                for i in 0..4 {
                    acc[i] += w[i] * k[i];
                }
            }
            let mut tail = 0.0;
            for (w, k) in wr.iter().zip(cr) {
                tail += w * k;
            }
            *x = (acc[0] + acc[2]) + (acc[1] + acc[3]) + tail;
        }
        self.pos = if pos + 1 == taps { 0 } else { pos + 1 };
    }
}

/// Streaming 4-point Catmull-Rom (cubic Hermite) resampler pulling
/// interleaved frames from a queue. State carries across calls, so chunk
/// boundaries are seamless; the ratio (`step` = input frames per output
/// frame) may change between calls, which is how playback speed is applied.
///
/// Each output frame between input frames `p1` and `p2` is interpolated from
/// `p0..=p3`, which keeps far less high-frequency imaging and droop than
/// linear interpolation. Linear ramps are reproduced exactly, and with
/// `step == 1.0` on whole-frame positions the input passes through
/// bit-identical. Downsampling runs the input through an anti-alias
/// low-pass first ([`AntiAlias`]). No allocation after construction.
#[derive(Debug, Clone)]
pub struct Resampler {
    channels: usize,
    aa: AntiAlias,
    p0: Vec<f32>,
    p1: Vec<f32>,
    p2: Vec<f32>,
    p3: Vec<f32>,
    /// `p3` holds a frame taken from the queue.
    have_next: bool,
    /// Position of the next output frame between `p1` (0.0) and `p2` (1.0).
    frac: f64,
    primed: bool,
}

impl Resampler {
    pub fn new(channels: usize) -> Self {
        assert!(channels > 0, "channel count must be non-zero");
        Self {
            channels,
            aa: AntiAlias::new(channels),
            p0: vec![0.0; channels],
            p1: vec![0.0; channels],
            p2: vec![0.0; channels],
            p3: vec![0.0; channels],
            have_next: false,
            frac: 0.0,
            primed: false,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    /// Forget all history (e.g. after a seek).
    pub fn reset(&mut self) {
        self.frac = 0.0;
        self.primed = false;
        self.have_next = false;
        self.aa.reset();
    }

    /// Input frames between the next output frame and the queue head: the
    /// next output sample sits this many frames *before* the first queued one
    /// (including the anti-alias filter's delay while downsampling).
    pub fn lag_frames(&self) -> f64 {
        if self.primed {
            2.0 + f64::from(u8::from(self.have_next)) - self.frac + self.aa.delay_frames()
        } else {
            0.0
        }
    }

    fn pop_frame(src: &mut VecDeque<f32>, dst: &mut [f32]) {
        for d in dst.iter_mut() {
            *d = src.pop_front().unwrap_or(0.0);
        }
    }

    /// [`pop_frame`](Self::pop_frame) through the anti-alias filter.
    fn take_frame(aa: &mut AntiAlias, src: &mut VecDeque<f32>, dst: &mut [f32]) {
        Self::pop_frame(src, dst);
        if aa.active() {
            aa.filter(dst);
        }
    }

    /// Load the frame after `p2` into `p3`; `false` when `src` is dry.
    fn load_next(&mut self, src: &mut VecDeque<f32>, consumed: &mut usize) -> bool {
        if self.have_next {
            return true;
        }
        if src.len() < self.channels {
            return false;
        }
        Self::take_frame(&mut self.aa, src, &mut self.p3);
        self.have_next = true;
        *consumed += 1;
        true
    }

    /// Bulk form of the `step == 1.0`, `frac == 1.0`, nothing-loaded state of
    /// [`fill`](Self::fill): every output frame is the previous `p2`, then the
    /// queued frames in order. Returns the frames written (`out` full or
    /// `src` dry); the history ends exactly where the per-frame path leaves it.
    fn fill_unity(
        &mut self,
        src: &mut VecDeque<f32>,
        out: &mut [f32],
        consumed: &mut usize,
    ) -> usize {
        let ch = self.channels;
        let m = (out.len() / ch).min(src.len() / ch);
        if m == 0 {
            return 0;
        }
        out[..ch].copy_from_slice(&self.p2);
        // Output frames 1..m are the first m-1 queued frames.
        let bulk = (m - 1) * ch;
        let (a, b) = src.as_slices();
        let from_a = bulk.min(a.len());
        out[ch..ch + from_a].copy_from_slice(&a[..from_a]);
        out[ch + from_a..ch + bulk].copy_from_slice(&b[..bulk - from_a]);
        src.drain(..bulk);
        // New history: p0/p1 are the last two output frames, p2 the next
        // queued frame. With one output frame only, p0 is the old p1.
        if m == 1 {
            std::mem::swap(&mut self.p0, &mut self.p1);
            self.p1.copy_from_slice(&self.p2);
        } else {
            self.p0.copy_from_slice(&out[(m - 2) * ch..(m - 1) * ch]);
            self.p1.copy_from_slice(&out[(m - 1) * ch..m * ch]);
        }
        Self::pop_frame(src, &mut self.p2);
        *consumed += m;
        m
    }

    /// Slice form of the general loop of [`fill`](Self::fill) for 2, 6 and 8
    /// channels. Runs the very same state machine and interpolation on the
    /// queue's first contiguous slice, then writes the history back and
    /// drops what it read. Returns `true` when `out` is full; `false` hands
    /// over to the per-sample path (slice exhausted, other width, or the
    /// unity bulk case became applicable).
    fn fill_slices(
        &mut self,
        src: &mut VecDeque<f32>,
        out: &mut [f32],
        written: &mut usize,
        step: f64,
        consumed: &mut usize,
    ) -> bool {
        match self.channels {
            2 => self.fill_slices_n::<2>(src, out, written, step, consumed),
            6 => self.fill_slices_n::<6>(src, out, written, step, consumed),
            8 => self.fill_slices_n::<8>(src, out, written, step, consumed),
            _ => false,
        }
    }

    fn fill_slices_n<const N: usize>(
        &mut self,
        src: &mut VecDeque<f32>,
        out: &mut [f32],
        written: &mut usize,
        step: f64,
        consumed: &mut usize,
    ) -> bool {
        let total = out.len() / N;
        let (a, _) = src.as_slices();
        let avail = a.len() / N;
        let load = |i: usize| -> [f32; N] { a[i * N..(i + 1) * N].try_into().unwrap() };
        let aa = &mut self.aa;
        let aa_on = aa.active();
        let mut h = [[0.0f32; N]; 4];
        h[0].copy_from_slice(&self.p0);
        h[1].copy_from_slice(&self.p1);
        h[2].copy_from_slice(&self.p2);
        h[3].copy_from_slice(&self.p3);
        let mut have_next = self.have_next;
        let mut frac = self.frac;
        let mut pos = 0usize;
        let mut w = *written;
        let start = w;
        while w < total {
            if w > start && step == 1.0 && frac == 1.0 && !have_next {
                break; // the bulk unity path takes over
            }
            while frac >= 1.0 {
                if !have_next {
                    if pos >= avail {
                        // Dry (or at the ring seam): nothing consumed for this
                        // frame, exactly where the per-sample path would stop.
                        return self.finish_slices(
                            src, h, have_next, frac, pos, w, written, consumed, false,
                        );
                    }
                    h[3] = load(pos);
                    if aa_on {
                        aa.filter(&mut h[3]);
                    }
                    pos += 1;
                }
                h[0] = h[1];
                h[1] = h[2];
                h[2] = h[3];
                have_next = false;
                frac -= 1.0;
            }
            let frame = &mut out[w * N..(w + 1) * N];
            if frac == 0.0 {
                frame.copy_from_slice(&h[1]);
            } else {
                if !have_next {
                    if pos >= avail {
                        return self.finish_slices(
                            src, h, have_next, frac, pos, w, written, consumed, false,
                        );
                    }
                    h[3] = load(pos);
                    if aa_on {
                        aa.filter(&mut h[3]);
                    }
                    pos += 1;
                    have_next = true;
                }
                let t = frac as f32;
                for (c, o) in frame.iter_mut().enumerate() {
                    let (p0, p1, p2, p3) = (h[0][c], h[1][c], h[2][c], h[3][c]);
                    *o = p1
                        + 0.5
                            * t
                            * (p2 - p0
                                + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3
                                    + t * (3.0 * (p1 - p2) + p3 - p0)));
                }
            }
            frac += step;
            w += 1;
        }
        let done = w >= total;
        self.finish_slices(src, h, have_next, frac, pos, w, written, consumed, done)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_slices<const N: usize>(
        &mut self,
        src: &mut VecDeque<f32>,
        h: [[f32; N]; 4],
        have_next: bool,
        frac: f64,
        pos: usize,
        w: usize,
        written: &mut usize,
        consumed: &mut usize,
        done: bool,
    ) -> bool {
        self.p0.copy_from_slice(&h[0]);
        self.p1.copy_from_slice(&h[1]);
        self.p2.copy_from_slice(&h[2]);
        self.p3.copy_from_slice(&h[3]);
        self.have_next = have_next;
        self.frac = frac;
        src.drain(..pos * N);
        *consumed += pos;
        *written = w;
        done
    }

    /// Fill `out` (interleaved, `channels` wide) from `src`, advancing `step`
    /// input frames per output frame. Stops early when `src` runs dry; the
    /// rest of `out` is left untouched. Never consumes input without writing
    /// output on the call that primes it.
    pub fn fill(&mut self, src: &mut VecDeque<f32>, out: &mut [f32], step: f64) -> FillResult {
        let ch = self.channels;
        let step = if step.is_finite() && step > 0.0 {
            step
        } else {
            1.0
        };
        self.aa.configure(step);
        let mut consumed = 0;
        if !self.primed {
            if src.len() < 2 * ch || out.len() < ch {
                return FillResult {
                    written: 0,
                    consumed,
                };
            }
            Self::take_frame(&mut self.aa, src, &mut self.p1);
            Self::take_frame(&mut self.aa, src, &mut self.p2);
            // Linear extrapolation before the first frame: ramps stay exact.
            for ((p0, a), b) in self.p0.iter_mut().zip(&self.p1).zip(&self.p2) {
                *p0 = 2.0 * a - b;
            }
            consumed += 2;
            self.have_next = false;
            self.frac = 0.0;
            self.primed = true;
        }
        let total = out.len() / ch;
        let mut written = 0;
        while written < total {
            // Unity step on whole-frame positions (same rate, 1x speed): the
            // input just passes through, one frame behind the history. Move
            // it in bulk instead of one popped sample at a time.
            if step == 1.0 && self.frac == 1.0 && !self.have_next {
                let n = self.fill_unity(src, &mut out[written * ch..total * ch], &mut consumed);
                written += n;
                if written < total {
                    return FillResult { written, consumed };
                }
                break;
            }
            // Common widths run over the queue's contiguous front slice with
            // the history in registers; seams and odd widths take the
            // per-sample path below for one frame, then retry.
            if self.fill_slices(src, out, &mut written, step, &mut consumed) {
                break;
            }
            let frame = &mut out[written * ch..(written + 1) * ch];
            while self.frac >= 1.0 {
                if !self.load_next(src, &mut consumed) {
                    return FillResult { written, consumed };
                }
                std::mem::swap(&mut self.p0, &mut self.p1);
                std::mem::swap(&mut self.p1, &mut self.p2);
                std::mem::swap(&mut self.p2, &mut self.p3);
                self.have_next = false;
                self.frac -= 1.0;
            }
            if self.frac == 0.0 {
                frame.copy_from_slice(&self.p1);
            } else {
                if !self.load_next(src, &mut consumed) {
                    return FillResult { written, consumed };
                }
                let t = self.frac as f32;
                for (c, o) in frame.iter_mut().enumerate() {
                    let (p0, p1, p2, p3) = (self.p0[c], self.p1[c], self.p2[c], self.p3[c]);
                    *o = p1
                        + 0.5
                            * t
                            * (p2 - p0
                                + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3
                                    + t * (3.0 * (p1 - p2) + p3 - p0)));
                }
            }
            self.frac += step;
            written += 1;
        }
        FillResult { written, consumed }
    }
}

/// Streaming sample-rate conversion of pushed blocks (a track whose rate
/// differs from the output stream's, e.g. after switching tracks). The
/// Catmull-Rom [`Resampler`] keeps its history and fractional phase from one
/// block to the next, so block boundaries are seamless: no clicks, no phase
/// jumps. A trailing partial frame of a block is ignored.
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

    /// Input frames held back as interpolation look-ahead.
    pub fn lag_frames(&self) -> f64 {
        self.resampler.lag_frames() + (self.pending.len() / self.resampler.channels()) as f64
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

    fn close(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
    }

    /// The per-sample general loop of `Resampler::fill` exactly as it was
    /// before the slice fast path: the reference the fast path must match.
    fn fill_reference(
        r: &mut Resampler,
        src: &mut VecDeque<f32>,
        out: &mut [f32],
        step: f64,
    ) -> FillResult {
        let ch = r.channels;
        let step = if step.is_finite() && step > 0.0 {
            step
        } else {
            1.0
        };
        r.aa.configure(step);
        let mut consumed = 0;
        if !r.primed {
            if src.len() < 2 * ch || out.len() < ch {
                return FillResult {
                    written: 0,
                    consumed,
                };
            }
            Resampler::take_frame(&mut r.aa, src, &mut r.p1);
            Resampler::take_frame(&mut r.aa, src, &mut r.p2);
            for ((p0, a), b) in r.p0.iter_mut().zip(&r.p1).zip(&r.p2) {
                *p0 = 2.0 * a - b;
            }
            consumed += 2;
            r.have_next = false;
            r.frac = 0.0;
            r.primed = true;
        }
        let total = out.len() / ch;
        let mut written = 0;
        while written < total {
            if step == 1.0 && r.frac == 1.0 && !r.have_next {
                let n = r.fill_unity(src, &mut out[written * ch..total * ch], &mut consumed);
                written += n;
                if written < total {
                    return FillResult { written, consumed };
                }
                break;
            }
            let frame = &mut out[written * ch..(written + 1) * ch];
            while r.frac >= 1.0 {
                if !r.load_next(src, &mut consumed) {
                    return FillResult { written, consumed };
                }
                std::mem::swap(&mut r.p0, &mut r.p1);
                std::mem::swap(&mut r.p1, &mut r.p2);
                std::mem::swap(&mut r.p2, &mut r.p3);
                r.have_next = false;
                r.frac -= 1.0;
            }
            if r.frac == 0.0 {
                frame.copy_from_slice(&r.p1);
            } else {
                if !r.load_next(src, &mut consumed) {
                    return FillResult { written, consumed };
                }
                let t = r.frac as f32;
                for (c, o) in frame.iter_mut().enumerate() {
                    let (p0, p1, p2, p3) = (r.p0[c], r.p1[c], r.p2[c], r.p3[c]);
                    *o = p1
                        + 0.5
                            * t
                            * (p2 - p0
                                + t * (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3
                                    + t * (3.0 * (p1 - p2) + p3 - p0)));
                }
            }
            r.frac += step;
            written += 1;
        }
        FillResult { written, consumed }
    }

    #[test]
    fn slice_fast_path_matches_the_per_sample_resampler_bit_for_bit() {
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let steps = [
            1.0,
            0.5,
            1.25,
            1.5,
            2.0,
            3.7,
            0.9999,
            44100.0 / 48000.0,
            48000.0 / 44100.0,
            5.5,
        ];
        for ch in [1usize, 2, 3, 6, 8] {
            for &step in &steps {
                let mut fast = Resampler::new(ch);
                let mut slow = Resampler::new(ch);
                let mut qa: VecDeque<f32> = VecDeque::with_capacity(8);
                let mut qb: VecDeque<f32> = VecDeque::with_capacity(8);
                for round in 0..200 {
                    // Feed a random number of whole and partial frames; spin
                    // the ring now and then so the data straddles the seam.
                    let n = (rnd() % 60) as usize * ch + (rnd() % 3) as usize;
                    for _ in 0..n {
                        let v = ((rnd() % 20001) as f32 - 10000.0) / 10000.0;
                        qa.push_back(v);
                        qb.push_back(v);
                    }
                    if round % 7 == 3 {
                        let k = (rnd() % 11) as usize;
                        for _ in 0..k.min(qa.len()) {
                            let v = qa.pop_front().unwrap();
                            qa.push_back(v);
                            let v = qb.pop_front().unwrap();
                            qb.push_back(v);
                        }
                    }
                    let want = (rnd() % 50) as usize * ch + (rnd() % ch as u64) as usize;
                    let st = if round % 5 == 4 { step * 0.8 } else { step };
                    let mut oa = vec![7.0f32; want];
                    let mut ob = vec![7.0f32; want];
                    let ra = fast.fill(&mut qa, &mut oa, st);
                    let rb = fill_reference(&mut slow, &mut qb, &mut ob, st);
                    assert_eq!(ra, rb, "ch {ch} step {step} round {round}");
                    let bits = |v: &[f32]| v.iter().map(|x| x.to_bits()).collect::<Vec<_>>();
                    assert_eq!(bits(&oa), bits(&ob), "ch {ch} step {step} round {round}");
                    assert_eq!(qa, qb, "queue ch {ch} step {step} round {round}");
                    assert_eq!(fast.frac.to_bits(), slow.frac.to_bits());
                    assert_eq!(fast.have_next, slow.have_next);
                    assert_eq!(fast.lag_frames(), slow.lag_frames());
                    if fast.have_next {
                        assert_eq!(bits(&fast.p3), bits(&slow.p3));
                    }
                    for (x, y) in [
                        (&fast.p0, &slow.p0),
                        (&fast.p1, &slow.p1),
                        (&fast.p2, &slow.p2),
                    ] {
                        assert_eq!(bits(x), bits(y));
                    }
                }
            }
        }
    }

    #[test]
    fn layout_tables_are_stable_and_cached() {
        use Pos::*;
        assert_eq!(layout(1), &[FrontCentre]);
        assert_eq!(layout(2), &[FrontLeft, FrontRight]);
        assert_eq!(
            layout(6),
            &[FrontLeft, FrontRight, FrontCentre, Lfe, RearLeft, RearRight]
        );
        assert_eq!(
            layout(7),
            &[
                FrontLeft,
                FrontRight,
                FrontCentre,
                Lfe,
                RearCentre,
                SideLeft,
                SideRight
            ]
        );
        assert_eq!(layout(8).len(), 8);
        // 0 keeps meaning the 8-channel layout; wider counts add alternating
        // unknown channels and are the same slice on every call.
        assert_eq!(layout(0), layout(8));
        let w = layout(11);
        assert_eq!(&w[..8], layout(8));
        assert_eq!(&w[8..], &[Other(true), Other(false), Other(true)]);
        assert!(std::ptr::eq(layout(11), layout(11)));
    }

    #[test]
    fn unity_fill_passes_the_stream_through_in_any_chunking() {
        // A wrapped ring buffer and odd chunk sizes exercise the bulk path;
        // the output must be the input in order and bit-identical.
        for ch in [1usize, 2, 6] {
            let total = 997usize;
            let input: Vec<f32> = (0..total * ch).map(|i| (i as f32 * 0.37).sin()).collect();
            let mut r = Resampler::new(ch);
            let mut src: VecDeque<f32> = VecDeque::with_capacity(16);
            let mut fed = 0usize;
            let mut got: Vec<f32> = Vec::new();
            let chunks = [1usize, 3, 7, 64, 5, 129, 2];
            let mut n = 0;
            while fed < total || src.len() >= 2 * ch {
                let take = (chunks[n % chunks.len()] * 3).min(total - fed);
                src.extend(input[fed * ch..(fed + take) * ch].iter().copied());
                fed += take;
                let want = chunks[n % chunks.len()];
                let mut out = vec![0.0f32; want * ch];
                let res = r.fill(&mut src, &mut out, 1.0);
                got.extend_from_slice(&out[..res.written * ch]);
                n += 1;
                if res.written == 0 && fed >= total {
                    break;
                }
            }
            assert!(got.len() >= (total - 4) * ch, "ch {ch}: {}", got.len());
            assert_eq!(&got[..], &input[..got.len()], "ch {ch}");
        }
    }

    #[test]
    fn sparse_remix_matches_the_dense_matrix() {
        for (i, o) in [
            (6usize, 2usize),
            (8, 2),
            (8, 6),
            (2, 1),
            (6, 1),
            (1, 2),
            (2, 2),
        ] {
            let r = Remixer::new(i, o);
            let input: Vec<f32> = (0..i * 5).map(|k| (k as f32 * 0.21).cos()).collect();
            let want: Vec<f32> = input
                .chunks_exact(i)
                .flat_map(|f| {
                    r.matrix
                        .chunks_exact(i)
                        .map(|row| row.iter().zip(f).map(|(w, s)| w * s).sum::<f32>())
                        .collect::<Vec<_>>()
                })
                .collect();
            assert!(close(&r.process(&input), &want), "{i}->{o}");
        }
    }

    #[test]
    fn identity_remix() {
        let r = Remixer::new(2, 2);
        assert_eq!(r.process(&[0.1, 0.2, 0.3, 0.4]), vec![0.1, 0.2, 0.3, 0.4]);
        assert_eq!((r.in_channels(), r.out_channels()), (2, 2));
    }

    #[test]
    fn mono_to_stereo_duplicates() {
        let r = Remixer::new(1, 2);
        assert_eq!(r.process(&[0.5, -0.25]), vec![0.5, 0.5, -0.25, -0.25]);
        // Mono onto a 6-channel device: front pair only.
        let r = Remixer::new(1, 6);
        assert_eq!(r.process(&[0.5]), vec![0.5, 0.5, 0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn stereo_to_mono_averages() {
        let r = Remixer::new(2, 1);
        assert!(close(&r.process(&[1.0, 0.0, 0.5, 0.5]), &[0.5, 0.5]));
    }

    #[test]
    fn surround_51_to_stereo_downmix() {
        let r = Remixer::new(6, 2);
        // Power normalisation: sqrt(1 + K^2 + K^2) = sqrt(2), fronts -3 dB.
        let norm = 2.0f32.sqrt();
        // FL only -> left only.
        assert!(close(
            &r.process(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]),
            &[1.0 / norm, 0.0]
        ));
        // Centre -> both sides at -3 dB.
        assert!(close(
            &r.process(&[0.0, 0.0, 1.0, 0.0, 0.0, 0.0]),
            &[K / norm, K / norm]
        ));
        // LFE is dropped.
        assert!(close(
            &r.process(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0]),
            &[0.0, 0.0]
        ));
        // Rear right -> right only.
        assert!(close(
            &r.process(&[0.0, 0.0, 0.0, 0.0, 0.0, 1.0]),
            &[0.0, K / norm]
        ));
        // Full-scale on every channel (coherent: rare in real mixes) peaks
        // at peak / norm = 1.71, which the output's soft limiter rounds off.
        let out = r.process(&[1.0; 6]);
        let bound = stereo_downmix_peak(6) / stereo_downmix_norm(6);
        assert!(out.iter().all(|s| s.abs() <= bound + 1e-6), "{out:?}");
        assert!((bound - (1.0 + 2.0 * K) / 2.0f32.sqrt()).abs() < 1e-6);
    }

    #[test]
    fn surround_71_and_odd_counts_downmix_without_clipping() {
        for n in [3usize, 4, 5, 7, 8, 10] {
            let r = Remixer::new(n, 2);
            let out = r.process(&vec![1.0; n]);
            assert_eq!(out.len(), 2);
            let bound = stereo_downmix_peak(n) / stereo_downmix_norm(n);
            assert!(
                out.iter().all(|s| *s > 0.0 && *s <= bound + 1e-6),
                "{n}: {out:?}"
            );
            // Fronts keep at least -4 dB (7.1), not the -8 dB of a peak norm.
            if n <= 8 {
                assert!(row_of(&r, 0)[0] >= 0.63, "{n}: {:?}", row_of(&r, 0));
            }
            assert!((out[0] - out[1]).abs() < 1e-6, "{n}: symmetric {out:?}");
        }
        // 5.1 onto a 6-channel device is passed through untouched.
        let r = Remixer::new(6, 6);
        let x = [0.1, 0.2, 0.3, 0.4, 0.5, 0.6];
        assert_eq!(r.process(&x), x.to_vec());
        // 5.1 onto a quad device: front left stays on the front left only.
        let r = Remixer::new(6, 4);
        let out = r.process(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert_eq!(out.len(), 4);
        assert!(out[0] > 0.0 && out[1] == 0.0 && out[2] == 0.0 && out[3] == 0.0);
        // ...and its rears reach the quad rears (no longer silent).
        let out = r.process(&[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        assert!(out[2] > 0.0 && out[0] == 0.0 && out[1] == 0.0 && out[3] == 0.0);
    }

    fn row_of(r: &Remixer, input: usize) -> Vec<f32> {
        let mut x = vec![0.0; r.in_channels()];
        x[input] = 1.0;
        r.process(&x)
    }

    #[test]
    fn multichannel_remix_routes_by_speaker_position() {
        // 7.1 passes through untouched.
        let r = Remixer::new(8, 8);
        let x: Vec<f32> = (0..8).map(|i| i as f32 * 0.1).collect();
        assert_eq!(r.process(&x), x);
        // 5.1 onto 7.1: FL FR FC LFE RL RR land on the same speakers; the
        // 7.1 sides stay silent.
        let r = Remixer::new(6, 8);
        for i in 0..6 {
            let out = row_of(&r, i);
            let mut want = vec![0.0; 8];
            want[i] = 1.0;
            assert!(close(&out, &want), "5.1 ch {i} -> {out:?}");
        }
        // 7.1 onto 5.1: the sides fold into the rears, no clipping, LFE and
        // centre untouched.
        let r = Remixer::new(8, 6);
        for i in 0..4 {
            let out = row_of(&r, i);
            let mut want = vec![0.0; 6];
            want[i] = 1.0;
            assert!(close(&out, &want), "7.1 ch {i} -> {out:?}");
        }
        let sl = row_of(&r, 6);
        assert!(sl[4] > 0.0 && sl.iter().enumerate().all(|(i, s)| i == 4 || *s == 0.0));
        let sr = row_of(&r, 7);
        assert!(sr[5] > 0.0 && sr.iter().enumerate().all(|(i, s)| i == 5 || *s == 0.0));
        let full = r.process(&[1.0; 8]);
        assert!(full.iter().all(|s| *s <= 1.5), "{full:?}");
        // Power-normalised fold: rear 0.816 (-1.8 dB), side 0.577 (-4.8 dB),
        // not 0.586 / 0.414.
        assert!((row_of(&r, 4)[4] - 1.0 / 1.5f32.sqrt()).abs() < 1e-4);
        assert!((sl[4] - K / 1.5f32.sqrt()).abs() < 1e-4, "{sl:?}");
        // 6.1 (rear centre) onto 5.1: the rear centre is shared by the rears.
        let r = Remixer::new(7, 6);
        let rc = row_of(&r, 4);
        assert!(rc[4] > 0.0 && (rc[4] - rc[5]).abs() < 1e-6 && rc[..4].iter().all(|s| *s == 0.0));
        // Stereo onto 5.1 / 7.1: front pair only, nothing invented.
        for out_ch in [6, 8] {
            let r = Remixer::new(2, out_ch);
            let out = r.process(&[0.25, -0.5]);
            assert_eq!(out.len(), out_ch);
            assert_eq!(&out[..2], &[0.25, -0.5]);
            assert!(out[2..].iter().all(|s| *s == 0.0));
        }
    }

    #[test]
    fn centre_index_and_downmix_norm_follow_the_layout() {
        assert_eq!(centre_index(1), None);
        assert_eq!(centre_index(2), None);
        assert_eq!(centre_index(4), None);
        assert_eq!(centre_index(3), Some(2));
        assert_eq!(centre_index(6), Some(2));
        assert_eq!(centre_index(8), Some(2));
        assert_eq!(stereo_downmix_norm(2), 1.0);
        assert!((stereo_downmix_norm(6) - 2.0f32.sqrt()).abs() < 1e-6);
        assert!((stereo_downmix_peak(6) - (1.0 + 2.0 * K)).abs() < 1e-6);
        // The Remixer divides by the same norm: FL alone lands at 1/norm.
        let r = Remixer::new(6, 2);
        let out = r.process(&[1.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        assert!((out[0] - 1.0 / stereo_downmix_norm(6)).abs() < 1e-6);
    }

    #[test]
    fn slice_remix_matches_the_vec_form_and_never_overruns() {
        for (i, o) in [
            (6usize, 2usize),
            (8, 2),
            (8, 6),
            (2, 6),
            (6, 2),
            (2, 2),
            (3, 2),
        ] {
            let r = Remixer::new(i, o);
            let input: Vec<f32> = (0..i * 7).map(|k| (k as f32 * 0.37).sin()).collect();
            let want = r.process(&input);
            let mut out = vec![9.0f32; o * 8];
            r.process_to_slice(&input, &mut out);
            assert!(close(&out[..o * 7], &want), "{i}->{o}");
            assert!(
                out[o * 7..].iter().all(|s| *s == 9.0),
                "{i}->{o}: tail untouched"
            );
        }
    }

    #[test]
    fn remix_ignores_partial_trailing_frame() {
        let r = Remixer::new(2, 1);
        assert_eq!(r.process(&[1.0, 1.0, 0.7]).len(), 1);
    }

    fn queue(v: &[f32]) -> VecDeque<f32> {
        v.iter().copied().collect()
    }

    #[test]
    fn resampler_unity_step_is_lossless() {
        let mut rs = Resampler::new(2);
        let input: Vec<f32> = (0..20).map(|i| i as f32).collect();
        let mut src = queue(&input);
        let mut out = vec![0.0; 16];
        let r = rs.fill(&mut src, &mut out, 1.0);
        assert_eq!(r.written, 8);
        assert_eq!(out, input[..16].to_vec());
        // 8 output frames used 9 input frames (one look-ahead).
        assert_eq!(r.consumed, 9);
        assert_eq!(rs.lag_frames(), 1.0);
    }

    #[test]
    fn resampler_upsamples_44k1_to_48k() {
        let mut rs = Resampler::new(1);
        let step = 44_100.0 / 48_000.0;
        let input: Vec<f32> = (0..4410).map(|i| i as f32).collect();
        let mut src = queue(&input);
        let mut out = vec![0.0; 6000];
        let r = rs.fill(&mut src, &mut out, step);
        // ~4410 * 48000/44100 = 4800 frames before running dry.
        assert!((4798..=4800).contains(&r.written), "{}", r.written);
        assert_eq!(r.consumed, 4410);
        // A ramp stays a ramp: out[n] == n * step.
        for (n, v) in out[..r.written].iter().enumerate() {
            assert!((v - (n as f64 * step) as f32).abs() < 1e-2, "{n}: {v}");
        }
    }

    #[test]
    fn resampler_downsamples_and_is_seamless_across_calls() {
        let step = 48_000.0 / 44_100.0;
        let input: Vec<f32> = (0..2000).map(|i| (i as f32 * 0.01).sin()).collect();

        let mut whole = Resampler::new(1);
        let mut out_whole = vec![0.0; 4000];
        let a = whole.fill(&mut queue(&input), &mut out_whole, step);
        assert!(a.written > 1800 && a.written < 4000, "{}", a.written);

        // Same input pushed in chunks, pulled in odd-sized pieces.
        let mut split = Resampler::new(1);
        let mut src = VecDeque::new();
        let mut out_split = Vec::new();
        for chunk in input.chunks(137) {
            src.extend(chunk.iter().copied());
            let mut piece = vec![0.0; 61];
            loop {
                let r = split.fill(&mut src, &mut piece, step);
                out_split.extend_from_slice(&piece[..r.written]);
                if r.written < 61 {
                    break;
                }
            }
        }
        assert_eq!(out_split.len(), a.written);
        assert!(close(&out_split, &out_whole[..a.written]));
    }

    #[test]
    fn resampler_waits_for_data_and_resets() {
        let mut rs = Resampler::new(2);
        let mut src = queue(&[1.0, 1.0]);
        let mut out = vec![9.0; 4];
        // One frame is not enough to prime.
        assert_eq!(
            rs.fill(&mut src, &mut out, 1.0),
            FillResult {
                written: 0,
                consumed: 0
            }
        );
        assert_eq!(out, vec![9.0; 4]);
        assert_eq!(src.len(), 2);
        src.extend([2.0, 2.0]);
        let r = rs.fill(&mut src, &mut out, 1.0);
        assert_eq!(
            r,
            FillResult {
                written: 1,
                consumed: 2
            }
        );
        assert_eq!(&out[..2], &[1.0, 1.0]);
        rs.reset();
        assert_eq!(rs.lag_frames(), 0.0);
        // Garbage step falls back to 1.0 rather than looping forever.
        let mut src = queue(&[0.0; 8]);
        let r = rs.fill(&mut src, &mut out, f64::NAN);
        assert_eq!(r.written, 2);
    }

    #[test]
    fn resampler_cubic_beats_linear_on_a_sine() {
        // 5 kHz at 44.1 kHz onto 48 kHz: linear interpolation is off by up
        // to ~6% here, Catmull-Rom by well under 1%.
        let (from, to, freq) = (44_100.0f64, 48_000.0f64, 5_000.0f64);
        let w = 2.0 * std::f64::consts::PI * freq / from;
        let input: Vec<f32> = (0..4_410).map(|i| (w * i as f64).sin() as f32).collect();
        let step = from / to;
        let mut rs = Resampler::new(1);
        let mut out = vec![0.0; 6_000];
        let r = rs.fill(&mut queue(&input), &mut out, step);
        let worst = out[8..r.written]
            .iter()
            .enumerate()
            .map(|(n, v)| ((w * (n + 8) as f64 * step).sin() as f32 - v).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 0.01, "worst error {worst}");
    }

    #[test]
    fn downsampling_rejects_what_would_alias() {
        // 96 kHz onto 48 kHz: a 30 kHz tone would fold back to 18 kHz.
        let rms_out = |freq: f64, step: f64| {
            let from = 96_000.0;
            let w = std::f64::consts::TAU * freq / from;
            let input: Vec<f32> = (0..19_200).map(|i| (w * i as f64).sin() as f32).collect();
            let mut rs = Resampler::new(1);
            let mut out = vec![0.0; 12_000];
            let r = rs.fill(&mut queue(&input), &mut out, step);
            let body = &out[200..r.written - 200];
            (body.iter().map(|v| v * v).sum::<f32>() / body.len() as f32).sqrt()
        };
        let alias = rms_out(30_000.0, 2.0);
        assert!(alias < 0.01, "30 kHz leaks as {alias} RMS (-40 dB wanted)");
        // In band: 1 kHz and 18 kHz pass at full level (0.707 RMS).
        for f in [1_000.0, 18_000.0] {
            let pass = rms_out(f, 2.0);
            assert!(
                (pass - std::f32::consts::FRAC_1_SQRT_2).abs() < 0.02,
                "{f} Hz: {pass}"
            );
        }
        // 48 kHz onto 44.1 kHz: 23 kHz folds to 21.1 kHz without the filter.
        let step = 48_000.0 / 44_100.0;
        let w = std::f64::consts::TAU * 23_000.0 / 48_000.0;
        let input: Vec<f32> = (0..9_600).map(|i| (w * i as f64).sin() as f32).collect();
        let mut rs = Resampler::new(1);
        let mut out = vec![0.0; 9_000];
        let r = rs.fill(&mut queue(&input), &mut out, step);
        let body = &out[200..r.written - 200];
        let rms = (body.iter().map(|v| v * v).sum::<f32>() / body.len() as f32).sqrt();
        assert!(rms < 0.2, "23 kHz at 44.1 kHz: {rms}");
        // The filter's delay is part of the look-ahead the clock accounts.
        assert!(rs.lag_frames() > 10.0, "{}", rs.lag_frames());
        // Back to upsampling: off, and the delay with it.
        let mut out = vec![0.0; 16];
        rs.fill(&mut queue(&[0.0; 64]), &mut out, 0.5);
        assert!(rs.lag_frames() < 4.0, "{}", rs.lag_frames());
    }

    #[test]
    fn resampler_never_consumes_without_writing() {
        let mut rs = Resampler::new(2);
        let mut src = queue(&[0.5; 6]);
        let mut empty: [f32; 0] = [];
        assert_eq!(rs.fill(&mut src, &mut empty, 1.0).consumed, 0);
        assert_eq!(src.len(), 6);
        let mut out = vec![0.0; 2];
        let r = rs.fill(&mut src, &mut out, 0.5);
        assert_eq!((r.written, r.consumed), (1, 2));
    }

    #[test]
    fn rate_converter_is_seamless_across_blocks() {
        // A 1 kHz sine at 44.1 kHz pushed in odd-sized blocks onto 48 kHz:
        // the output is one continuous sine, with no per-block phase reset.
        let (from, to, freq) = (44_100u32, 48_000u32, 1_000.0f64);
        let w = std::f64::consts::TAU * freq / f64::from(from);
        let input: Vec<f32> = (0..from as usize / 4)
            .flat_map(|i| {
                let s = (w * i as f64).sin() as f32;
                [s, -s]
            })
            .collect();
        let mut conv = RateConverter::new(2, from, to);
        assert!(conv.matches(2, from, to) && !conv.matches(1, from, to));
        let mut out = Vec::new();
        for block in input.chunks(2 * 1_021) {
            conv.process_into(block, &mut out);
        }
        // A partial frame is ignored, not mis-aligned.
        conv.process_into(&[0.3], &mut out);
        let frames = out.len() / 2;
        let want = input.len() / 2 * to as usize / from as usize;
        assert!(want - frames <= 4, "{frames} vs {want}");
        assert!(conv.lag_frames() <= 4.0);
        let step = f64::from(from) / f64::from(to);
        let worst = out
            .chunks_exact(2)
            .enumerate()
            .map(|(n, f)| {
                let ideal = (w * n as f64 * step).sin() as f32;
                (f[0] - ideal).abs().max((f[1] + ideal).abs())
            })
            .fold(0.0f32, f32::max);
        assert!(worst < 0.002, "worst error {worst}");
    }
}
