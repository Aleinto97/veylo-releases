//! The video layer under the interface: what does not depend on the platform (where the picture
//! sits, when a lent picture is handed to the display, which picture settings the layer cannot
//! do). The Android side is `video_layer_android.rs`; on other platforms nothing here is used.
//!
//! With direct output the decoder renders into a layer of its own that the display composes
//! under the window (in the stream's colours: HDR reaches the panel as it is). The interface
//! leaves the picture's rectangle transparent, so the layer's rectangle is the picture's: fit,
//! zoom, pan and a forced aspect ratio are that rectangle, the same one the GPU renderer draws.
#![cfg_attr(not(target_os = "android"), allow(dead_code))]

use veylo_player::hwdec::direct_output::DolbyVisionDecoder;
use veylo_player::{render::VideoRenderSettings, FitMode};

/// The most Dolby Vision decoders, and profile / level pairs per decoder, taken from the list.
const MAX_DV_DECODERS: usize = 16;
const MAX_DV_PAIRS: usize = 64;

/// `VeyloVideoLayer.dolbyVisionDecoders()`'s list: one decoder per line, its codec name, then
/// `profile:level` pairs. Names that are not plain codec names and malformed pairs are skipped;
/// a profile listed twice keeps its highest level.
pub fn parse_dv_decoders(list: &str) -> Vec<DolbyVisionDecoder> {
    let mut out: Vec<DolbyVisionDecoder> = Vec::new();
    for line in list.lines() {
        let mut words = line.split_ascii_whitespace();
        let Some(name) = words.next() else {
            continue;
        };
        let plain = !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        if !plain || out.iter().any(|d| d.name == name) {
            continue;
        }
        let mut profile_levels: Vec<(i32, i32)> = Vec::new();
        for pair in words.take(MAX_DV_PAIRS) {
            let Some((p, l)) = pair.split_once(':') else {
                continue;
            };
            let (Ok(p), Ok(l)) = (p.parse::<i32>(), l.parse::<i32>()) else {
                continue;
            };
            if p <= 0 || l <= 0 {
                continue;
            }
            match profile_levels.iter_mut().find(|(q, _)| *q == p) {
                Some(entry) => entry.1 = entry.1.max(l),
                None => profile_levels.push((p, l)),
            }
        }
        if !profile_levels.is_empty() {
            out.push(DolbyVisionDecoder {
                name: name.to_owned(),
                profile_levels,
            });
        }
        if out.len() == MAX_DV_DECODERS {
            break;
        }
    }
    out
}

/// The largest side of the layer (a zoomed 4K window stays well under it).
const MAX_SIDE: f64 = 16384.0;

/// Where the picture sits in a `window_w` x `window_h` pixel window: `[left, top, width, height]`
/// in pixels, possibly larger than the window (fill, zoom: the window clips it). The same
/// geometry as the GPU renderer's `uv_transform_view`: the forced aspect replaces `aspect`
/// (width / height in square pixels) before the fit, the zoom scales the fitted picture around
/// the centre and the pan moves it across whatever overflows. `None` without a window or aspect.
pub fn picture_rect(
    window_w: u32,
    window_h: u32,
    aspect: f64,
    fit: FitMode,
    settings: &VideoRenderSettings,
) -> Option<[i32; 4]> {
    let view = settings.clamped();
    let aspect = view.aspect_override.map_or(aspect, f64::from);
    if window_w == 0 || window_h == 0 || !aspect.is_finite() || aspect <= 0.0 {
        return None;
    }
    let (ww, wh) = (f64::from(window_w), f64::from(window_h));
    let ratio = aspect * wh / ww;
    let (cover_x, cover_y) = match fit {
        FitMode::Stretch => (1.0, 1.0),
        FitMode::Fit if ratio > 1.0 => (1.0, 1.0 / ratio),
        FitMode::Fit => (ratio, 1.0),
        FitMode::Fill if ratio > 1.0 => (ratio, 1.0),
        FitMode::Fill => (1.0, 1.0 / ratio),
    };
    let zoom = f64::from(view.zoom);
    let side = |cover: f64, window: f64, pan: f32| {
        // The window shows `scale` of the picture along this axis.
        let scale = 1.0 / (cover * zoom);
        let size = (window / scale).clamp(1.0, MAX_SIDE);
        let slack = ((1.0 - scale) * 0.5).max(0.0);
        let offset = 0.5 - 0.5 * scale + f64::from(pan) * slack;
        (-offset * (window / scale), size)
    };
    let (left, width) = side(cover_x, ww, view.pan_x);
    let (top, height) = side(cover_y, wh, view.pan_y);
    Some([
        left.round() as i32,
        top.round() as i32,
        width.round() as i32,
        height.round() as i32,
    ])
}

