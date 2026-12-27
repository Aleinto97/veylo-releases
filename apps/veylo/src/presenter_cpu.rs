//! The last-resort picture path (a child of `presenter.rs`): a CPU picture converted to RGBA8
//! for an egui texture, used only where no GPU pipeline can draw (no EGL renderer on GL and no
//! wgpu pipeline). Y'CbCr goes through the frame's matrix and range at the decoder's full
//! precision (10-bit P010 included). PQ and HLG follow the GLES shader's `to_display` step for
//! step: linear nits, the BT.2390 EETF on luminance (any curve mode; passthrough clips at the
//! target), the shaders' highlight desaturation, BT.2020 primaries to BT.709 and the
//! desaturating gamut clip, then sRGB. SDR BT.2020 gets its primaries converted the same way, and
//! Dolby Vision 5 its reshaping and its matrices.
//! Not here: dynamic peak, contrast recovery, the Oklab gamut search and bicubic scaling.
//! Pictures wider than the caller's limit are subsampled, which the presenter logs.

use veylo_player::render::{gamut, tone_mapping_metadata, unmeasured_peak_nits};
use veylo_player::render::{HdrToneMapMode, VideoRenderSettings};
use veylo_player::{
    ColorRange, ColorSpace, DoviReshape, PixelFormat, TransferFunction, VideoFrame,
};

use std::rc::Rc;
use std::sync::Arc;

/// Converts a CPU picture to opaque RGBA8 rows as it is to be seen, subsampled to at most
/// `max_width` of its columns (rows by the same step). `None` when its planes are shorter than its
/// size says.
pub(super) fn frame_to_rgba(
    frame: &VideoFrame,
    max_width: u32,
    settings: &VideoRenderSettings,
) -> Option<(usize, usize, Vec<u8>)> {
    let (w, h, rgba) = as_stored(frame, max_width, settings)?;
    Some(turned(w, h, rgba, frame.rotation_deg))
}

/// `rgba` turned clockwise by `degrees` (a telephone's film is stored lying down).
fn turned(w: usize, h: usize, rgba: Vec<u8>, degrees: u16) -> (usize, usize, Vec<u8>) {
    let quarters = degrees % 360 / 90;
    if quarters == 0 {
        return (w, h, rgba);
    }
    let (tw, th) = if quarters == 2 { (w, h) } else { (h, w) };
    let mut out = Vec::with_capacity(rgba.len());
    for y in 0..th {
        for x in 0..tw {
            let (sx, sy) = match quarters {
                1 => (y, h - 1 - x),
                2 => (w - 1 - x, h - 1 - y),
                _ => (w - 1 - y, x),
            };
            let at = (sy * w + sx) * 4;
            out.extend_from_slice(&rgba[at..at + 4]);
        }
    }
    (tw, th, out)
}

/// The rows as the frame has them.
fn as_stored(
    frame: &VideoFrame,
    max_width: u32,
    settings: &VideoRenderSettings,
) -> Option<(usize, usize, Vec<u8>)> {
    let (w, h) = (frame.width as usize, frame.height as usize);
    if w == 0 || h == 0 {
        return None;
    }
    let step = w.div_ceil(max_width.max(1) as usize).max(1);
    let (ow, oh) = (w.div_ceil(step), h.div_ceil(step));
    let mut out = Vec::with_capacity(ow * oh * 4);
    let ys = frame.y_stride as usize;
    let cs = frame.uv_stride as usize;
    match frame.format {
        PixelFormat::Rgba8 => {
            let ys = if ys == 0 { w * 4 } else { ys };
            if frame.y_plane.len() < (h - 1) * ys + w * 4 {
                return None;
            }
            for y in (0..h).step_by(step) {
                let row = &frame.y_plane[y * ys..];
                for x in (0..w).step_by(step) {
                    out.extend_from_slice(&row[x * 4..x * 4 + 3]);
                    out.push(255);
                }
            }
        }
        PixelFormat::Nv12 | PixelFormat::P010 => {
            let wide = frame.format == PixelFormat::P010;
            let bytes = if wide { 2 } else { 1 };
            let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
            if frame.y_plane.len() < (h - 1) * ys + w * bytes
                || frame.uv_plane.len() < (ch - 1) * cs + cw * 2 * bytes
            {
                return None;
            }
            // Sample `i` of a plane row: 8-bit, or the 10 significant bits of a P010 word.
            let at = |row: &[u8], i: usize| -> u16 {
                if wide {
                    u16::from_le_bytes([row[i * 2], row[i * 2 + 1]]) >> 6
                } else {
                    u16::from(row[i])
                }
            };
            let conv = Converter::new(frame, if wide { 10 } else { 8 }, settings);
            for y in (0..h).step_by(step) {
                let luma = &frame.y_plane[y * ys..];
                let chroma = &frame.uv_plane[(y / 2) * cs..];
                for x in (0..w).step_by(step) {
                    let c = x / 2;
                    let rgb = conv.pixel(at(luma, x), at(chroma, c * 2), at(chroma, c * 2 + 1));
                    out.extend_from_slice(&rgb);
                    out.push(255);
                }
            }
        }
    }
    Some((ow, oh, out))
}

