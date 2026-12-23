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
    /// A loaded pipeline starts at the place it was given, its decoder having
    /// rushed there; one that was flushed shows everything it gets.
    flushed: bool,
}

/// The pictures from a keyframe up to the place sought, which the decoder
/// needs and nobody should wait for, take this long at most (seconds).
const LEAD_IN_SECS: f64 = 0.1;

impl Timeline {
    /// A timeline starting (after a load, a seek or a change of speed) at
    /// `base`, its first picture being at `first`.
    pub fn new(base: f64, speed: f64, first: f64, flushed: bool) -> Self {
        let base = if base.is_finite() { base.max(0.0) } else { 0.0 };
        Self {
            base,
            flushed,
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

    /// The pipeline's time of the pictures before `base`.
    fn lead_in(&self) -> f64 {
        let own = (self.base - self.first) / self.speed;
        if self.flushed {
            own.min(LEAD_IN_SECS)
        } else {
            own
        }
    }

    /// Where the pipeline's clock starts.
    pub fn start(&self) -> f64 {
        if self.flushed {
            0.0
        } else {
            self.lead_in()
        }
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn pipe_secs(&self, media: f64) -> f64 {
        let before = self.base - self.first;
        let lead_in = self.lead_in();
        if media < self.base && before > 0.0 {
            // Hurried through, in their order.
            return (media - self.first) / before * lead_in;
        }
        lead_in + (media - self.base) / self.speed
    }

    /// Where sound that belongs at `media` goes: always at its own pace, so
    /// what lies before a flushed pipeline's start comes out negative.
    pub fn sound_secs(&self, media: f64) -> f64 {
        self.lead_in() + (media - self.base) / self.speed
    }

    pub fn pipe_ns(&self, media: f64) -> i64 {
        (self.pipe_secs(media) * 1e9) as i64
    }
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
        let t = Timeline::new(61.5, 1.0, 61.5, true);
        assert_eq!(t.pipe_ns(61.5), 0);
        assert_eq!(t.pipe_secs(70.0), 8.5);
        // Twice as fast: ten seconds of film take five.
        let t = Timeline::new(100.0, 2.0, 100.0, true);
        assert_eq!(t.pipe_secs(110.0), 5.0);
        // Nonsense never reaches the pipeline.
        assert_eq!(
            Timeline::new(f64::NAN, 0.0, f64::NAN, true),
            Timeline::new(0.0, 1.0, 0.0, true)
        );
        assert_eq!(Timeline::new(-3.0, 1.0, 9.0, true).pipe_ns(0.0), 0);
    }

    #[test]
    fn sound_is_never_hurried() {
        let t = Timeline::new(20.0, 1.0, 15.0, true);
        assert!((t.sound_secs(20.0) - 0.1).abs() < 1e-9);
        assert!((t.sound_secs(19.9)).abs() < 1e-9);
        assert!((t.sound_secs(15.0) + 4.9).abs() < 1e-9);
        let t = Timeline::new(20.0, 1.0, 15.0, false);
        assert!((t.sound_secs(15.0)).abs() < 1e-9);
        assert_eq!(t.sound_secs(21.0), 6.0);
    }

    #[test]
    fn pictures_before_the_place_sought_are_hurried_through() {
        // Sought 20 s, the keyframe is at 15 s.
        let t = Timeline::new(20.0, 1.0, 15.0, true);
        assert_eq!(t.pipe_ns(15.0), 0);
        assert!((t.pipe_secs(17.5) - 0.05).abs() < 1e-9);
        assert_eq!(t.pipe_secs(20.0), 0.1);
        assert_eq!(t.pipe_secs(21.0), 1.1);
        assert_eq!(t.start(), 0.0);
        // Loaded for it, the pipeline starts there by itself.
        let t = Timeline::new(20.0, 2.0, 15.0, false);
        assert_eq!((t.pipe_secs(15.0), t.pipe_secs(20.0)), (0.0, 2.5));
        assert_eq!((t.start(), t.pipe_secs(21.0)), (2.5, 3.0));
        // One that is close takes its own time.
        let t = Timeline::new(20.0, 1.0, 19.95, true);
        assert!((t.pipe_secs(20.0) - 0.05).abs() < 1e-9);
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
