//! Parametric stereo (ISO/IEC 14496-3, 8.6.4), what HE-AAC v2 adds: one
//! channel and a rough description of how two differed from it. Per band and
//! stretch of time that is a difference of level and how alike they were; the
//! part that was not alike comes from a copy sent through all-pass filters.
//!
//! As in the baseline version of the tool, which is what phones and sets
//! play: 20 bands (a finer description is mapped onto them) and no phases.

use std::sync::OnceLock;

use super::qmf::{Cpx, BANDS};
use super::sbr::{Prefix, SLOTS, SPAN};
use super::sbr_tables as tables;
use super::{Bits, Res};

/// Bands of the description.
const PARAMS: usize = 20;
/// Bands the sound is worked on in: the three lowest of the filter bank are
/// split further, into ten.
const HYBRID: usize = 71;
const SPLIT: usize = 10;
/// Where the all-pass filters end, and the longer of two plain delays.
const ALLPASS: usize = 30;
const SHORT_DELAY: usize = 42;
const LONG: usize = 14;
/// Stretches a frame can be described in, one for what is left of it included.
const MOST: usize = 5;

/// The band of the description each hybrid band belongs to.
const PARAM_OF: [u8; HYBRID] = {
    // From the eleventh hybrid band on, the last band of each.
    let ends = [1, 2, 3, 4, 5, 6, 8, 11, 15, 20, 32, 61];
    let mut of = [0u8; HYBRID];
    let split = [1u8, 0, 0, 1, 2, 3, 4, 5, 6, 7];
    let mut k = 0;
    while k < SPLIT {
        of[k] = split[k];
        k += 1;
    }
    let mut param = 0;
    while param < ends.len() {
        while k < SPLIT + ends[param] {
            of[k] = 8 + param as u8;
            k += 1;
        }
        param += 1;
    }
    of
};

struct Books {
    /// By direction (frequency, time), coarse and fine.
    levels: [[Prefix; 2]; 2],
    likeness: [Prefix; 2],
}

struct Tables {
    books: Books,
    /// Filters splitting the lowest band into eight, and the next two into two.
    eight: [[Cpx; 13]; 8],
    two: [f32; 13],
    /// Turns of the decorrelator, per hybrid band.
    turn: [Cpx; ALLPASS],
    link_turn: [[Cpx; 3]; ALLPASS],
    /// `[mode][level + 7, or fine level + 30][likeness]`: how much of the
    /// sound and of the decorrelated goes to the left and to the right.
    mix: [Vec<[[f32; 4]; 8]>; 2],
}

/// Gains of the all-pass filters, and how they are damped towards the top.
#[allow(clippy::excessive_precision)] // (as the standard has them)
const LINKS: [f32; 3] = [0.651_439_06, 0.564_718_1, 0.489_541_65];
const LINK_DELAY: [usize; 3] = [3, 4, 5];

