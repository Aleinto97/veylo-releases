//! Which quality of a stream (HLS, DASH) is played: by what the device decodes,
//! by its screen, and by the line, which is measured by every segment.

use std::cmp::Reverse;

use super::loader::Progress;
use crate::decoders::{DecodeCaps, DecodePath};
use crate::VideoCodec;

/// What a host knows before a stream is opened, for the choice of its
/// quality and of its first segment.
#[derive(Debug, Clone, Default)]
pub struct StreamHints {
    /// What the device decodes. `None`: not known, everything counts.
    pub decodes: Option<DecodeCaps>,
    /// The line in bits a second, as it was seen last.
    pub line_bps: Option<f64>,
    /// The screen in pixels: more than it shows is not loaded.
    pub screen: Option<(u32, u32)>,
    /// Where the film goes on, in seconds: there it is loaded first.
    pub start_secs: f64,
    /// The quality that played, in bits a second, of a stream that is opened
    /// again.
    pub quality: Option<u64>,
}

/// A quality, as its playlist or manifest describes it.
#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Quality {
    /// The most bits a second it takes.
    pub bandwidth: u64,
    pub size: Option<(u32, u32)>,
    /// Whether it says its codecs, and that of its pictures, where it is one
    /// that is played.
    pub declared: bool,
    pub video: Option<VideoCodec>,
    pub ten_bit: bool,
    pub dolby_vision: Option<u8>,
}

/// The video codec a `CODECS` list names, and whether its pictures have more
/// than 8 bits.
pub(super) fn video_codec(codecs: &str) -> Option<(VideoCodec, bool)> {
    codecs.split(',').find_map(|c| {
        let c = c.trim().to_ascii_lowercase();
        let mut parts = c.split('.').skip(1);
        let first = parts.next().unwrap_or("");
        let depth = parts.nth(1).unwrap_or("");
        if c.starts_with("avc1") || c.starts_with("avc3") {
            // The profile: High 10 and its like.
            Some((
                VideoCodec::H264,
                matches!(first.get(..2), Some("6e" | "7a" | "f4")),
            ))
        } else if c.starts_with("hvc1") || c.starts_with("hev1") {
            let profile = first.trim_start_matches(|p: char| p.is_ascii_alphabetic());
            Some((VideoCodec::Hevc, !matches!(profile, "" | "1")))
        } else if c.starts_with("av01") {
            Some((VideoCodec::Av1, matches!(depth, "10" | "12")))
        } else if c.starts_with("vp09") || c.starts_with("vp9") {
            Some((
                VideoCodec::Vp9,
                matches!(first, "02" | "03") || matches!(depth, "10" | "12"),
            ))
        } else {
            super::dovi_codec(&c).map(|(codec, _)| (codec, true))
        }
    })
}

impl Quality {
    pub fn is_playable(&self) -> bool {
        !self.declared || self.video.is_some()
    }

    /// Who decodes it on this device.
    fn path(&self, hints: &StreamHints) -> DecodePath {
        let (Some(caps), Some(video)) = (&hints.decodes, &self.video) else {
            return DecodePath::Hardware;
        };
        let codec = match video {
            VideoCodec::H264 => caps.h264,
            VideoCodec::Hevc => caps.hevc,
            VideoCodec::Vp9 => caps.vp9,
            VideoCodec::Av1 => caps.av1,
            VideoCodec::Unknown(_) => return DecodePath::Unsupported,
        };
        let (w, h) = self.size.unwrap_or((0, 0));
        codec.path(self.ten_bit, w, h)
    }

    /// Whether it is decoded here at all.
    pub fn is_decoded(&self, hints: &StreamHints) -> bool {
        self.path(hints) != DecodePath::Unsupported
    }

    fn pixels(&self) -> Option<u64> {
        self.size.map(|(w, h)| u64::from(w) * u64::from(h))
    }
}

/// The line that is taken for granted when nobody knows it: enough for 1080p.
const LINE_UNKNOWN: f64 = 12e6;
/// A film begins with a quality that takes this part of the line, so that its
/// first segment is there soon.
const START_SHARE: f64 = 1.5;

