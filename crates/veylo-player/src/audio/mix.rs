//! Channel remixing for the audio output. No allocation on the real-time
//! path.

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

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: &[f32], b: &[f32]) -> bool {
        a.len() == b.len() && a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-5)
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
}