fn tables() -> &'static Tables {
    use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, PI, SQRT_2};
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        const EIGHT: [f64; 7] = [
            0.007_460_829_498_12,
            0.022_704_209_498_25,
            0.045_468_659_304_73,
            0.072_661_139_295_91,
            0.098_851_085_752_64,
            0.117_937_105_672_17,
            0.125,
        ];
        const TWO: [f64; 7] = [
            0.0,
            0.018_994_875_260_49,
            0.0,
            -0.072_931_391_675_38,
            0.0,
            0.305_966_305_451_68,
            0.5,
        ];
        let mirrored = |p: &[f64; 7], n: usize| p[if n > 6 { 12 - n } else { n }];
        // The middle of a hybrid band, in bands of the filter bank.
        let centre = |k: usize| {
            const SPLIT_BANDS: [f64; SPLIT] =
                [-3.0, -1.0, 1.0, 3.0, 5.0, 7.0, 10.0, 14.0, 18.0, 22.0];
            if k < SPLIT {
                SPLIT_BANDS[k] / 8.0
            } else {
                k as f64 - 6.5
            }
        };
        let coarse = [2.0, 4.0, 7.0, 10.0, 14.0, 18.0, 25.0];
        let fine = [
            2.0, 4.0, 6.0, 8.0, 10.0, 13.0, 16.0, 19.0, 22.0, 25.0, 30.0, 35.0, 40.0, 45.0, 50.0,
        ];
        let steps = |up: &[f64]| -> Vec<f64> {
            let down = up.iter().rev().map(|db| -db);
            down.chain([0.0]).chain(up.iter().copied()).collect()
        };
        let levels: Vec<f64> = steps(&coarse).into_iter().chain(steps(&fine)).collect();
        const LIKENESS: [f64; 8] = [1.0, 0.937, 0.841_18, 0.600_92, 0.367_64, 0.0, -0.589, -1.0];
        let mix = |rotated: bool| -> Vec<[[f32; 4]; 8]> {
            levels
                .iter()
                .map(|db| {
                    let c = 10f64.powf(db / 20.0);
                    LIKENESS.map(|rho| {
                        let m = if rotated {
                            let rho = rho.max(0.05);
                            let mut alpha = 0.5 * (2.0 * c * rho).atan2(c * c - 1.0);
                            if alpha < 0.0 {
                                alpha += FRAC_PI_2;
                            }
                            let mu = c + 1.0 / c;
                            let mu = (1.0 + (4.0 * rho * rho - 4.0) / (mu * mu)).max(0.0).sqrt();
                            let gamma = ((1.0 - mu) / (1.0 + mu)).max(0.0).sqrt().atan();
                            [
                                SQRT_2 * alpha.cos() * gamma.cos(),
                                SQRT_2 * alpha.sin() * gamma.cos(),
                                -SQRT_2 * alpha.sin() * gamma.sin(),
                                SQRT_2 * alpha.cos() * gamma.sin(),
                            ]
                        } else {
                            let right = SQRT_2 / (1.0 + c * c).sqrt();
                            let left = c * right;
                            let alpha = 0.5 * f64::acos(rho);
                            let beta = alpha * (right - left) * FRAC_1_SQRT_2;
                            [
                                left * (beta + alpha).cos(),
                                right * (beta - alpha).cos(),
                                left * (beta + alpha).sin(),
                                right * (beta - alpha).sin(),
                            ]
                        };
                        m.map(|x| x as f32)
                    })
                })
                .collect()
        };
        Tables {
            books: Books {
                levels: [
                    [
                        Prefix::new(&tables::IID_FREQ),
                        Prefix::new(&tables::IID_FINE_FREQ),
                    ],
                    [
                        Prefix::new(&tables::IID_TIME),
                        Prefix::new(&tables::IID_FINE_TIME),
                    ],
                ],
                likeness: [
                    Prefix::new(&tables::ICC_FREQ),
                    Prefix::new(&tables::ICC_TIME),
                ],
            },
            eight: std::array::from_fn(|q| {
                std::array::from_fn(|n| {
                    let angle = 2.0 * PI * (q as f64 + 0.5) * (n as f64 - 6.0) / 8.0;
                    Cpx::turned(-angle, mirrored(&EIGHT, n))
                })
            }),
            two: std::array::from_fn(|n| mirrored(&TWO, n) as f32),
            turn: std::array::from_fn(|k| Cpx::turned(-PI * 0.39 * centre(k), 1.0)),
            link_turn: std::array::from_fn(|k| {
                [0.43, 0.75, 0.347].map(|q| Cpx::turned(-PI * q * centre(k), 1.0))
            }),
            mix: [mix(false), mix(true)],
        }
    })
}

/// What a frame says, as it holds until the next one.
#[derive(Clone)]
struct Description {
    /// How many bands each kind has: 0 for none.
    levels: usize,
    likeness: usize,
    fine: bool,
    /// The other of two ways to mix.
    rotated: bool,
    /// An extension (phases) follows, which is left out.
    extended: bool,
    level: [[i8; 34]; MOST],
    alike: [[i8; 34]; MOST],
    /// Slots the stretches end before, and their count.
    ends: [usize; MOST],
    count: usize,
}

impl Description {
    const NONE: Self = Self {
        levels: 0,
        likeness: 0,
        fine: false,
        rotated: false,
        extended: false,
        level: [[0; 34]; MOST],
        alike: [[0; 34]; MOST],
        ends: [SLOTS; MOST],
        count: 0,
    };
}

/// One channel's parametric stereo.
pub(super) struct Stereo {
    said: Description,
    /// A header was there: before one nothing can be read.
    known: bool,
    /// The last slots of the three lowest bands, for the filters that split them.
    before: [[Cpx; 6 + SPAN]; 3],
    /// The sound in hybrid bands, and the decorrelated one.
    direct: Vec<[Cpx; SLOTS]>,
    diffuse: Vec<[Cpx; SLOTS]>,
    /// What the delays hold.
    delay: Vec<[Cpx; LONG + SLOTS]>,
    links: Vec<[[Cpx; 5 + SLOTS]; 3]>,
    peak: [f32; PARAMS],
    smooth: [f32; PARAMS],
    fall: [f32; PARAMS],
    /// The mix the last stretch ended with.
    mix: [[f32; 4]; PARAMS],
}