/// The most pixels worth loading for `screen`: those of the smallest quality
/// that fills it.
pub(super) fn enough_pixels(all: &[Quality], screen: Option<(u32, u32)>) -> u64 {
    let Some((a, b)) = screen else {
        return u64::MAX;
    };
    let (long, short) = (a.max(b), a.min(b));
    // (A film in cinema format fills the long side alone.)
    let fills = |(w, h): (u32, u32)| w.max(h) >= long || w.min(h) >= short;
    let filling = all.iter().filter(|q| q.size.is_some_and(fills));
    filling
        .filter_map(Quality::pixels)
        .min()
        .unwrap_or(u64::MAX)
}

/// The qualities (which ascend by bandwidth) in the order in which they are
/// tried: the best that suits the device and the line, then the smaller ones,
/// then the others.
pub(super) fn order(all: &[Quality], hints: &StreamHints) -> Vec<usize> {
    let class = |i: usize| (!all[i].is_playable(), all[i].path(hints));
    let mut classes: Vec<_> = (0..all.len()).map(class).collect();
    classes.sort_unstable();
    classes.dedup();
    let line = hints.line_bps.filter(|l| *l > 0.0).unwrap_or(LINE_UNKNOWN);
    let mut order = Vec::with_capacity(all.len());
    for c in classes {
        let ours: Vec<usize> = (0..all.len()).filter(|&i| class(i) == c).collect();
        let kinds: Vec<Quality> = ours.iter().map(|&i| all[i].clone()).collect();
        let enough = enough_pixels(&kinds, hints.screen);
        let fits = |i: &&usize| {
            let q = &all[**i];
            let carried = match hints.quality {
                Some(played) => q.bandwidth <= played,
                None => q.bandwidth as f64 * START_SHARE <= line,
            };
            carried && q.pixels().is_none_or(|p| p <= enough)
        };
        // (Of equal ones the first listed.)
        let best = ours
            .iter()
            .filter(fits)
            .max_by_key(|&&i| (all[i].bandwidth, Reverse(i)));
        let first = best.or(ours.first()).copied();
        let below = ours.iter().rev().filter(|&&i| Some(i) < first);
        let above = ours.iter().filter(|&&i| Some(i) > first);
        order.extend(first.iter().chain(below).chain(above));
    }
    order
}

/// Weight of the newest sample in the average throughput.
const EMA_ALPHA: f64 = 0.3;
/// Step down while the throughput is below this multiple of the bandwidth.
const DOWN_FACTOR: f64 = 1.15;
/// Step up only to a quality whose bandwidth times this is below it...
const UP_FACTOR: f64 = 1.6;
/// ...for this many segments in a row.
const UP_STREAK: u32 = 2;
/// A download is watched for this long before it is given up for a smaller
/// one, and only when it would come later than needed by this much.
const WATCH_SECS: f64 = 1.0;
const LATE_SECS: f64 = 1.0;

/// A quality as [`Abr::decide`] sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Choice {
    pub bandwidth: u64,
    /// The running decoder takes it (and it is not known to fail).
    pub compatible: bool,
}

/// The estimate of the line, and when to change.
#[derive(Debug, Default)]
pub(super) struct Abr {
    /// Moving average of the segments' throughput, and the last one, in bits
    /// a second.
    ema_bps: Option<f64>,
    last_bps: Option<f64>,
    /// Decisions in a row that saw room for more.
    up_streak: u32,
    /// Tests: a fixed throughput instead of the measured one.
    #[cfg(test)]
    pub pinned_bps: Option<f64>,
}

impl Abr {
    /// Adds one download (`bytes` in `secs`) to the average.
    pub fn record(&mut self, bytes: usize, secs: f64) {
        let sample = bytes as f64 * 8.0 / secs.max(1e-3);
        self.last_bps = Some(sample);
        self.ema_bps = Some(match self.ema_bps {
            Some(e) => EMA_ALPHA * sample + (1.0 - EMA_ALPHA) * e,
            None => sample,
        });
    }

    /// A download that was given up tells what the line is now.
    pub fn fell_to(&mut self, bps: f64) {
        self.last_bps = Some(bps);
        self.ema_bps = Some(self.ema_bps.map_or(bps, |e| e.min(bps)));
    }

    /// `slow`: the last download could not keep up. The average still tells
    /// of better days then.
    fn throughput(&self, slow: bool) -> Option<f64> {
        #[cfg(test)]
        if self.pinned_bps.is_some() {
            return self.pinned_bps;
        }
        let ema = self.ema_bps?;
        Some(match self.last_bps {
            Some(last) if slow => ema.min(last),
            _ => ema,
        })
    }

