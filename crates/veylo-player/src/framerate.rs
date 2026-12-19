//! The video stream's nominal frame rate.
//!
//! The rate is used to pick a display refresh mode that is a whole multiple
//! of the content rate, so it has to be the stream's rate and not something
//! measured from delivery. Sources, in order of trust:
//!
//! 1. the container (Matroska `DefaultDuration`, MP4 `stts`, TS/HLS
//!    presentation timestamps), snapped to a standard rate when within 0.1 %;
//! 2. the bitstream's VUI timing (H.264 / HEVC `vui_timing_info`);
//! 3. [`PtsEstimator`]: the span of sorted presentation timestamps over the
//!    longest evenly spaced run. A millisecond timescale makes single deltas
//!    41 or 42 ms, but the span of many frames averages that rounding out.

use crate::bitstream::{h264, hevc, rbsp_from_ebsp};
use crate::{VideoCodec, VideoTrackInfo};

/// Standard rates worth snapping to.
pub const STANDARD_RATES: [f64; 13] = [
    24000.0 / 1001.0,
    24.0,
    25.0,
    30000.0 / 1001.0,
    30.0,
    48000.0 / 1001.0,
    48.0,
    50.0,
    60000.0 / 1001.0,
    60.0,
    100.0,
    120000.0 / 1001.0,
    120.0,
];

/// Relative distance within which a rate is taken to be a standard one.
const SNAP_TOLERANCE: f64 = 0.001;

/// Whether `fps` is a plausible frame rate.
pub fn plausible(fps: f64) -> bool {
    fps.is_finite() && (1.0..=1000.0).contains(&fps)
}

/// The standard rate nearest `fps` when within 0.1 % of it, else `fps`.
pub fn snap(fps: f64) -> f64 {
    if !plausible(fps) {
        return fps;
    }
    STANDARD_RATES
        .iter()
        .map(|&r| (r, (fps - r).abs() / r))
        .filter(|&(_, e)| e <= SNAP_TOLERANCE)
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map_or(fps, |(r, _)| r)
}

/// A frame rate from VUI timing fields; `ticks_per_frame` is 2 for H.264
/// (a tick is a field) and 1 for HEVC.
fn rate_from_ticks(num_units_in_tick: u32, time_scale: u32, ticks_per_frame: u32) -> Option<f64> {
    if num_units_in_tick == 0 || time_scale == 0 {
        return None;
    }
    let fps = f64::from(time_scale) / (f64::from(num_units_in_tick) * f64::from(ticks_per_frame));
    plausible(fps).then(|| snap(fps))
}

/// The frame rate the SPS VUI of an `avcC` / `hvcC` record signals.
pub fn vui_rate(codec: &VideoCodec, extra_data: &[u8]) -> Option<f64> {
    match codec {
        VideoCodec::H264 => {
            // avcC: 5 header bytes, count & 31, then u16-length SPS NALs.
            let count = usize::from(*extra_data.get(5)? & 0x1f);
            let mut pos = 6;
            for _ in 0..count {
                let len = usize::from(u16::from_be_bytes([
                    *extra_data.get(pos)?,
                    *extra_data.get(pos + 1)?,
                ]));
                let nal = extra_data.get(pos + 2..pos + 2 + len)?;
                pos += 2 + len;
                if nal.len() < 2 {
                    continue;
                }
                if let Ok(sps) = h264::Sps::parse(&rbsp_from_ebsp(&nal[1..])) {
                    if let Some(v) = sps.vui.filter(|v| v.timing_info_present_flag) {
                        return rate_from_ticks(v.num_units_in_tick, v.time_scale, 2);
                    }
                }
            }
            None
        }
        VideoCodec::Hevc => {
            let cfg = hevc::HvccConfig::parse(extra_data).ok()?;
            cfg.sps().iter().find_map(|nal| {
                let sps = hevc::Sps::parse(&rbsp_from_ebsp(nal.get(2..)?)).ok()?;
                let v = sps.vui.filter(|v| v.timing_info_present_flag)?;
                rate_from_ticks(v.num_units_in_tick, v.time_scale, 1)
            })
        }
        _ => None,
    }
}

/// Settles a demuxer's rate: a plausible container rate (snapped), else the
/// VUI rate, else 0 (unknown; [`PtsEstimator`] may fill it in later).
pub fn complete_track(track: &mut VideoTrackInfo) {
    track.fps = if plausible(track.fps) {
        snap(track.fps)
    } else {
        vui_rate(&track.codec, &track.extra_data).unwrap_or(0.0)
    };
}