impl Stereo {
    pub(super) fn new() -> Self {
        Self {
            said: Description::NONE,
            known: false,
            before: [[Cpx::ZERO; 6 + SPAN]; 3],
            direct: vec![[Cpx::ZERO; SLOTS]; HYBRID],
            diffuse: vec![[Cpx::ZERO; SLOTS]; HYBRID],
            delay: vec![[Cpx::ZERO; LONG + SLOTS]; HYBRID],
            links: vec![[[Cpx::ZERO; 5 + SLOTS]; 3]; ALLPASS],
            peak: [0.0; PARAMS],
            smooth: [0.0; PARAMS],
            fall: [0.0; PARAMS],
            mix: [[1.0, 1.0, 0.0, 0.0]; PARAMS],
        }
    }

    /// A seek: what the filters hold is of another place.
    pub(super) fn reset(&mut self) {
        let said = Description {
            count: 0,
            level: [[0; 34]; MOST],
            alike: [[0; 34]; MOST],
            ..self.said.clone()
        };
        *self = Self {
            said,
            known: self.known,
            ..Self::new()
        };
    }

    /// `ps_data()`; nothing changes when it is damaged.
    pub(super) fn parse(&mut self, br: &mut Bits) -> Res<()> {
        let t = &tables().books;
        let mut said = self.said.clone();
        let mut known = self.known;
        // Deltas in time go from the last stretch there was.
        let last = said.count.saturating_sub(1);
        let (mut level, mut alike) = (said.level[last], said.alike[last]);
        if br.flag() {
            known = true;
            let mode = |br: &mut Bits| -> Res<Option<usize>> {
                if !br.flag() {
                    return Ok(None);
                }
                match br.get(3) as usize {
                    m @ 0..=5 => Ok(Some(m)),
                    _ => Err("reserved parametric stereo mode"),
                }
            };
            const COUNTS: [usize; 3] = [10, 20, 34];
            let levels = mode(br)?;
            let likeness = mode(br)?;
            let counts = (
                levels.map_or(0, |m| COUNTS[m % 3]),
                likeness.map_or(0, |m| COUNTS[m % 3]),
            );
            said.fine = levels.is_some_and(|m| m >= 3);
            said.rotated = likeness.is_some_and(|m| m >= 3);
            said.extended = br.flag();
            if counts.0 != said.levels {
                resample(&mut level, said.levels, counts.0);
            }
            if counts.1 != said.likeness {
                resample(&mut alike, said.likeness, counts.1);
            }
            (said.levels, said.likeness) = counts;
        }
        if !known {
            return Err("parametric stereo without its header");
        }
        let variable = br.flag();
        let count = br.get(2) as usize;
        said.count = if variable {
            count + 1
        } else {
            [0, 1, 2, 4][count]
        };
        for (e, end) in said.ends[..said.count].iter_mut().enumerate() {
            *end = if variable {
                br.get(5) as usize + 1
            } else {
                SLOTS * (e + 1) / said.count
            };
        }
        if said.ends[..said.count].windows(2).any(|e| e[0] > e[1]) {
            return Err("parametric stereo out of order");
        }
        let range = if said.fine { 15 } else { 7 };
        for e in 0..said.count {
            if said.levels > 0 {
                let time = br.flag();
                let book = &t.levels[usize::from(time)][usize::from(said.fine)];
                deltas(br, book, time, &mut level[..said.levels], -range..=range)?;
            }
            said.level[e] = level;
        }
        for e in 0..said.count {
            if said.likeness > 0 {
                let time = br.flag();
                let book = &t.likeness[usize::from(time)];
                deltas(br, book, time, &mut alike[..said.likeness], 0..=7)?;
            }
            said.alike[e] = alike;
        }
        if said.extended {
            let mut bytes = br.get(4) as usize;
            if bytes == 15 {
                bytes += br.get(8) as usize;
            }
            br.skip(8 * bytes);
        }
        if br.over() {
            return Err("truncated parametric stereo");
        }
        if said.levels == 0 {
            said.level = [[0; 34]; MOST];
        }
        if said.likeness == 0 {
            said.alike = [[0; 34]; MOST];
        }
        // What the frame does not describe to its end goes on as it was.
        if said.count == 0 || said.ends[said.count - 1] < SLOTS {
            (said.level[said.count], said.alike[said.count]) = (level, alike);
            said.ends[said.count] = SLOTS;
            said.count += 1;
        }
        (self.said, self.known) = (said, known);
        Ok(())
    }