/// How a picture's samples become display RGB.
pub(super) struct Converter {
    /// Code of black / nominal white luma and of zero chroma, and their spans.
    y_black: f32,
    y_span: f32,
    c_zero: f32,
    c_span: f32,
    /// The highest code.
    top: f32,
    kr: f32,
    kb: f32,
    wide: Option<Wide>,
}

/// The linear-light part: HDR, or SDR in BT.2020 primaries.
struct Wide {
    signal: Signal,
    /// The picture's own reshaping ([`Signal::DolbyVision`]).
    dovi: Option<Arc<DoviReshape>>,
    /// Luma weights of the source primaries: the luminance of its linear RGB.
    weights: [f32; 3],
    /// BT.2020 to BT.709 on linear light.
    to_709: bool,
    /// Target white in nits (output 1.0).
    target: f32,
    /// The shaders' highlight desaturation (0 in passthrough, which only clips).
    desat: f32,
    /// Output over input luminance (target white = 1) by `(nits / 10000)^(1/4)`, over [`LUT`] steps.
    gain: Rc<[f32]>,
}

#[derive(Clone, Copy, PartialEq)]
enum Signal {
    Pq,
    Hlg,
    /// SDR BT.2020: BT.1886 (gamma 2.4) linear light, re-encoded with gamma 2.4 as the shaders do.
    Sdr,
    /// Dolby Vision 5: intensity and two colour axes in PQ, no Y'CbCr.
    DolbyVision,
}

/// Steps of the signal and linear-light tables.
const LUT: usize = 4096;
/// Steps of the linear-to-sRGB table (fine enough for 8-bit shadows).
const OETF_LUT: usize = 16384;
/// How far highlights above the target white fade toward grey (the shaders' `HIGHLIGHT_DESAT`).
const HIGHLIGHT_DESAT: f32 = 0.4;
/// BT.709 luma weights: luminance of linear BT.709 RGB.
const LUMA_709: [f32; 3] = [0.2126, 0.7152, 0.0722];

impl Converter {
    pub(super) fn new(frame: &VideoFrame, bits: u32, settings: &VideoRenderSettings) -> Self {
        let scale = (1u32 << (bits - 8)) as f32;
        let max = ((1u32 << bits) - 1) as f32;
        let (y_black, y_span, c_zero, c_span) = if frame.color_range == ColorRange::Full {
            (0.0, max, 128.0 * scale, max)
        } else {
            (16.0 * scale, 219.0 * scale, 128.0 * scale, 224.0 * scale)
        };
        let (kr, kb) = match frame.color_space {
            ColorSpace::Bt601 => (0.299, 0.114),
            ColorSpace::Bt709 => (0.2126, 0.0722),
            // Dolby Vision's has no such matrix: these are the light of its BT.2020 colours.
            ColorSpace::Bt2020 | ColorSpace::DolbyVisionIpt => (0.2627, 0.0593),
        };
        let transfer = veylo_player::render::effective_transfer(frame.color_space, frame.transfer);
        let bt2020 = matches!(
            frame.color_space,
            ColorSpace::Bt2020 | ColorSpace::DolbyVisionIpt
        );
        let signal = match transfer {
            _ if frame.color_space == ColorSpace::DolbyVisionIpt => Some(Signal::DolbyVision),
            TransferFunction::Pq => Some(Signal::Pq),
            TransferFunction::Hlg => Some(Signal::Hlg),
            TransferFunction::Sdr => bt2020.then_some(Signal::Sdr),
        };
        let wide = signal.map(|signal| {
            let target = settings.clamped().hdr_target_nits;
            let dovi = frame.dovi.as_deref();
            let metadata = tone_mapping_metadata(frame.color_space, &frame.hdr_metadata, dovi);
            let peak = unmeasured_peak_nits(transfer, &metadata, None).max(target);
            let mode = settings.hdr_tone_map;
            Wide {
                signal,
                dovi: frame.dovi.clone(),
                weights: [kr, 1.0 - kr - kb, kb],
                to_709: bt2020,
                target,
                desat: if mode == HdrToneMapMode::Passthrough {
                    0.0
                } else {
                    HIGHLIGHT_DESAT
                },
                gain: gain_table(mode, peak, target),
            }
        });
        Self {
            y_black,
            y_span,
            c_zero,
            c_span,
            top: max,
            kr,
            kb,
            wide,
        }
    }

