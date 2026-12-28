//! The filter bank that all three layers end in: 32 bands, each of a 32nd of the rate, become sound
//! (ISO/IEC 11172-3, 2.4.3.2).

use std::sync::OnceLock;

use super::tables::WINDOW;

/// One value of each band, which come to 32 samples.
pub(super) type Slot = [f32; 32];

struct Tables {
    /// Cosines for the differences of two bands as far from either end. Their sums are folded once
    /// more: for the differences of two of them, and for their sums.
    odd: [[f32; 16]; 16],
    middle: [[f32; 8]; 8],
    even: [[f32; 8]; 8],
    window: [[f32; 32]; 16],
}
fn tables() -> &'static Tables {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    TABLES.get_or_init(|| {
        let turn = |n: usize| (n as f64 * std::f64::consts::PI / 64.).cos() as f32;
        Tables {
            odd: std::array::from_fn(|k| std::array::from_fn(|m| turn((2 * k + 1) * (2 * m + 1)))),
            middle: std::array::from_fn(|k| {
                std::array::from_fn(|m| turn((2 * k + 1) * (4 * m + 2)))
            }),
            even: std::array::from_fn(|k| std::array::from_fn(|m| turn((2 * k + 1) * 4 * m))),
            window: std::array::from_fn(|row| {
                std::array::from_fn(|i| {
                    let i = 32 * row + i;
                    let v = match WINDOW.get(i) {
                        Some(v) => *v,
                        None if i % 64 == 0 => WINDOW[512 - i],
                        None => -WINDOW[512 - i],
                    };
                    v as f32 / 65536.
                })
            }),
        }
    })
}

/// `sum + a * b`: in one step where every processor of the kind has one for it (elsewhere asking for
/// that is a call into a library, a hundred times as slow).
#[inline(always)]
pub(super) fn add_product(sum: f32, a: f32, b: f32) -> f32 {
    if cfg!(any(target_arch = "aarch64", target_feature = "fma")) {
        a.mul_add(b, sum)
    } else {
        sum + a * b
    }
}

/// What the filter bank keeps of one channel.
pub(super) struct Synthesis {
    /// The last 16 slots, each turned into 64 waves; the newest is at `at`, then come the older ones.
    past: [[f32; 64]; 16],
    at: usize,
}
impl Default for Synthesis {
    fn default() -> Self {
        Self {
            past: [[0.; 64]; 16],
            at: 0,
        }
    }
}
impl Synthesis {
    /// The next 32 samples, into every `stride`th place of `out`.
    pub(super) fn slot(&mut self, bands: &Slot, out: &mut [f32], stride: usize) {
        let t = tables();
        let mut odd = [0f32; 16];
        for (k, cosines) in t.odd.iter().enumerate() {
            let apart = bands[k] - bands[31 - k];
            for m in 0..16 {
                odd[m] = add_product(odd[m], apart, cosines[m]);
            }
        }
        let (mut middle, mut even) = ([0f32; 8], [0f32; 8]);
        for k in 0..8 {
            let (one, two) = (bands[k] + bands[31 - k], bands[15 - k] + bands[16 + k]);
            for m in 0..8 {
                middle[m] = add_product(middle[m], one - two, t.middle[k][m]);
                even[m] = add_product(even[m], one + two, t.even[k][m]);
            }
        }
        let even: [f32; 16] = std::array::from_fn(|m| {
            if m % 2 == 0 {
                even[m / 2]
            } else {
                middle[m / 2]
            }
        });
        // (Wave `n` is the same as others, with the other sign or without: 32 make all 64.)
        self.at = (self.at + 15) % 16;
        let waves = &mut self.past[self.at];
        for m in 0..8 {
            waves[2 * m] = even[8 + m];
            waves[2 * m + 1] = odd[8 + m];
        }
        waves[16] = 0.;
        for m in 0..16 {
            waves[48 - 2 * m] = -even[m];
            waves[47 - 2 * m] = -odd[m];
        }
        for m in 1..8 {
            waves[48 + 2 * m] = -even[m];
        }
        for m in 0..8 {
            waves[49 + 2 * m] = -odd[m];
        }
        let mut sums = [0f32; 32];
        for (row, window) in t.window.iter().enumerate() {
            let past = &self.past[(self.at + row) % 16];
            let past = &past[row % 2 * 32..][..32];
            for i in 0..32 {
                sums[i] = add_product(sums[i], window[i], past[i]);
            }
        }
        out.iter_mut()
            .step_by(stride)
            .zip(sums)
            .for_each(|(out, s)| *out = s);
    }
}