    /// A frame that says nothing: as the last one ended.
    pub(super) fn go_on(&mut self) {
        let last = self.said.count.saturating_sub(1);
        self.said.level[0] = self.said.level[last];
        self.said.alike[0] = self.said.alike[last];
        self.said.ends[0] = SLOTS;
        self.said.count = 1;
    }

    /// Makes two channels of one: `left` is that one and becomes the left,
    /// `right` the other. (The slots past [`SLOTS`] have the lowest bands.)
    pub(super) fn run(&mut self, left: &mut [[Cpx; BANDS]], right: &mut [[Cpx; BANDS]]) {
        let t = tables();
        self.split(t, left);
        self.decorrelate(t);
        self.spread(t);
        for (out, bands) in [(left, &self.direct), (right, &self.diffuse)] {
            for (n, slot) in out[..SLOTS].iter_mut().enumerate() {
                let sum = |range: std::ops::Range<usize>| {
                    bands[range].iter().fold(Cpx::ZERO, |a, b| a + b[n])
                };
                slot[0] = sum(0..6);
                slot[1] = sum(6..8);
                slot[2] = sum(8..10);
                for (to, from) in slot[3..].iter_mut().zip(&bands[SPLIT..]) {
                    *to = from[n];
                }
            }
        }
    }

    /// Into hybrid bands.
    fn split(&mut self, t: &Tables, x: &[[Cpx; BANDS]]) {
        for (band, before) in self.before.iter_mut().enumerate() {
            before.copy_within(SLOTS..SLOTS + 6, 0);
            for (to, slot) in before[6..].iter_mut().zip(x) {
                *to = slot[band];
            }
        }
        for n in 0..SLOTS {
            let window = |band: usize| -> &[Cpx] { &self.before[band][n..n + 13] };
            let low = window(0);
            let part: [Cpx; 8] = std::array::from_fn(|q| {
                low.iter()
                    .zip(&t.eight[q])
                    .fold(Cpx::ZERO, |a, (x, f)| a + *x * *f)
            });
            let halves = |band: usize| {
                let x = window(band);
                let middle = x[6] * t.two[6];
                let beside = (1..12)
                    .step_by(2)
                    .fold(Cpx::ZERO, |a, i| a + x[i] * t.two[i]);
                (middle + beside, middle - beside)
            };
            let (first, second) = (halves(1), halves(2));
            for (to, value) in self.direct.iter_mut().zip([
                part[6],
                part[7],
                part[0],
                part[1],
                part[2] + part[5],
                part[3] + part[4],
                // (Odd bands of the filter bank run downwards.)
                first.1,
                first.0,
                second.0,
                second.1,
            ]) {
                to[n] = value;
            }
            for (to, from) in self.direct[SPLIT..].iter_mut().zip(&x[n][3..]) {
                to[n] = *from;
            }
        }
    }