    pub(super) fn pixel(&self, y: u16, cb: u16, cr: u16) -> [u8; 3] {
        let yn = (f32::from(y) - self.y_black) / self.y_span;
        let cbn = (f32::from(cb) - self.c_zero) / self.c_span;
        let crn = (f32::from(cr) - self.c_zero) / self.c_span;
        let (kr, kb) = (self.kr, self.kb);
        let kg = 1.0 - kr - kb;
        let r = yn + 2.0 * (1.0 - kr) * crn;
        let b = yn + 2.0 * (1.0 - kb) * cbn;
        let g = (yn - kr * r - kb * b) / kg;
        let Some(wide) = &self.wide else {
            let q = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
            return [q(r), q(g), q(b)];
        };
        let idx = |v: f32| ((v.clamp(0.0, 1.0) * (LUT - 1) as f32) + 0.5) as usize;
        let w = wide.weights;
        let luminance = |c: [f32; 3]| w[0] * c[0] + w[1] * c[1] + w[2] * c[2];
        let mut rgb = if wide.signal == Signal::Sdr {
            let t = gamma_table();
            [t[idx(r)], t[idx(g)], t[idx(b)]]
        } else {
            let nits = match wide.signal {
                Signal::Hlg => {
                    // BT.2100 OOTF on a 1000-nit display: 1000 Ys^0.2 times the scene light.
                    let t = hlg_table();
                    let e = [t[idx(r)], t[idx(g)], t[idx(b)]];
                    let k = hlg_ootf_table()[idx(luminance(e).max(0.0).sqrt())];
                    e.map(|c| c * k)
                }
                Signal::DolbyVision => {
                    let ipt = match &wide.dovi {
                        Some(own) => {
                            let v = own.apply([y, cb, cr].map(|v| f32::from(v) / self.top));
                            std::array::from_fn(|c| v[c] - own.nonlinear_offset[c])
                        }
                        None => [yn, cbn, crn],
                    };
                    let t = pq_table();
                    let lms = turn(&gamut::DV_IPT_TO_LMS, ipt).map(|v| t[idx(v)]);
                    turn(&gamut::DV_LMS_TO_BT2020, lms)
                }
                _ => {
                    let t = pq_table();
                    [t[idx(r)], t[idx(g)], t[idx(b)]]
                }
            };
            // The shaders' `tone_map`: the curve on luminance, the colour scaled with it, and
            // highlights above the target white faded toward grey.
            let y_in = luminance(nits);
            if y_in <= 1e-6 {
                return [0, 0, 0];
            }
            let k = wide.gain[idx((y_in / 10000.0).sqrt().sqrt())];
            let y_out = y_in * k;
            let d = wide.desat * (1.0 - wide.target / y_in).clamp(0.0, 1.0);
            nits.map(|c| c * k + (y_out - c * k) * d)
        };
        if wide.to_709 {
            let [r, g, b] = rgb;
            rgb = [
                1.660_491 * r - 0.587_641 * g - 0.072_850 * b,
                -0.124_550 * r + 1.1329 * g - 0.008_349 * b,
                -0.018_151 * r - 0.100_579 * g + 1.118_73 * b,
            ];
        }
        let rgb = gamut_clip(rgb);
        if wide.signal == Signal::Sdr {
            let o = gamma_inverse_table();
            return rgb.map(|c| o[((c * (OETF_LUT - 1) as f32) + 0.5) as usize]);
        }
        let o = oetf_table();
        rgb.map(|c| o[((c * (OETF_LUT - 1) as f32) + 0.5) as usize])
    }
}

/// `m` times the column `c`.
fn turn(m: &[[f64; 3]; 3], c: [f32; 3]) -> [f32; 3] {
    m.map(|row| row[0] as f32 * c[0] + row[1] as f32 * c[1] + row[2] as f32 * c[2])
}

