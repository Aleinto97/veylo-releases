//! Where the stream's times sit on the pipeline's own clock, and the order
//! pictures come out in. No FFI.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

/// Media seconds to the pipeline's nanoseconds. At normal speed the two are
/// the same time; at another speed the pipeline still runs at its own pace
/// and the stream is laid out on it closer together or further apart.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Timeline {
    /// The media time and the pipeline time (seconds) that match.
    base: f64,
    speed: f64,
}

impl Timeline {
    /// A timeline starting (after a load, a seek or a change of speed) at `base`.
    pub fn new(base: f64, speed: f64) -> Self {
        Self {
            base: if base.is_finite() { base.max(0.0) } else { 0.0 },
            speed: if speed.is_finite() && speed > 0.0 {
                speed
            } else {
                1.0
            },
        }
    }

    pub fn start_ns(&self) -> i64 {
        (self.base * 1e9) as i64
    }

    pub fn speed(&self) -> f64 {
        self.speed
    }

    pub fn pipe_secs(&self, media: f64) -> f64 {
        self.base + (media - self.base) / self.speed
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
        let t = Timeline::new(61.5, 1.0);
        assert_eq!(t.start_ns(), 61_500_000_000);
        assert_eq!(t.pipe_secs(70.0), 70.0);
        // Twice as fast: ten seconds of film take five.
        let t = Timeline::new(100.0, 2.0);
        assert_eq!(t.pipe_secs(110.0), 105.0);
        assert_eq!(t.pipe_secs(100.0), 100.0);
        // Nonsense never reaches the pipeline.
        assert_eq!(Timeline::new(f64::NAN, 0.0), Timeline::new(0.0, 1.0));
        assert_eq!(Timeline::new(-3.0, 1.0).start_ns(), 0);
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