    /// A copy that sounds alike and is not: through all-pass filters or, higher
    /// up, late; and quieter after a sudden sound, whose echo it would be.
    fn decorrelate(&mut self, t: &Tables) {
        #[allow(clippy::excessive_precision)]
        const PEAK_FALL: f32 = 0.765_928_33;
        const SMOOTH: f32 = 0.25;
        const IMPACT: f32 = 1.5;
        let mut gain = [[0.0f32; SLOTS]; PARAMS];
        for (band, &param) in self.direct.iter().zip(&PARAM_OF) {
            for (power, x) in gain[usize::from(param)].iter_mut().zip(band) {
                *power += x.power();
            }
        }
        for (param, gain) in gain.iter_mut().enumerate() {
            let (peak, smooth, fall) = (
                &mut self.peak[param],
                &mut self.smooth[param],
                &mut self.fall[param],
            );
            for g in gain {
                let power = *g;
                *peak = (*peak * PEAK_FALL).max(power);
                *smooth += SMOOTH * (power - *smooth);
                *fall += SMOOTH * (*peak - power - *fall);
                let after = IMPACT * *fall;
                *g = if after > *smooth {
                    *smooth / after
                } else {
                    1.0
                };
            }
        }
        for (k, delay) in self.delay.iter_mut().enumerate() {
            delay.copy_within(SLOTS.., 0);
            delay[LONG..].copy_from_slice(&self.direct[k]);
            let gain = &gain[usize::from(PARAM_OF[k])];
            let out = &mut self.diffuse[k];
            if k >= ALLPASS {
                let late = if k < SHORT_DELAY { LONG } else { 1 };
                for ((out, x), g) in out.iter_mut().zip(&delay[LONG - late..]).zip(gain) {
                    *out = *x * *g;
                }
                continue;
            }
            let slope = (1.0 - 0.05 * (k as f32 - 10.0)).clamp(0.0, 1.0);
            let links = &mut self.links[k];
            for link in links.iter_mut() {
                link.copy_within(SLOTS.., 0);
            }
            for (n, (out, g)) in out.iter_mut().zip(gain).enumerate() {
                let mut x = delay[LONG - 2 + n] * t.turn[k];
                for (m, link) in links.iter_mut().enumerate() {
                    let a = LINKS[m] * slope;
                    let held = link[5 + n - LINK_DELAY[m]] * t.link_turn[k][m];
                    let y = held - x * a;
                    link[5 + n] = x + y * a;
                    x = y;
                }
                *out = x * *g;
            }
        }
    }

    /// Puts the two together into the left (`direct`) and the right.
    fn spread(&mut self, t: &Tables) {
        let mut start = 0;
        let table = &t.mix[usize::from(self.said.rotated)];
        let (zero, most) = if self.said.fine { (30, 15) } else { (7, 7) };
        for e in 0..self.said.count {
            let end = self.said.ends[e];
            let level = to_twenty(&self.said.level[e], self.said.levels);
            let alike = to_twenty(&self.said.alike[e], self.said.likeness);
            let target: [[f32; 4]; PARAMS] = std::array::from_fn(|b| {
                let likeness = alike[b].clamp(0, 7) as usize;
                // (A value that goes on from finer steps may be past them.)
                let level = i32::from(level[b]).clamp(-most, most);
                table[(zero + level) as usize][likeness]
            });
            if end > start {
                let width = 1.0 / (end - start) as f32;
                for (k, (l, r)) in self.direct.iter_mut().zip(&mut self.diffuse).enumerate() {
                    let b = usize::from(PARAM_OF[k]);
                    let mut h = self.mix[b];
                    let step: [f32; 4] = std::array::from_fn(|i| (target[b][i] - h[i]) * width);
                    for (l, r) in l[start..end].iter_mut().zip(&mut r[start..end]) {
                        for (h, step) in h.iter_mut().zip(step) {
                            *h += step;
                        }
                        let (s, d) = (*l, *r);
                        *l = s * h[0] + d * h[2];
                        *r = s * h[1] + d * h[3];
                    }
                }
            }
            self.mix = target;
            start = end;
        }
    }
}

/// Values coded as differences from the band below, or from the stretch before.
fn deltas(
    br: &mut Bits,
    book: &Prefix,
    time: bool,
    values: &mut [i8],
    range: std::ops::RangeInclusive<i32>,
) -> Res<()> {
    let mut below = 0;
    for v in values {
        let value = book.read(br) + if time { i32::from(*v) } else { below };
        if !range.contains(&value) {
            return Err("parametric stereo out of range");
        }
        *v = value as i8;
        below = value;
    }
    Ok(())
}

/// The values of `from` bands as those of `to`, for what comes next to be
/// counted from.
fn resample(values: &mut [i8; 34], from: usize, to: usize) {
    if from == 0 || to == 0 {
        *values = [0; 34];
        return;
    }
    let twenty = to_twenty(values, from);
    let mut out = [0i8; 34];
    match to {
        10 => {
            for (b, v) in out[..10].iter_mut().enumerate() {
                *v = twenty[2 * b];
            }
        }
        20 => out[..PARAMS].copy_from_slice(&twenty),
        _ => {
            const OF: [u8; 34] = [
                0, 0, 1, 2, 2, 3, 4, 4, 5, 5, 6, 7, 8, 8, 9, 9, 10, 11, 12, 13, 14, 14, 15, 15, 16,
                16, 17, 17, 18, 18, 18, 18, 19, 19,
            ];
            for (v, of) in out.iter_mut().zip(OF) {
                *v = twenty[usize::from(of)];
            }
        }
    }
    *values = out;
}

