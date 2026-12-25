//! Where the stream's times sit on the pipeline's own clock, and the order
//! pictures come out in. No FFI.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Media seconds to the pipeline's own. The pipeline counts from 0 whenever it
/// starts (after a load, a seek, a change of speed): its clock does, and it
/// would wait for what lies further on. At another speed it still runs at its
/// own pace and the stream is laid out on it closer together or further apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timeline {
    /// The media time to show first.
    base: f64,
    speed: f64,
    /// The media time of the first picture, a keyframe at or before `base`:
    /// 0 of the pipeline.
    first: f64,
}

impl Timeline {
    /// A timeline starting (after a load, a seek or a change of speed) at
    /// `base`, its first picture being at `first`.
    pub fn new(base: f64, speed: f64, first: f64) -> Self {
        let base = if base.is_finite() { base.max(0.0) } else { 0.0 };
        Self {
            base,
            first: if first.is_finite() {
                first.clamp(0.0, base)
            } else {
                base
            },
            speed: if speed.is_finite() && speed > 0.0 {
                speed
            } else {
                1.0
            },
        }
    }

    /// Where the pipeline's clock starts: at the place it was given, its
    /// decoder having rushed there from the keyframe.
    pub fn start(&self) -> f64 {
        (self.base - self.first) / self.speed
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn pipe_secs(&self, media: f64) -> f64 {
        (media - self.first) / self.speed
    }

    pub fn pipe_ns(&self, media: f64) -> i64 {
        (self.pipe_secs(media) * 1e9).round() as i64
    }

    /// The other way round: the media time shown at `pipe` seconds.
    pub fn media_secs(&self, pipe: f64) -> f64 {
        self.first + pipe * self.speed
    }
}

/// `ns` in the middle of its tick of 90 kHz. The television looks a picture's
/// Dolby Vision metadata up by that tick, which it works out in two places,
/// and takes no other: a time on the edge of one (every whole millisecond is)
/// comes out a tick apart, and the picture gets the metadata of another.
pub fn mid_tick(ns: i64) -> i64 {
    let tick = ns.max(0) * 9 / 100_000;
    (tick * 100_000 + 50_000) / 9
}

/// How far a run of sound may sit from its place before it is moved there
/// instead of following on from the one before it.
const JUMP_SECS: f64 = 0.04;

/// Where the next run of sound goes: right after the last one, unless its
/// own time is somewhere else (a gap, a seek).
pub fn audio_place(next: Option<f64>, own: f64) -> f64 {
    match next {
        Some(next) if (own - next).abs() <= JUMP_SECS || !own.is_finite() => next,
        Some(next) if own < next => next,
        _ => own,
    }
}

/// How many frames of a run of sound that belongs at `own` are over by the
/// time it is put at `place` (none within the slack of [`audio_place`]).
pub fn overlap(place: f64, own: f64, rate: f64) -> usize {
    let late = place - own;
    if late > JUMP_SECS {
        (late * rate).round() as usize
    } else {
        0
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Pts(f64);
impl Eq for Pts {}
impl PartialOrd for Pts {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Pts {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

/// Times of the pictures handed to the pipeline in decode order, given back
/// in display order.
#[derive(Debug, Default)]
pub struct Reorder {
    held: BinaryHeap<Reverse<Pts>>,
    last: Option<f64>,
}

/// Pictures held back for ones that show before them: what the deepest
/// B-pyramids in use need.
const DEPTH: usize = 4;

impl Reorder {
    /// The next picture in decode order; returns the one now certain to be next on screen.
    pub fn push(&mut self, pts: f64) -> Option<f64> {
        self.held.push(Reverse(Pts(pts)));
        if self.held.len() > DEPTH {
            self.pop()
        } else {
            None
        }
    }

    /// The first pictures need no holding back at the end of the stream.
    pub fn pop(&mut self) -> Option<f64> {
        while let Some(Reverse(Pts(pts))) = self.held.pop() {
            // A deeper reorder than expected: that picture is out of turn for
            // the engine (the television still shows it).
            if self.last.is_none_or(|last| pts > last) {
                self.last = Some(pts);
                return Some(pts);
            }
        }
        None
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    pub fn clear(&mut self) {
        self.held.clear();
        self.last = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_timeline_is_media_time_at_normal_speed() {
        let t = Timeline::new(61.5, 1.0, 61.5);
        assert_eq!(t.pipe_ns(61.5), 0);
        assert_eq!(t.pipe_secs(70.0), 8.5);
        // Twice as fast: ten seconds of film take five.
        let t = Timeline::new(100.0, 2.0, 100.0);
        assert_eq!(t.pipe_secs(110.0), 5.0);
        // Nonsense never reaches the pipeline.
        assert_eq!(
            Timeline::new(f64::NAN, 0.0, f64::NAN),
            Timeline::new(0.0, 1.0, 0.0)
        );
        assert_eq!(Timeline::new(-3.0, 1.0, 9.0).pipe_ns(0.0), 0);
    }

    #[test]
    fn a_time_is_found_again() {
        let t = Timeline::new(100.0, 2.0, 98.0);
        assert_eq!(t.media_secs(t.pipe_secs(110.0)), 110.0);
        // Not a nanosecond less for want of a bit.
        for ms in 0..5000_i64 {
            let t = Timeline::new(363.78, 1.0, 363.78);
            assert_eq!(t.pipe_ns(363.78 + ms as f64 / 1e3), ms * 1_000_000);
        }
    }

    #[test]
    fn metadata_finds_its_picture_however_the_tick_is_worked_out() {
        let tick = |ns: i64| ns * 9 / 100_000;
        for ms in (0..400_000_i64).step_by(7) {
            let ns = mid_tick(ms * 1_000_000);
            assert!((ns - ms * 1_000_000).abs() <= 11_112, "the same moment");
            assert_eq!(tick(ns), ms * 90);
            assert_eq!((tick(ns - 5000), tick(ns + 5000)), (ms * 90, ms * 90));
            assert_eq!(mid_tick(ns), ns);
        }
        assert_eq!(mid_tick(-5), mid_tick(0));
    }

    #[test]
    fn a_place_sought_is_where_the_clock_starts() {
        // Sought 20 s, the keyframe is at 15 s: the pipeline rushes from there.
        let t = Timeline::new(20.0, 2.0, 15.0);
        assert_eq!((t.pipe_secs(15.0), t.pipe_secs(20.0)), (0.0, 2.5));
        assert_eq!((t.start(), t.pipe_secs(21.0)), (2.5, 3.0));
    }

    #[test]
    fn sound_whose_time_is_over_is_cut_off() {
        // In its place, or a little late: all of it.
        assert_eq!(overlap(5.0, 5.0, 48_000.0), 0);
        assert_eq!(overlap(5.03, 5.0, 48_000.0), 0);
        // Half a second of silence went instead of it.
        assert_eq!(overlap(5.5, 5.0, 48_000.0), 24_000);
        assert_eq!(overlap(5.5, 6.0, 48_000.0), 0, "a gap");
        assert_eq!(overlap(5.5, f64::NAN, 48_000.0), 0);
    }

    #[test]
    fn sound_follows_on_until_its_time_is_elsewhere() {
        assert_eq!(audio_place(None, 5.0), 5.0);
        assert_eq!(audio_place(Some(5.0), 5.01), 5.0);
        assert_eq!(audio_place(Some(5.0), 4.99), 5.0);
        assert_eq!(audio_place(Some(5.0), 6.0), 6.0, "a gap");
        assert_eq!(audio_place(Some(5.0), 3.0), 5.0, "never over what plays");
        assert_eq!(audio_place(Some(5.0), f64::NAN), 5.0);
    }

    #[test]
    fn pictures_come_out_in_display_order() {
        // I P B b b ... in decode order.
        let decode = [
            0.0, 8.0, 4.0, 2.0, 1.0, 3.0, 6.0, 5.0, 7.0, 16.0, 12.0, 10.0, 9.0,
        ];
        let mut r = Reorder::default();
        let mut out: Vec<f64> = decode.iter().filter_map(|&p| r.push(p)).collect();
        while let Some(p) = r.pop() {
            out.push(p);
        }
        let mut sorted = decode.to_vec();
        sorted.sort_by(f64::total_cmp);
        assert_eq!(out, sorted);
        assert!(r.is_empty());
        r.clear();
        assert_eq!(r.push(0.5), None, "a seek back starts over");
        assert_eq!(r.pop(), Some(0.5));
    }

    #[test]
    fn a_picture_out_of_turn_is_left_out() {
        let mut r = Reorder::default();
        for p in [1.0, 2.0, 3.0, 4.0, 5.0] {
            r.push(p);
        }
        assert_eq!(r.push(0.5), Some(2.0), "0.5 came after 1.0 was shown");
    }
}