/// Whether `s` asks for work only the GPU renderer does: picture levels off neutral, sharpening
/// or debanding. Zoom, pan and a forced aspect ratio do not count (the layer's rectangle does
/// them), nor do the HDR tone-mapping options (a direct HDR picture is not tone-mapped).
pub fn needs_gpu(s: &VideoRenderSettings) -> bool {
    let off = |v: f32, neutral: f32| v.is_finite() && (v - neutral).abs() > 1e-3;
    off(s.brightness, 0.0)
        || off(s.contrast, 1.0)
        || off(s.saturation, 1.0)
        || off(s.gamma, 1.0)
        || off(s.sharpness, 0.0)
        || off(s.deband, 0.0)
}

/// How long before its time a picture is handed to the display (wall seconds), for a display
/// refreshing every `refresh_ms` and pictures `interval` seconds apart: 1.5 refreshes + 8 ms
/// (the compositor latches a buffer about a refresh ahead), at most two frame intervals and
/// 45 ms; 0 while either is unknown. Each picture carries its own due time, so handing two
/// over before the first is shown is fine; a lead under one refresh is not (on 60 fps video
/// every other picture then misses its refresh and is dropped).
pub fn present_lead_secs(refresh_ms: f64, interval: f64) -> f64 {
    if !(refresh_ms.is_finite() && refresh_ms > 1.0 && interval.is_finite() && interval > 0.0) {
        return 0.0;
    }
    (refresh_ms * 1.5e-3 + 0.008).min(interval * 2.0).min(0.045)
}

/// How many pictures of a film the display gets in a second at this `speed` (0: not known), for its
/// choice of a refresh rate.
pub fn pictures_a_second(fps: f64, speed: f64) -> f32 {
    let rate = fps * speed;
    if rate.is_finite() && rate > 0.0 {
        rate as f32
    } else {
        0.0
    }
}

/// The size of the buffers a `picture` (as displayed) is drawn into for a `panel` of so many
/// pixels: the picture's own, as far as the panel shows them. (The view has the interface's size,
/// which on most televisions is a quarter of the panel's.)
pub fn buffers_for(picture: (u32, u32), panel: (u32, u32)) -> (u32, u32) {
    let sides = |(w, h): (u32, u32)| (f64::from(w.max(h)), f64::from(w.min(h).max(1)));
    let panel = if panel.0 == 0 || panel.1 == 0 {
        (1920, 1080)
    } else {
        panel
    };
    let ((long, short), (most_long, most_short)) = (sides(picture), sides(panel));
    let scale = (most_long / long.max(1.0)).min(most_short / short).min(1.0);
    let side = |v: u32| ((f64::from(v) * scale / 2.0).round() as u32 * 2).max(2);
    (side(picture.0), side(picture.1))
}

/// The smoothed interval between pictures, from their timestamps.
#[derive(Debug, Clone, Copy)]
pub struct FrameInterval {
    last_pts: f64,
    secs: f64,
    /// Steps in a row that are longer than that.
    longer: u32,
}

/// So many longer steps in a row are the film's own pace; fewer are dropped pictures.
const LONGER_STEPS: u32 = 4;

impl Default for FrameInterval {
    fn default() -> Self {
        Self {
            last_pts: f64::NAN,
            secs: 0.0,
            longer: 0,
        }
    }
}