/// The values of 10, 20 or 34 bands (0: none) for the 20 the sound is mixed in.
fn to_twenty(values: &[i8; 34], bands: usize) -> [i8; PARAMS] {
    let v = |i: usize| i32::from(values[i]);
    match bands {
        10 => std::array::from_fn(|b| values[b / 2]),
        34 => [
            (2 * v(0) + v(1)) / 3,
            (v(1) + 2 * v(2)) / 3,
            (2 * v(3) + v(4)) / 3,
            (v(4) + 2 * v(5)) / 3,
            (v(6) + v(7)) / 2,
            (v(8) + v(9)) / 2,
            v(10),
            v(11),
            (v(12) + v(13)) / 2,
            (v(14) + v(15)) / 2,
            v(16),
            v(17),
            v(18),
            v(19),
            (v(20) + v(21)) / 2,
            (v(22) + v(23)) / 2,
            (v(24) + v(25)) / 2,
            (v(26) + v(27)) / 2,
            (v(28) + v(29) + v(30) + v(31)) / 4,
            (v(32) + v(33)) / 2,
        ]
        .map(|x| x as i8),
        _ => std::array::from_fn(|b| values[b]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hybrid_bands_belong_where_the_standard_puts_them() {
        assert_eq!(PARAM_OF[..10], [1, 0, 0, 1, 2, 3, 4, 5, 6, 7]);
        // The filter bank's bands 3 to 63 (Table 8.48).
        let edges = [3, 4, 5, 6, 7, 8, 9, 11, 14, 18, 23, 35, 64];
        for (i, e) in edges.windows(2).enumerate() {
            for band in e[0]..e[1] {
                assert_eq!(usize::from(PARAM_OF[band + 7]), 8 + i, "band {band}");
            }
        }
    }

    #[test]
    fn one_channel_without_differences_is_two_alike() {
        let mut ps = Stereo::new();
        ps.go_on();
        let mut left = vec![[Cpx::ZERO; BANDS]; SPAN];
        let mut right = left.clone();
        let tone = |n: usize, k: usize| Cpx::turned(0.7 * n as f64 + k as f64, 1.0 + k as f64);
        // (The filters need the slots after the frame too.)
        for frame in 0..3 {
            for (n, slot) in left.iter_mut().enumerate() {
                for (k, x) in slot.iter_mut().enumerate() {
                    *x = tone(frame * SLOTS + n, k);
                }
            }
            ps.run(&mut left, &mut right);
            for (n, slot) in left[..SLOTS].iter().enumerate() {
                for (k, x) in slot.iter().enumerate() {
                    if frame == 0 && n < 6 && k < 3 {
                        continue;
                    }
                    let off = *x - tone(frame * SLOTS + n, k);
                    assert!(
                        off.power() < 1e-3 * (1 + k * k) as f32,
                        "{frame} {n} {k}: {off:?}"
                    );
                    assert_eq!(*x, right[n][k]);
                }
            }
        }
    }

    #[test]
    fn all_of_the_level_can_go_to_one_side() {
        let t = tables();
        for table in &t.mix {
            assert_eq!(table.len(), 15 + 31);
            for (zero, most) in [(7, 7), (30, 15)] {
                let even = table[zero][0];
                assert!((even[0] - 1.0).abs() < 1e-6 && (even[1] - 1.0).abs() < 1e-6);
                let (left, right) = (table[zero + most][0], table[zero - most][0]);
                assert!(left[0] > 1.4 && left[1] < 0.1, "{left:?}");
                assert!(right[0] < 0.1 && right[1] > 1.4, "{right:?}");
                // The two together are as loud as twice the one.
                for row in &table[zero - most..=zero + most] {
                    for h in row {
                        let power: f32 = h.iter().map(|x| x * x).sum();
                        assert!((power - 2.0).abs() < 1e-5, "{h:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn descriptions_change_their_number_of_bands() {
        let mut v = [0i8; 34];
        for (b, v) in v[..10].iter_mut().enumerate() {
            *v = b as i8 - 5;
        }
        let ten = v;
        resample(&mut v, 10, 34);
        assert_eq!((v[0], v[33]), (-5, 4));
        resample(&mut v, 34, 10);
        assert_eq!(v, ten);
        resample(&mut v, 10, 0);
        assert_eq!(v, [0; 34]);
    }
}