    /// The quality to change to now, if any. `choices` ascend by bandwidth;
    /// `slow` tells of a download that needed retries or took longer than it
    /// plays.
    pub fn decide(&mut self, choices: &[Choice], current: usize, slow: bool) -> Option<usize> {
        let line = self.throughput(slow)?;
        let cur = choices.get(current)?.bandwidth;
        let bw = |i: usize| choices[i].bandwidth;
        if slow || line < DOWN_FACTOR * cur as f64 {
            self.up_streak = 0;
            let lower: Vec<usize> = (0..choices.len())
                .filter(|&i| choices[i].compatible && bw(i) < cur)
                .collect();
            // The best of the smaller ones the line carries, else the smallest.
            let fit = lower
                .iter()
                .copied()
                .filter(|&i| DOWN_FACTOR * bw(i) as f64 <= line)
                .max_by_key(|&i| bw(i));
            return fit.or_else(|| lower.iter().copied().min_by_key(|&i| bw(i)));
        }
        let up = (0..choices.len())
            .filter(|&i| choices[i].compatible && bw(i) > cur && line > UP_FACTOR * bw(i) as f64)
            .max_by_key(|&i| bw(i));
        match up {
            Some(i) => {
                self.up_streak += 1;
                if self.up_streak >= UP_STREAK {
                    self.up_streak = 0;
                    Some(i)
                } else {
                    None
                }
            }
            None => {
                self.up_streak = 0;
                None
            }
        }
    }
}

/// The line in bits a second, when the download `p` cannot be here in
/// `needed_in` seconds and the same `plays` seconds of film in the quality of
/// `lower` bits a second would come sooner.
pub(super) fn comes_too_late(
    p: &Progress,
    needed_in: f64,
    plays: f64,
    lower: Option<u64>,
) -> Option<f64> {
    let (total, lower) = p.total.zip(lower)?;
    if p.secs < WATCH_SECS {
        return None;
    }
    let bps = p.got as f64 * 8.0 / p.secs;
    let line = bps.max(1000.0);
    let rest = total.saturating_sub(p.got) as f64 * 8.0 / line;
    let instead = lower as f64 * plays / line;
    (rest > needed_in + LATE_SECS && instead < rest * 0.8).then_some(bps)
}

#[cfg(test)]
mod tests {
    use super::super::loader::Id;
    use super::*;
    use crate::decoders::{CodecDecode, MaxPicture};

    fn choice(bandwidth: u64, compatible: bool) -> Choice {
        Choice {
            bandwidth,
            compatible,
        }
    }

    fn quality(mbit: f64, codecs: &str, size: (u32, u32)) -> Quality {
        let video = video_codec(codecs);
        Quality {
            bandwidth: (mbit * 1e6) as u64,
            size: Some(size),
            declared: !codecs.is_empty(),
            ten_bit: video.as_ref().is_some_and(|v| v.1),
            video: video.map(|v| v.0),
            dolby_vision: None,
        }
    }

    const UHD: (u32, u32) = (3840, 2160);
    const FHD: (u32, u32) = (1920, 1080);
    const HD: (u32, u32) = (1280, 720);

    #[test]
    fn codecs_and_their_bits() {
        let of = |c: &str| video_codec(c);
        assert_eq!(of("mp4a.40.2,avc1.64001f"), Some((VideoCodec::H264, false)));
        assert_eq!(of("avc1.6e0028"), Some((VideoCodec::H264, true)));
        assert_eq!(of("hvc1.1.6.L120.90"), Some((VideoCodec::Hevc, false)));
        assert_eq!(of("hev1.2.4.L153.b0"), Some((VideoCodec::Hevc, true)));
        assert_eq!(of("av01.0.08M.08"), Some((VideoCodec::Av1, false)));
        assert_eq!(of("av01.0.13M.10.0.110"), Some((VideoCodec::Av1, true)));
        assert_eq!(of("vp09.00.40.08"), Some((VideoCodec::Vp9, false)));
        assert_eq!(of("vp09.02.50.10"), Some((VideoCodec::Vp9, true)));
        assert_eq!(of("dvh1.05.06"), Some((VideoCodec::Hevc, true)));
        assert_eq!(of("mp4a.40.2"), None);
    }