impl FrameInterval {
    /// Takes the next picture's timestamp; returns the interval so far (media seconds, 0 while
    /// unknown). Steps outside 2..250 ms (a seek, a gap, a reordered picture) leave it as it
    /// is, and so does a step over the gap of a dropped picture, unless they go on so: then a
    /// short step before them was the odd one.
    pub fn note(&mut self, pts: f64) -> f64 {
        let step = pts - self.last_pts;
        if step.is_finite() && step > 0.002 && step < 0.25 {
            self.longer = if step < self.secs * 1.6 {
                0
            } else {
                self.longer + 1
            };
            if self.secs <= 0.0 || step < self.secs * 0.6 || self.longer >= LONGER_STEPS {
                self.secs = step;
                self.longer = 0;
            } else if step < self.secs * 1.6 {
                self.secs = self.secs * 0.9 + step * 0.1;
            }
        }
        self.last_pts = pts;
        self.secs
    }
}

/// `veylo://debug-play?url=<percent-encoded file path or http(s) URL>`: the test link that
/// opens one stream in the player (honoured only in debuggable builds, or after
/// `setprop debug.veylo.play_link 1`; see `video_layer_android.rs`). `None` for any other link.
pub fn debug_play_target(link: &str) -> Option<String> {
    let (scheme, rest) = link.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("veylo") {
        return None;
    }
    let rest = rest.trim_start_matches('/');
    let (host, query) = rest.split_once('?')?;
    if host.trim_end_matches('/') != "debug-play" {
        return None;
    }
    let value = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("url="))?;
    let target = percent_decode(value)?;
    let ok =
        target.starts_with('/') || target.starts_with("http://") || target.starts_with("https://");
    (ok && target.len() <= 2048 && !target.contains(['\n', '\r', '\0'])).then_some(target)
}

fn percent_decode(s: &str) -> Option<String> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                let hex = bytes.get(i + 1..i + 3)?;
                let hex = std::str::from_utf8(hex).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8(out).ok()
}

/// A picture the GPU drew on the layer and lost with the layer's Surface (Home, screen off).
/// The interface may see the picture go, and draw more frames, before the new Surface is there:
/// the loss is remembered until then. Paused, nothing else would bring the picture back.
#[derive(Debug, Default)]
pub struct LostPicture(bool);