/// Frame rate from presentation timestamps in any order (decode order with
/// B-frames included): the sorted timestamps' span over the longest run of
/// evenly spaced frames, snapped to a standard rate. `None` below 12 frames
/// or without a run of 8 even frames.
pub fn estimate_from_pts(pts: &[f64]) -> Option<f64> {
    let mut v: Vec<f64> = pts.iter().copied().filter(|p| p.is_finite()).collect();
    v.sort_by(f64::total_cmp);
    v.dedup_by(|b, a| *b - *a < 1e-6);
    if v.len() < 12 {
        return None;
    }
    let deltas: Vec<f64> = v.windows(2).map(|w| w[1] - w[0]).collect();
    let mut sorted = deltas.clone();
    sorted.sort_by(f64::total_cmp);
    let median = sorted[sorted.len() / 2];
    if median <= 0.0 {
        return None;
    }
    // Longest run of deltas near the median; (start, frame intervals).
    let (mut best, mut start) = ((0, 0), 0);
    for i in 0..=deltas.len() {
        let even = deltas
            .get(i)
            .is_some_and(|&d| d >= 0.8 * median && d <= 1.2 * median);
        if !even {
            if i - start > best.1 {
                best = (start, i - start);
            }
            start = i + 1;
        }
    }
    let (first, n) = best;
    if n < 8 {
        return None;
    }
    let fps = n as f64 / (v[first + n] - v[first]);
    plausible(fps).then(|| snap(fps))
}

/// Collects presentation timestamps from the first packets of a stream and
/// yields the rate once it has enough. A window that gives no rate (a
/// stretch of variable timing, a gap) is followed by another one, up to
/// [`ESTIMATOR_ATTEMPTS`] windows.
#[derive(Debug, Default)]
pub struct PtsEstimator {
    pts: Vec<f64>,
    done: bool,
    /// Full windows that gave no rate.
    failures: u32,
}

const ESTIMATOR_WINDOW: usize = 96;
/// Windows tried before giving up on a stream with no regular timing.
const ESTIMATOR_ATTEMPTS: u32 = 8;

impl PtsEstimator {
    /// Adds a video packet's timestamp; the rate when the window is full.
    pub fn push(&mut self, pts: f64) -> Option<f64> {
        if self.done || !pts.is_finite() {
            return None;
        }
        self.pts.push(pts);
        if self.pts.len() < ESTIMATOR_WINDOW {
            return None;
        }
        let rate = estimate_from_pts(&self.pts);
        self.pts.clear();
        match rate {
            Some(_) => {
                self.done = true;
                self.pts = Vec::new();
            }
            None => {
                self.failures += 1;
                if self.failures >= ESTIMATOR_ATTEMPTS {
                    self.done = true;
                    self.pts = Vec::new();
                }
            }
        }
        rate
    }

    /// A seek: timestamps collected so far no longer join up with the next
    /// ones, so the window starts over (a found rate is kept).
    pub fn restart(&mut self) {
        self.pts.clear();
    }