    /// The best of a list by its bandwidth is no use to a device that does
    /// not decode it.
    #[test]
    fn the_device_the_line_and_the_screen_choose() {
        let all = [
            quality(2.5, "avc1.64001f", HD),
            quality(6.0, "avc1.640028", FHD),
            quality(9.0, "hvc1.1.6.L123.90", FHD),
            quality(20.0, "hvc1.2.4.L153.b0", UHD),
        ];
        let mut hints = StreamHints {
            line_bps: Some(100e6),
            ..StreamHints::default()
        };
        assert_eq!(order(&all, &hints), [3, 2, 1, 0]);
        let mut caps = DecodeCaps::ALL_HARDWARE;
        caps.hevc = CodecDecode::default();
        hints.decodes = Some(caps);
        assert_eq!(order(&all, &hints), [1, 0, 3, 2], "the others come last");
        // In software only when nothing else is there.
        caps.hevc.software = Some(MaxPicture::ANY);
        hints.decodes = Some(caps);
        assert_eq!(order(&all, &hints), [1, 0, 2, 3]);
        hints.decodes = None;
        // More than the screen shows is not worth loading.
        hints.screen = Some((1080, 2340));
        assert_eq!(order(&all, &hints), [2, 1, 0, 3], "a phone held upright");
        hints.screen = Some(FHD);
        assert_eq!(order(&all, &hints), [2, 1, 0, 3]);
        // Of the line two thirds, so that the first segment is there soon.
        hints.line_bps = Some(9.5e6);
        assert_eq!(order(&all, &hints), [1, 0, 2, 3]);
        hints.line_bps = Some(1e6);
        assert_eq!(order(&all, &hints)[0], 0, "the smallest, then");
        hints.line_bps = None;
        assert_eq!(order(&all, &hints)[0], 1, "nobody knows the line");
        // Opened again it goes on as it played.
        hints.quality = Some(2_500_000);
        assert_eq!(order(&all, &hints)[0], 0);
        // Without any codec or size said, by the line alone.
        let bare: Vec<Quality> = [1.0, 5.0, 25.0]
            .map(|m| Quality {
                bandwidth: (m * 1e6) as u64,
                ..Quality::default()
            })
            .into();
        assert_eq!(order(&bare, &StreamHints::default()), [1, 0, 2]);
    }

    #[test]
    fn steps_down_on_a_slow_line() {
        let ladder = [
            choice(300_000, true),
            choice(900_000, true),
            choice(2_000_000, true),
            choice(5_000_000, true),
        ];
        let mut abr = Abr::default();
        assert_eq!(abr.decide(&ladder, 2, false), None, "no estimate yet");
        abr.record(150_000, 1.0); // 1.2 Mbit/s
        assert_eq!(abr.ema_bps, Some(1_200_000.0));
        // 1.2 Mbit/s < 1.15 x 2 Mbit/s: the best rung it sustains (900k x 1.15).
        assert_eq!(abr.decide(&ladder, 2, false), Some(1));
        // Enough for the current rung: stay.
        assert_eq!(abr.decide(&ladder, 1, false), None);
        // Nothing lower fits: the lowest.
        abr.pinned_bps = Some(100_000.0);
        assert_eq!(abr.decide(&ladder, 3, false), Some(0));
        assert_eq!(abr.decide(&ladder, 0, false), None, "already lowest");
        // A retried / slower-than-real-time download steps down despite the average.
        abr.pinned_bps = Some(10_000_000.0);
        assert_eq!(abr.decide(&ladder, 2, true), Some(1));
        // The average moves 30% toward each sample.
        let mut abr = Abr::default();
        abr.record(125_000, 1.0);
        abr.record(250_000, 1.0);
        assert!((abr.ema_bps.unwrap() - 1_300_000.0).abs() < 1e-6);
        abr.record(1, 0.0);
        assert!(abr.ema_bps.unwrap().is_finite());
    }

    /// The line falls from 50 to 2 Mbit/s: the average says 35 still.
    #[test]
    fn a_line_that_fell_is_taken_as_it_is_now() {
        let ladder = [1.0, 2.5, 5.0, 8.0].map(|m| choice((m * 1e6) as u64, true));
        let mut abr = Abr {
            ema_bps: Some(50e6),
            ..Abr::default()
        };
        abr.record(10_000_000, 40.0);
        assert!(abr.ema_bps.unwrap() > 30e6);
        assert_eq!(
            abr.decide(&ladder, 3, true),
            Some(0),
            "2 Mbit/s carry 1 x 1.15"
        );
        let mut abr = Abr {
            ema_bps: Some(50e6),
            ..Abr::default()
        };
        abr.fell_to(3e6);
        assert_eq!(abr.decide(&ladder, 3, true), Some(1));
    }