impl LostPicture {
    /// Once per interface frame, with whether a picture went just now. Returns whether the
    /// stream should show its picture again.
    pub fn ask_again(&mut self, lost: bool, has_surface: bool, paused: bool) -> bool {
        self.0 |= lost;
        // While playing the next picture finds the new Surface by itself.
        has_surface && std::mem::take(&mut self.0) && paused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Regression: a paused HDR film drawn by the GPU stayed black after Home when an interface
    /// frame ran before the new Surface was there.
    #[test]
    fn a_lost_picture_is_asked_for_once_there_is_a_surface() {
        let mut lost = LostPicture::default();
        assert!(!lost.ask_again(false, true, true), "nothing lost");
        // Home: the picture goes, more frames follow without a Surface.
        assert!(!lost.ask_again(true, false, true));
        assert!(!lost.ask_again(false, false, true));
        // Back: asked for with the first frame that has one, and only once.
        assert!(lost.ask_again(false, true, true));
        assert!(!lost.ask_again(false, true, true));
        // The Surface was replaced between two frames.
        assert!(lost.ask_again(true, true, true));
        // Playing: the next picture comes anyway, and the loss is not kept for a later pause.
        assert!(!lost.ask_again(true, true, false));
        assert!(!lost.ask_again(false, true, true));
    }

    fn neutral() -> VideoRenderSettings {
        VideoRenderSettings::default()
    }

    #[test]
    fn fit_letterboxes_and_pillarboxes() {
        // 2.39:1 in a 16:9 window: full width, bars above and below.
        let r = picture_rect(1920, 1080, 2.4, FitMode::Fit, &neutral()).unwrap();
        assert_eq!(r, [0, 140, 1920, 800]);
        // 4:3 in a 16:9 window: full height, bars left and right.
        let r = picture_rect(1920, 1080, 4.0 / 3.0, FitMode::Fit, &neutral()).unwrap();
        assert_eq!(r, [240, 0, 1440, 1080]);
        // The window's own aspect: the whole window.
        let r = picture_rect(2560, 1600, 1.6, FitMode::Fit, &neutral()).unwrap();
        assert_eq!(r, [0, 0, 2560, 1600]);
    }

    #[test]
    fn fill_overflows_and_stretch_ignores_aspect() {
        let r = picture_rect(1920, 1080, 2.4, FitMode::Fill, &neutral()).unwrap();
        assert_eq!(r, [-336, 0, 2592, 1080]);
        let r = picture_rect(1920, 1080, 4.0 / 3.0, FitMode::Fill, &neutral()).unwrap();
        assert_eq!(r, [0, -180, 1920, 1440]);
        let r = picture_rect(1920, 1080, 2.4, FitMode::Stretch, &neutral()).unwrap();
        assert_eq!(r, [0, 0, 1920, 1080]);
    }

    #[test]
    fn zoom_pan_and_forced_aspect_move_the_rectangle() {
        let zoomed = VideoRenderSettings {
            zoom: 2.0,
            ..neutral()
        };
        let r = picture_rect(1920, 1080, 16.0 / 9.0, FitMode::Fit, &zoomed).unwrap();
        assert_eq!(r, [-960, -540, 3840, 2160]);
        // Panned fully right: the picture's right edge meets the window's.
        let panned = VideoRenderSettings {
            pan_x: 1.0,
            ..zoomed
        };
        let r = picture_rect(1920, 1080, 16.0 / 9.0, FitMode::Fit, &panned).unwrap();
        assert_eq!(r, [-1920, -540, 3840, 2160]);
        // A pan does nothing where the picture does not overflow.
        let small = VideoRenderSettings {
            zoom: 0.5,
            pan_x: 1.0,
            pan_y: -1.0,
            ..neutral()
        };
        let r = picture_rect(1920, 1080, 16.0 / 9.0, FitMode::Fit, &small).unwrap();
        assert_eq!(r, [480, 270, 960, 540]);
        let forced = VideoRenderSettings {
            aspect_override: Some(4.0 / 3.0),
            ..neutral()
        };
        let r = picture_rect(1920, 1080, 16.0 / 9.0, FitMode::Fit, &forced).unwrap();
        assert_eq!(r, [240, 0, 1440, 1080]);
    }

    #[test]
    fn the_rectangle_matches_the_renderers_transform() {
        use veylo_player::render::uv_transform_view;
        let cases = [
            (1920, 1080, 3840, 1600, FitMode::Fit, 1.0, 0.0, 0.0),
            (1920, 1080, 3840, 1600, FitMode::Fill, 1.0, 0.5, 0.0),
            (2560, 1600, 1920, 1080, FitMode::Fit, 1.7, -1.0, 0.3),
            (1280, 720, 720, 576, FitMode::Fill, 3.0, 1.0, -1.0),
            (1080, 2400, 1920, 1080, FitMode::Stretch, 0.5, 0.0, 0.0),
        ];
        for (ww, wh, vw, vh, fit, zoom, pan_x, pan_y) in cases {
            let s = VideoRenderSettings {
                zoom,
                pan_x,
                pan_y,
                ..neutral()
            };
            let aspect = f64::from(vw) / f64::from(vh);
            let [l, t, w, h] = picture_rect(ww, wh, aspect, fit, &s).unwrap();
            // The renderer maps window (0..1) to picture UV as `uv = offset + scale * x`.
            let [sx, sy, ox, oy] = uv_transform_view(vw, vh, (1, 1), 0, ww, wh, fit, &s);
            let (ww, wh) = (ww as f32, wh as f32);
            let near = |a: f32, b: f32| (a - b).abs() <= 1.0;
            assert!(
                near(l as f32, -ox / sx * ww),
                "left {l} for {fit:?} x{zoom}"
            );
            assert!(near(t as f32, -oy / sy * wh), "top {t} for {fit:?} x{zoom}");
            assert!(near(w as f32, ww / sx), "width {w} for {fit:?} x{zoom}");
            assert!(near(h as f32, wh / sy), "height {h} for {fit:?} x{zoom}");
        }
    }

    #[test]
    fn hostile_sizes_give_no_rectangle_or_a_bounded_one() {
        assert_eq!(picture_rect(0, 1080, 1.7, FitMode::Fit, &neutral()), None);
        assert_eq!(picture_rect(1920, 0, 1.7, FitMode::Fit, &neutral()), None);
        assert_eq!(
            picture_rect(1920, 1080, f64::NAN, FitMode::Fit, &neutral()),
            None
        );
        assert_eq!(
            picture_rect(1920, 1080, 0.0, FitMode::Fit, &neutral()),
            None
        );
        let wild = VideoRenderSettings {
            zoom: f32::INFINITY,
            pan_x: f32::NAN,
            ..neutral()
        };
        let r = picture_rect(u32::MAX, 1, 1e-9, FitMode::Fill, &wild).unwrap();
        assert!(r[2] >= 1 && r[2] <= MAX_SIDE as i32 && r[3] >= 1 && r[3] <= MAX_SIDE as i32);
    }

    #[test]
    fn only_colour_work_needs_the_gpu() {
        assert!(!needs_gpu(&neutral()));
        let view = VideoRenderSettings {
            zoom: 2.0,
            pan_x: 0.5,
            aspect_override: Some(2.0),
            ..neutral()
        };
        assert!(!needs_gpu(&view), "the layer's rectangle does these");
        for s in [
            VideoRenderSettings {
                brightness: 0.1,
                ..neutral()
            },
            VideoRenderSettings {
                contrast: 1.2,
                ..neutral()
            },
            VideoRenderSettings {
                saturation: 0.0,
                ..neutral()
            },
            VideoRenderSettings {
                gamma: 0.9,
                ..neutral()
            },
            VideoRenderSettings {
                sharpness: 0.5,
                ..neutral()
            },
            VideoRenderSettings {
                deband: 0.5,
                ..neutral()
            },
        ] {
            assert!(needs_gpu(&s));
        }
    }

    #[test]
    fn present_lead() {
        assert_eq!(present_lead_secs(0.0, 0.04), 0.0);
        assert_eq!(present_lead_secs(16.6, 0.0), 0.0);
        assert_eq!(present_lead_secs(f64::NAN, 0.04), 0.0);
        // 60 Hz, 20 fps: 1.5 refreshes + 8 ms.
        assert!((present_lead_secs(1000.0 / 60.0, 1.0 / 20.0) - 0.033).abs() < 1e-9);
        // 60 Hz, 24 fps and 60 fps: the same 1.5 refreshes + 8 ms.
        assert!((present_lead_secs(1000.0 / 60.0, 1.0 / 24.0) - 0.033).abs() < 1e-9);
        assert!((present_lead_secs(1000.0 / 60.0, 1.0 / 60.0) - 0.033).abs() < 1e-9);
        // 120 fps content on a 60 Hz display: two intervals.
        assert!((present_lead_secs(1000.0 / 60.0, 1.0 / 120.0) - 2.0 / 120.0).abs() < 1e-9);
        // A slow display: capped.
        assert_eq!(present_lead_secs(1000.0 / 24.0, 1.0), 0.045);
    }

    #[test]
    fn frame_interval_ignores_seeks_and_gaps() {
        let mut f = FrameInterval::default();
        assert_eq!(f.note(10.0), 0.0);
        assert!((f.note(10.04) - 0.04).abs() < 1e-9);
        // A seek: unchanged.
        assert!((f.note(500.0) - 0.04).abs() < 1e-9);
        assert!((f.note(500.04) - 0.04).abs() < 1e-9);
        // A dropped picture (two intervals): unchanged.
        assert!((f.note(500.12) - 0.04).abs() < 1e-9);
        // Backwards and nonsense: unchanged.
        assert!((f.note(499.0) - 0.04).abs() < 1e-9);
        assert!((f.note(f64::NAN) - 0.04).abs() < 1e-9);
    }

    #[test]
    fn dolby_vision_decoder_lists() {
        let list = "c2.vendor.dolby.decoder 32:256 256:64 256:256 bad 1:x\n\
                    \n\
                    OMX.evil\u{1b}name 32:256\n\
                    c2.vendor.empty\n\
                    c2.vendor.dolby.decoder 128:256\n\
                    OMX.MTK.VIDEO.DECODER.DVHE 16:256 -1:5\n";
        let d = parse_dv_decoders(list);
        assert_eq!(
            d,
            vec![
                DolbyVisionDecoder {
                    name: "c2.vendor.dolby.decoder".into(),
                    profile_levels: vec![(32, 256), (256, 256)],
                },
                DolbyVisionDecoder {
                    name: "OMX.MTK.VIDEO.DECODER.DVHE".into(),
                    profile_levels: vec![(16, 256)],
                },
            ]
        );
        assert!(parse_dv_decoders("").is_empty());
        let many: String = (0..40).map(|i| format!("c2.d{i} 256:256\n")).collect();
        assert_eq!(parse_dv_decoders(&many).len(), MAX_DV_DECODERS);
    }

    #[test]
    fn debug_play_links() {
        assert_eq!(
            debug_play_target("veylo://debug-play?url=http%3A%2F%2F127.0.0.1%3A8765%2Fclip.mkv"),
            Some("http://127.0.0.1:8765/clip.mkv".into())
        );
        assert_eq!(
            debug_play_target("VEYLO://debug-play/?x=1&url=%2Fdata%2Fuser%2F0%2Fa%2Ffiles%2Fc.mp4"),
            Some("/data/user/0/a/files/c.mp4".into())
        );
        for other in [
            "veylo://install?url=https%3A%2F%2Fexample.invalid%2Fmanifest.json",
            "stremio://debug-play?url=%2Fa",
            "veylo://debug-play",
            "veylo://debug-play?url=",
            "veylo://debug-play?url=ftp%3A%2F%2Fa",
            "veylo://debug-play?url=relative.mp4",
            "veylo://debug-play?url=%2Fa%0Ab",
            "veylo://debug-play?url=%ZZ",
            "veylo://debug-play?url=%2",
            "veylo://debug-play?url=%FF",
        ] {
            assert_eq!(debug_play_target(other), None, "{other}");
        }
    }

    /// Regression: one step of 5 ms (a joined file) fixed the interval there for the rest of the
    /// film, and its pictures were handed over too late.
    #[test]
    fn one_short_step_is_forgotten_after_a_few_regular_ones() {
        let mut f = FrameInterval::default();
        f.note(0.0);
        f.note(0.005);
        for i in 1..=100 {
            f.note(0.005 + f64::from(i) * 0.04);
        }
        assert!((f.note(4.045) - 0.04).abs() < 0.001);
        // A dropped picture now and then is none of its business.
        for i in 0..50 {
            f.note(5.0 + f64::from(i) * 0.04 + f64::from(i / 5) * 0.04);
        }
        assert!((f.note(9.0) - 0.04).abs() < 0.001);
    }

    #[test]
    fn hdr_is_drawn_with_the_pixels_the_panel_has() {
        assert_eq!(buffers_for((3840, 2160), (3840, 2160)), (3840, 2160));
        assert_eq!(buffers_for((3840, 1608), (3840, 2160)), (3840, 1608));
        assert_eq!(buffers_for((1920, 1080), (3840, 2160)), (1920, 1080));
        // A phone, whichever way it is held, and a picture taken upright.
        assert_eq!(buffers_for((3840, 2160), (1080, 2400)), (1920, 1080));
        assert_eq!(buffers_for((2160, 3840), (1080, 2400)), (1080, 1920));
        assert_eq!(buffers_for((3840, 2160), (0, 0)), (1920, 1080), "not known");
    }

    #[test]
    fn a_film_played_faster_asks_for_a_faster_display() {
        assert_eq!(pictures_a_second(24.0, 1.0), 24.0);
        assert_eq!(pictures_a_second(24.0, 2.0), 48.0);
        for unknown in [(0.0, 1.0), (f64::NAN, 1.0), (24.0, 0.0), (-1.0, 1.0)] {
            assert_eq!(pictures_a_second(unknown.0, unknown.1), 0.0);
        }
    }
}