/// The shaders' `gamut_clip`: pulls linear BT.709 `rgb` toward its luminance just enough to land
/// in [0, 1], keeping luminance and hue and giving up saturation.
fn gamut_clip(rgb: [f32; 3]) -> [f32; 3] {
    let y = (LUMA_709[0] * rgb[0] + LUMA_709[1] * rgb[1] + LUMA_709[2] * rgb[2]).clamp(0.0, 1.0);
    let hi = rgb[0].max(rgb[1]).max(rgb[2]);
    let lo = rgb[0].min(rgb[1]).min(rgb[2]);
    let mut s = 1.0f32;
    if hi > 1.0 {
        s = s.min((1.0 - y) / (hi - y).max(1e-6));
    }
    if lo < 0.0 {
        s = s.min(y / (y - lo).max(1e-6));
    }
    let s = s.clamp(0.0, 1.0);
    rgb.map(|c| (y + (c - y) * s).clamp(0.0, 1.0))
}

/// SMPTE ST 2084: signal in 0..=1 to nits.
fn pq_eotf(e: f32) -> f32 {
    const M1: f64 = 0.159_301_757_812_5;
    const M2: f64 = 78.843_75;
    const C1: f64 = 0.835_937_5;
    const C2: f64 = 18.851_562_5;
    const C3: f64 = 18.687_5;
    let p = f64::from(e.clamp(0.0, 1.0)).powf(1.0 / M2);
    (((p - C1).max(0.0) / (C2 - C3 * p)).powf(1.0 / M1) * 10000.0) as f32
}

/// Nits to a PQ signal in 0..=1.
fn pq_inverse(nits: f32) -> f32 {
    const M1: f64 = 0.159_301_757_812_5;
    const M2: f64 = 78.843_75;
    const C1: f64 = 0.835_937_5;
    const C2: f64 = 18.851_562_5;
    const C3: f64 = 18.687_5;
    let y = (f64::from(nits) / 10000.0).clamp(0.0, 1.0).powf(M1);
    (((C1 + C2 * y) / (1.0 + C3 * y)).powf(M2)) as f32
}

/// The tone curve as output over input luminance (target white = 1) by `(nits / 10000)^(1/4)`,
/// over [`LUT`] steps. The thread's last table is kept: every frame of a film shares it.
fn gain_table(mode: HdrToneMapMode, peak: f32, target: f32) -> Rc<[f32]> {
    type Key = (HdrToneMapMode, u32, u32);
    thread_local! {
        static LAST: std::cell::RefCell<Option<(Key, Rc<[f32]>)>> = const { std::cell::RefCell::new(None) };
    }
    let key = (mode, peak.to_bits(), target.to_bits());
    if let Some(table) = LAST.with_borrow(|last| {
        last.as_ref()
            .filter(|(k, _)| *k == key)
            .map(|(_, t)| t.clone())
    }) {
        return table;
    }
    let table: Rc<[f32]> = (0..LUT)
        .map(|i| {
            let t = i as f32 / (LUT - 1) as f32;
            let nits = 10000.0 * (t * t) * (t * t);
            if nits > 0.0 {
                tone_curve(mode, nits, peak, target) / nits
            } else {
                1.0 / target
            }
        })
        .collect();
    LAST.set(Some((key, table.clone())));
    table
}

/// The shaders' tone curves: luminance in nits of a `peak`-nit source to linear output relative
/// to the `target`-nit white, in [0, 1]. Passthrough (no curve on an SDR surface) clips.
fn tone_curve(mode: HdrToneMapMode, nits: f32, peak: f32, target: f32) -> f32 {
    let out = match mode {
        HdrToneMapMode::Bt2390 => bt2390(nits, peak, target) / target,
        HdrToneMapMode::Spline => {
            let (src, dst) = (pq_inverse(peak), pq_inverse(target));
            pq_eotf(spline_pq(pq_inverse(nits).min(src), src, dst).min(dst)) / target
        }
        HdrToneMapMode::Hable => {
            const HABLE_EXPOSURE: f32 = 2.0;
            let white = hable(peak / target * HABLE_EXPOSURE).max(1e-6);
            hable(nits / target * HABLE_EXPOSURE) / white
        }
        HdrToneMapMode::Reinhard => {
            let (l, lw) = (nits / target, peak / target);
            l * (1.0 + l / (lw * lw)) / (1.0 + l)
        }
        HdrToneMapMode::Passthrough => nits / target,
    };
    out.clamp(0.0, 1.0)
}