    /// Whether the estimator has stopped collecting.
    pub fn is_done(&self) -> bool {
        self.done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_to_standard_rates() {
        assert_eq!(snap(23.976_024), 24000.0 / 1001.0);
        assert_eq!(snap(23.98), 24000.0 / 1001.0);
        assert_eq!(snap(24.01), 24.0);
        assert_eq!(snap(59.94), 60000.0 / 1001.0);
        assert_eq!(snap(119.88), 120000.0 / 1001.0);
        assert_eq!(snap(22.887), 22.887);
        assert_eq!(snap(0.0), 0.0);
    }

    #[test]
    fn millisecond_timestamps_of_23_976_content_are_exact() {
        // 1 ms timescale: every PTS is rounded, so deltas are 41 or 42 ms;
        // decode order has B-frame reordering too.
        let mut pts: Vec<f64> = (0..96)
            .map(|i| (f64::from(i) * 1001.0 / 24.0).round() / 1000.0)
            .collect();
        for c in pts.chunks_mut(4) {
            if c.len() == 4 {
                c.swap(1, 3);
            }
        }
        let fps = estimate_from_pts(&pts).unwrap();
        assert_eq!(fps, 24000.0 / 1001.0);
        let mut est = PtsEstimator::default();
        let got = pts.iter().find_map(|&p| est.push(p));
        assert_eq!(got, Some(24000.0 / 1001.0));
        assert!(est.is_done());
    }

    #[test]
    fn a_gap_or_dropped_frames_do_not_skew_the_estimate() {
        let mut pts: Vec<f64> = (0..40).map(|i| f64::from(i) / 25.0).collect();
        pts.extend((0..40).map(|i| 30.0 + f64::from(i) / 25.0));
        assert_eq!(estimate_from_pts(&pts), Some(25.0));
        assert_eq!(estimate_from_pts(&pts[..5]), None);
    }

    #[test]
    fn the_estimator_tries_again_after_a_window_without_a_rate() {
        let mut est = PtsEstimator::default();
        // A window of irregular timestamps: no rate, but not done.
        let mut t = 0.0;
        for i in 0..ESTIMATOR_WINDOW {
            t += if i % 2 == 0 { 0.01 } else { 0.13 };
            assert_eq!(est.push(t), None);
        }
        assert!(!est.is_done(), "a failed window is retried");
        // Half a window, then a seek: the half window is forgotten.
        for i in 0..ESTIMATOR_WINDOW / 2 {
            assert_eq!(est.push(100.0 + f64::from(i as u32) * 0.37), None);
        }
        est.restart();
        let got = (0..ESTIMATOR_WINDOW).find_map(|i| est.push(200.0 + f64::from(i as u32) / 25.0));
        assert_eq!(got, Some(25.0));
        assert!(est.is_done());
    }

    #[test]
    fn the_estimator_gives_up_after_enough_failed_windows() {
        let mut est = PtsEstimator::default();
        let mut t = 0.0;
        for i in 0..ESTIMATOR_WINDOW * ESTIMATOR_ATTEMPTS as usize {
            t += if i % 2 == 0 { 0.01 } else { 0.13 };
            assert_eq!(est.push(t), None);
        }
        assert!(est.is_done());
    }

    #[test]
    fn vui_timing_gives_the_rate() {
        assert_eq!(rate_from_ticks(1001, 48000, 2), Some(24000.0 / 1001.0));
        assert_eq!(rate_from_ticks(1001, 24000, 1), Some(24000.0 / 1001.0));
        assert_eq!(rate_from_ticks(1, 50, 2), Some(25.0));
        assert_eq!(rate_from_ticks(0, 50, 1), None);
        assert_eq!(rate_from_ticks(1, 90_000, 1), None);
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    fn track(codec: VideoCodec, fps: f64, extra_data: Vec<u8>) -> VideoTrackInfo {
        VideoTrackInfo {
            track_id: 1,
            codec,
            width: 1280,
            height: 720,
            fps,
            timescale: 1000,
            duration_secs: 1.0,
            extra_data,
            nal_length_size: 4,
            color_space: None,
            color_range: None,
            transfer: None,
            hdr_metadata: crate::HdrMetadata::default(),
            sar: (1, 1),
            rotation_deg: 0,
            dolby_vision_profile: None,
        }
    }

    #[test]
    fn h264_sps_vui_timing_is_parsed_from_avcc() {
        // libx264 1280x720 High@3.1, time_scale 60 / 1 tick: 30 fps.
        let sps = hex("6764001facd9405005bb0110000003001000000303c0f1831960");
        let mut avcc = vec![1, 100, 0, 31, 0xff, 0xe1];
        avcc.extend((sps.len() as u16).to_be_bytes());
        avcc.extend(&sps);
        avcc.extend([0, 0]);
        assert_eq!(vui_rate(&VideoCodec::H264, &avcc), Some(30.0));
        let mut t = track(VideoCodec::H264, 0.0, avcc);
        complete_track(&mut t);
        assert_eq!(t.fps, 30.0);
        assert_eq!(vui_rate(&VideoCodec::H264, &[1, 2]), None);
    }

    #[test]
    fn complete_track_prefers_container_then_unknown() {
        let mut t = track(VideoCodec::Av1, 23.976_000, Vec::new());
        complete_track(&mut t);
        assert_eq!(t.fps, 24000.0 / 1001.0);
        t.fps = 0.0;
        complete_track(&mut t);
        assert_eq!(t.fps, 0.0);
    }
}