    #[test]
    fn a_download_that_cannot_be_here_in_time_is_given_up() {
        let id = Id {
            variant: 3,
            number: 7,
        };
        // 10 MB at 250 kB/s: 39 s to go after the first.
        let p = Progress {
            id,
            got: 250_000,
            total: Some(10_000_000),
            secs: 1.0,
        };
        assert_eq!(comes_too_late(&p, 5.0, 10.0, Some(1_000_000)), Some(2e6));
        // With enough loaded before it, it may take that long.
        assert_eq!(comes_too_late(&p, 45.0, 10.0, Some(1_000_000)), None);
        // Nothing smaller, not known how large, or only just begun.
        assert_eq!(comes_too_late(&p, 5.0, 10.0, None), None);
        assert_eq!(
            comes_too_late(&Progress { total: None, ..p }, 5.0, 10.0, Some(1)),
            None
        );
        assert_eq!(
            comes_too_late(&Progress { secs: 0.4, ..p }, 5.0, 10.0, Some(1)),
            None
        );
        // Nearly here, it is there before anything else.
        let nearly = Progress {
            got: 9_700_000,
            secs: 38.8,
            ..p
        };
        assert_eq!(comes_too_late(&nearly, 0.0, 10.0, Some(1_000_000)), None);
        // Nothing comes at all.
        let dead = Progress {
            got: 0,
            secs: 3.0,
            ..p
        };
        assert_eq!(comes_too_late(&dead, 0.0, 10.0, Some(1_000_000)), Some(0.0));
    }

    #[test]
    fn steps_up_after_a_while() {
        let ladder = [
            choice(300_000, true),
            choice(900_000, true),
            choice(2_000_000, true),
        ];
        let mut abr = Abr {
            pinned_bps: Some(3_300_000.0),
            ..Abr::default()
        };
        // Room for 1.6 x 2 Mbit/s: two segments in a row before switching.
        assert_eq!(abr.decide(&ladder, 0, false), None);
        assert_eq!(abr.decide(&ladder, 0, false), Some(2));
        // One without room resets the streak.
        assert_eq!(abr.decide(&ladder, 0, false), None);
        abr.pinned_bps = Some(1_100_000.0); // stays on 300k, no room for 1.6 x 900k
        assert_eq!(abr.decide(&ladder, 0, false), None);
        abr.pinned_bps = Some(3_300_000.0);
        assert_eq!(abr.decide(&ladder, 0, false), None, "streak restarted");
        assert_eq!(abr.decide(&ladder, 0, false), Some(2));
        // Between 1.15x and 1.6x: neither up nor down.
        abr.pinned_bps = Some(1_200_000.0);
        for _ in 0..4 {
            assert_eq!(abr.decide(&ladder, 1, false), None);
        }
        // A step down resets the streak too.
        abr.pinned_bps = Some(5_000_000.0);
        assert_eq!(abr.decide(&ladder, 1, false), None);
        abr.pinned_bps = Some(500_000.0);
        assert_eq!(abr.decide(&ladder, 1, false), Some(0));
        abr.pinned_bps = Some(5_000_000.0);
        assert_eq!(abr.decide(&ladder, 1, false), None);
        assert_eq!(abr.decide(&ladder, 1, false), Some(2));
    }

    #[test]
    fn never_crosses_video_codecs() {
        // 900k and 5M are another codec (e.g. HEVC under an H.264 decoder).
        let ladder = [
            choice(300_000, true),
            choice(900_000, false),
            choice(2_000_000, true),
            choice(5_000_000, false),
        ];
        let mut abr = Abr {
            pinned_bps: Some(1_100_000.0),
            ..Abr::default()
        };
        // 900k would fit, but only the compatible 300k is a candidate.
        assert_eq!(abr.decide(&ladder, 2, false), Some(0));
        abr.pinned_bps = Some(50_000_000.0);
        assert_eq!(abr.decide(&ladder, 0, false), None);
        assert_eq!(abr.decide(&ladder, 0, false), Some(2), "not the 5M rung");
        assert_eq!(abr.decide(&ladder, 2, false), None);
        assert_eq!(
            abr.decide(&ladder, 2, false),
            None,
            "nothing compatible above"
        );
        let only = [choice(300_000, false), choice(900_000, true)];
        abr.pinned_bps = Some(1.0);
        assert_eq!(abr.decide(&only, 1, false), None);
    }
}