/// The shaders' monotonic Hermite spline in absolute PQ: 1:1 below the knee, then a cubic to
/// (`src`, `dst`) whose end slope is 1.2 times the secant.
fn spline_pq(x: f32, src: f32, dst: f32) -> f32 {
    const KNEE_ALPHA: f32 = 3.6;
    const END_BETA: f32 = 1.2;
    if src <= dst {
        return x;
    }
    let k = ((KNEE_ALPHA * dst - src) / (KNEE_ALPHA - 1.0)).max(0.0);
    if x <= k {
        return x;
    }
    let w = src - k;
    let t = ((x - k) / w).clamp(0.0, 1.0);
    let (t2, t3) = (t * t, t * t * t);
    (2.0 * t3 - 3.0 * t2 + 1.0) * k
        + (t3 - 2.0 * t2 + t) * w
        + (-2.0 * t3 + 3.0 * t2) * dst
        + (t3 - t2) * END_BETA * (dst - k)
}

/// Hable / Uncharted 2 filmic curve.
fn hable(x: f32) -> f32 {
    let (a, b, c, d, e, f) = (0.15, 0.50, 0.10, 0.20, 0.02, 0.30);
    (x * (a * x + c * b) + d * e) / (x * (a * x + b) + d * f) - e / f
}

/// The BT.2390 EETF in the PQ domain: `nits` of a `peak`-nit source onto a `target`-nit display.
fn bt2390(nits: f32, peak: f32, target: f32) -> f32 {
    if peak <= target {
        return nits.min(target);
    }
    let src = pq_inverse(peak);
    let e1 = pq_inverse(nits) / src;
    let max_lum = pq_inverse(target) / src;
    let ks = (1.5 * max_lum - 0.5).max(0.0);
    let e2 = if e1 <= ks || ks >= 1.0 {
        e1
    } else {
        let t = ((e1 - ks) / (1.0 - ks)).min(1.0);
        let (t2, t3) = (t * t, t * t * t);
        (2.0 * t3 - 3.0 * t2 + 1.0) * ks
            + (t3 - 2.0 * t2 + t) * (1.0 - ks)
            + (-2.0 * t3 + 3.0 * t2) * max_lum
    };
    pq_eotf(e2 * src).min(target)
}

/// PQ signal to nits, over [`LUT`] steps.
fn pq_table() -> &'static [f32] {
    static T: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        (0..LUT)
            .map(|i| pq_eotf(i as f32 / (LUT - 1) as f32))
            .collect()
    })
}

/// HLG signal to scene light in 0..=1 (BT.2100 inverse OETF), over [`LUT`] steps.
fn hlg_table() -> &'static [f32] {
    static T: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        const A: f32 = 0.178_832_77;
        const B: f32 = 0.284_668_92;
        const C: f32 = 0.559_910_7;
        (0..LUT)
            .map(|i| {
                let e = i as f32 / (LUT - 1) as f32;
                if e <= 0.5 {
                    e * e / 3.0
                } else {
                    (((e - C) / A).exp() + B) / 12.0
                }
            })
            .collect()
    })
}

/// The BT.2100 HLG OOTF gain `1000 Ys^0.2` by `sqrt(Ys)`, over [`LUT`] steps (fine near black).
fn hlg_ootf_table() -> &'static [f32] {
    static T: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        (0..LUT)
            .map(|i| {
                let s = i as f32 / (LUT - 1) as f32;
                1000.0 * (s * s).powf(0.2)
            })
            .collect()
    })
}

/// BT.1886 (gamma 2.4) signal to linear light, over [`LUT`] steps.
fn gamma_table() -> &'static [f32] {
    static T: std::sync::OnceLock<Vec<f32>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        (0..LUT)
            .map(|i| (i as f32 / (LUT - 1) as f32).powf(2.4))
            .collect()
    })
}

/// Linear light in 0..=1 back to an 8-bit gamma-2.4 signal, over [`OETF_LUT`] steps.
fn gamma_inverse_table() -> &'static [u8] {
    static T: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        (0..OETF_LUT)
            .map(|i| ((i as f32 / (OETF_LUT - 1) as f32).powf(1.0 / 2.4) * 255.0).round() as u8)
            .collect()
    })
}

/// Linear light in 0..=1 to 8-bit sRGB, over [`OETF_LUT`] steps (the GPU shaders' output curve).
fn oetf_table() -> &'static [u8] {
    static T: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        (0..OETF_LUT)
            .map(|i| {
                let l = i as f32 / (OETF_LUT - 1) as f32;
                let v = if l <= 0.003_130_8 {
                    12.92 * l
                } else {
                    1.055 * l.powf(1.0 / 2.4) - 0.055
                };
                (v * 255.0).round().clamp(0.0, 255.0) as u8
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use veylo_player::HdrMetadata;

    fn p010(
        w: u32,
        h: u32,
        y10: u16,
        cb10: u16,
        cr10: u16,
        transfer: TransferFunction,
    ) -> VideoFrame {
        let (cw, ch) = (w.div_ceil(2) as usize, h.div_ceil(2) as usize);
        let word = |v: u16| (v << 6).to_le_bytes();
        VideoFrame {
            width: w,
            height: h,
            pts_secs: 0.0,
            format: PixelFormat::P010,
            color_space: ColorSpace::Bt2020,
            transfer,
            color_range: ColorRange::Limited,
            hdr_metadata: HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            y_plane: word(y10).repeat((w * h) as usize),
            y_stride: w * 2,
            uv_plane: [word(cb10), word(cr10)].concat().repeat(cw * ch),
            uv_stride: (cw * 4) as u32,
            chroma_location: veylo_player::ChromaLocation::default(),
            dovi: None,
        }
    }

    fn one(f: &VideoFrame) -> [u8; 3] {
        let (_, _, rgba) = frame_to_rgba(f, 64, &VideoRenderSettings::default()).unwrap();
        [rgba[0], rgba[1], rgba[2]]
    }

    /// The 10-bit limited-range code of a PQ signal for `nits`.
    fn pq_code(nits: f32) -> u16 {
        (64.0 + pq_inverse(nits) * 876.0).round() as u16
    }

    /// 8-bit sRGB of a grey at `nits` after the BT.2390 curve of a `peak`-nit source.
    fn graded(nits: f32, peak: f32) -> i32 {
        let l = bt2390(nits, peak, 203.0) / 203.0;
        ((1.055 * l.powf(1.0 / 2.4) - 0.055) * 255.0).round() as i32
    }

    fn near(px: [u8; 3], want: i32) -> bool {
        px.iter().all(|&c| (i32::from(c) - want).abs() <= 2)
    }

    #[test]
    fn pq_greys_follow_the_curve_and_black_is_black() {
        // No metadata: taken as a 1000-nit master, whose BT.2390 knee sits under 203 nits.
        let white = one(&p010(4, 2, pq_code(203.0), 512, 512, TransferFunction::Pq));
        assert!(
            near(white, graded(203.0, 1000.0)),
            "{white:?} vs {}",
            graded(203.0, 1000.0)
        );
        let black = one(&p010(4, 2, 64, 512, 512, TransferFunction::Pq));
        assert_eq!(black, [0, 0, 0]);
        // A master that peaks at the target white is shown as is.
        let mut f = p010(4, 2, pq_code(203.0), 512, 512, TransferFunction::Pq);
        f.hdr_metadata.max_cll = Some(203);
        assert!(near(one(&f), 255), "{:?}", one(&f));
    }

    #[test]
    fn pq_highlights_are_compressed_not_clipped_flat() {
        let mut f = p010(4, 2, pq_code(400.0), 512, 512, TransferFunction::Pq);
        f.hdr_metadata.max_cll = Some(1000);
        let at400 = one(&f);
        f.y_plane = (pq_code(1000.0) << 6).to_le_bytes().repeat(8);
        let at1000 = one(&f);
        // Neutral stays neutral, brighter stays brighter, each on the curve.
        assert!(
            near(at400, graded(400.0, 1000.0)),
            "{at400:?} vs {}",
            graded(400.0, 1000.0)
        );
        assert!(at1000[0] > at400[0], "{at400:?} {at1000:?}");
        assert!(near(at1000, graded(1000.0, 1000.0)), "{at1000:?}");
        // Under the knee of a 1000-nit master a grey keeps its level.
        f.y_plane = (pq_code(50.0) << 6).to_le_bytes().repeat(8);
        let expect = (((50.0f32 / 203.0).powf(1.0 / 2.4) * 1.055 - 0.055) * 255.0).round() as i32;
        assert!(near(one(&f), expect), "{:?} vs {expect}", one(&f));
    }

    /// Limited-range 10-bit BT.2020 Y'CbCr codes of non-linear R'G'B'.
    fn ycbcr2020(r: f32, g: f32, b: f32) -> (u16, u16, u16) {
        let (kr, kb) = (0.2627f32, 0.0593f32);
        let y = kr * r + (1.0 - kr - kb) * g + kb * b;
        let cb = (b - y) / (2.0 * (1.0 - kb));
        let cr = (r - y) / (2.0 * (1.0 - kr));
        let code = |v: f32, off: f32, span: f32| (off + v * span).round() as u16;
        (
            code(y, 64.0, 876.0),
            code(cb, 512.0, 896.0),
            code(cr, 512.0, 896.0),
        )
    }

    #[test]
    fn pq_red_keeps_its_luminance_through_the_gamut_clip() {
        // BT.2020 red of 203 nits (linear 1.0): BT.709 (1.66, -0.125, -0.018), pulled toward
        // its luminance 0.2627 into the cube as the shaders' gamut_clip does: (1.0, 0.058, 0.115)
        // linear, (255, 68, 95) in sRGB.
        // A 1000-nit master: 53 nits of luminance sit under the curve's knee.
        let (y, cb, cr) = ycbcr2020(pq_inverse(203.0), 0.0, 0.0);
        let mut f = p010(4, 2, y, cb, cr, TransferFunction::Pq);
        f.hdr_metadata.max_cll = Some(1000);
        let px = one(&f);
        assert!(px[0] >= 250, "{px:?}");
        assert!(
            (i32::from(px[1]) - 68).abs() <= 4 && (i32::from(px[2]) - 95).abs() <= 4,
            "{px:?}"
        );
    }

    #[test]
    fn a_saturated_highlight_fades_to_white_as_on_the_gpu() {
        // Full-code PQ red (10000 nits) of a 1000-nit master: its luminance lands on the target
        // white, which no BT.709 red can reach, so the luminance-keeping clip gives white.
        let (y, cb, cr) = ycbcr2020(1.0, 0.0, 0.0);
        let mut f = p010(4, 2, y, cb, cr, TransferFunction::Pq);
        f.hdr_metadata.max_cll = Some(1000);
        let px = one(&f);
        assert!(px.iter().all(|&c| c >= 245), "{px:?}");
    }

    #[test]
    fn sdr_bt2020_keeps_grey_and_converts_its_primaries() {
        let mut f = p010(4, 2, 503, 512, 512, TransferFunction::Sdr);
        assert_eq!(one(&f), [128, 128, 128]);
        // BT.2020 green: BT.709 (-0.588, 1.133, -0.101), clipped toward Y 0.678 to
        // (0.0, 0.922, 0.261), gamma 2.4 again: (0, 246, 146).
        let (y, cb, cr) = ycbcr2020(0.0, 1.0, 0.0);
        f = p010(4, 2, y, cb, cr, TransferFunction::Sdr);
        let px = one(&f);
        assert!(px[0] <= 8 && (i32::from(px[1]) - 246).abs() <= 3, "{px:?}");
        assert!((i32::from(px[2]) - 146).abs() <= 4, "{px:?}");
    }

    #[test]
    fn hlg_reference_white_follows_the_curve() {
        // HLG reference white is a 75% signal: 203 nits on the 1000-nit nominal display, then
        // the same BT.2390 curve as PQ with a 1000-nit peak.
        let code = (64.0f32 + 0.75 * 876.0).round() as u16;
        let px = one(&p010(4, 2, code, 512, 512, TransferFunction::Hlg));
        assert!(
            near(px, graded(203.0, 1000.0)),
            "{px:?} vs {}",
            graded(203.0, 1000.0)
        );
    }

    #[test]
    fn dolby_vision_5_is_no_ycbcr() {
        // A grey of its own: intensity alone, in the full range.
        let mut f = p010(4, 2, 0, 512, 512, TransferFunction::Pq);
        f.color_space = ColorSpace::DolbyVisionIpt;
        f.color_range = ColorRange::Full;
        let code = (pq_inverse(100.0) * 1023.0).round() as u16;
        f.y_plane = (code << 6).to_le_bytes().repeat(8);
        let want = graded(100.0, 1000.0);
        assert!(near(one(&f), want), "{:?} vs {want}", one(&f));
        // One of its colour axes up: red, where Y'CbCr would turn blue.
        f.uv_plane = [(700u16 << 6).to_le_bytes(), (512u16 << 6).to_le_bytes()]
            .concat()
            .repeat(2);
        let [r, g, b] = one(&f);
        assert!(r > g && r > b, "{r} {g} {b}");
    }

    #[test]
    fn ten_bit_sdr_keeps_its_precision() {
        // 10-bit code 503: (503 - 64) / 876 * 255 = 127.8 -> 128; its top 8 bits would give 127.
        let mut f = p010(4, 2, 503, 512, 512, TransferFunction::Sdr);
        f.color_space = ColorSpace::Bt709;
        assert_eq!(one(&f), [128, 128, 128]);
    }

    #[test]
    fn passthrough_clips_at_the_target() {
        let f = p010(4, 2, pq_code(1000.0), 512, 512, TransferFunction::Pq);
        let s = VideoRenderSettings {
            hdr_tone_map: HdrToneMapMode::Passthrough,
            ..Default::default()
        };
        let (_, _, rgba) = frame_to_rgba(&f, 64, &s).unwrap();
        assert_eq!(&rgba[..3], &[255, 255, 255]);
    }

    #[test]
    fn every_curve_is_monotonic_bounded_and_reaches_white_at_the_peak() {
        use HdrToneMapMode::*;
        for mode in [Bt2390, Spline, Hable, Reinhard] {
            let mut last = 0.0;
            for i in 1..=400 {
                let nits = i as f32 * 2.5;
                let out = tone_curve(mode, nits, 1000.0, 203.0);
                assert!(out >= last - 1e-4 && out <= 1.0, "{mode:?} {nits} -> {out}");
                last = out;
            }
            assert!(tone_curve(mode, 1000.0, 1000.0, 203.0) > 0.98, "{mode:?}");
        }
        // The spline keeps 1:1 up to its knee (higher than BT.2390's) and rolls off after it.
        let shown = |n: f32| tone_curve(Spline, n, 1000.0, 203.0) * 203.0;
        assert!((shown(60.0) - 60.0).abs() < 0.5, "{}", shown(60.0));
        assert!(
            shown(203.0) < 203.0 && shown(203.0) > bt2390(203.0, 1000.0, 203.0),
            "{}",
            shown(203.0)
        );
    }

    #[test]
    fn the_curve_table_is_built_once_per_film() {
        let a = gain_table(HdrToneMapMode::Spline, 1000.0, 203.0);
        let b = gain_table(HdrToneMapMode::Spline, 1000.0, 203.0);
        assert!(Rc::ptr_eq(&a, &b));
        let c = gain_table(HdrToneMapMode::Spline, 4000.0, 203.0);
        assert!(!Rc::ptr_eq(&a, &c) && c[LUT / 2] != a[LUT / 2]);
    }

    #[test]
    fn the_eetf_is_monotonic_and_bounded() {
        let mut last = 0.0;
        for i in 0..=100 {
            let nits = i as f32 * 10.0;
            let out = bt2390(nits, 1000.0, 203.0);
            assert!(out >= last - 1e-3 && out <= 203.0 + 1e-3, "{nits} -> {out}");
            last = out;
        }
        assert!((bt2390(50.0, 1000.0, 203.0) - 50.0).abs() < 0.5);
    }

    /// Regression: a telephone's film lay on its side where the CPU draws, pressed into a frame
    /// that stood.
    #[test]
    fn a_picture_is_turned_the_way_it_is_to_be_seen() {
        // Four pixels: 1 2 over 3 4, and a row more: 5 6.
        let rgba = |v: &[u8]| v.iter().flat_map(|v| [*v, 0, 0, 255]).collect::<Vec<u8>>();
        let of = |(w, h, out): (usize, usize, Vec<u8>)| {
            (w, h, out.chunks(4).map(|p| p[0]).collect::<Vec<u8>>())
        };
        let stored = || rgba(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(
            of(turned(2, 3, stored(), 0)),
            (2, 3, vec![1, 2, 3, 4, 5, 6])
        );
        assert_eq!(
            of(turned(2, 3, stored(), 90)),
            (3, 2, vec![5, 3, 1, 6, 4, 2])
        );
        assert_eq!(
            of(turned(2, 3, stored(), 180)),
            (2, 3, vec![6, 5, 4, 3, 2, 1])
        );
        assert_eq!(
            of(turned(2, 3, stored(), 270)),
            (3, 2, vec![2, 4, 6, 1, 3, 5])
        );
    }
}
