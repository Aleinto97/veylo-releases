//! How fast the line is: what came while nothing but the line held the loading up.
//!
//! Once enough of a film is loaded ahead its stream waits for room, and the system goes on taking
//! in what the server sends. That comes at once afterwards, as fast as memory: counted, it would
//! make any line look a hundred times as fast as it is.

use std::time::{Duration, Instant};

/// The system takes in no more than this while the stream waits.
const TAKEN_IN: u64 = 8 << 20;
/// A connection gets up to speed with its first bytes.
const FIRST: u64 = 512 << 10;
/// The line is told every so often, or sooner by so many bytes.
const EVERY: Duration = Duration::from_secs(2);
const SOONER: Duration = Duration::from_millis(400);
const MANY: u64 = 16 << 20;

#[derive(Debug)]
pub(super) struct LineMeter {
    /// Bytes still to come that say nothing.
    skip: u64,
    /// When it began to count, and what had been loaded by then.
    since: Option<(Instant, u64)>,
}

impl LineMeter {
    /// For a stream that opens its connection now.
    pub fn new() -> Self {
        Self {
            skip: FIRST,
            since: None,
        }
    }
    /// The stream had to wait for room.
    pub fn rested(&mut self) {
        (self.skip, self.since) = (TAKEN_IN, None);
    }
    /// The stream got `bytes` more; `loaded`: what all connections together have by now. Returns
    /// the bytes a second the line brings, whenever that is known anew.
    pub fn came(&mut self, now: Instant, bytes: u64, loaded: u64) -> Option<u64> {
        if self.skip > 0 {
            self.skip = self.skip.saturating_sub(bytes);
            self.since = (self.skip == 0).then_some((now, loaded));
            return None;
        }
        let (began, before) = *self.since.get_or_insert((now, loaded));
        let (time, bytes) = (now - began, loaded.saturating_sub(before));
        if time < SOONER || time < EVERY && bytes < MANY {
            return None;
        }
        self.since = Some((now, loaded));
        Some((bytes as f64 / time.as_secs_f64()) as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: u64 = 256 << 10;

    #[test]
    fn a_line_is_what_comes_while_the_stream_does_not_wait() {
        let start = Instant::now();
        let at = |secs: f64| start + Duration::from_secs_f64(secs);
        let mut meter = LineMeter::new();
        // 2 MiB a second: eight blocks.
        let (mut now, mut loaded, mut told) = (0., 0, Vec::new());
        for _ in 0..80 {
            now += 0.125;
            loaded += BLOCK;
            told.extend(meter.came(at(now), BLOCK, loaded));
        }
        assert!(told.len() >= 4, "{told:?}");
        assert!(told.iter().all(|t| t.abs_diff(2 << 20) < 1000), "{told:?}");
        // Now it waits for room before every block, which is there at once: nothing is told.
        for _ in 0..200 {
            now += 1.;
            loaded += BLOCK;
            meter.rested();
            assert_eq!(meter.came(at(now + 0.0001), BLOCK, loaded), None);
        }
        // The film was sought: what the system had comes first and does not count.
        let mut told = Vec::new();
        for i in 0..72 {
            now += if i < 24 { 0.0001 } else { 0.125 };
            loaded += BLOCK;
            told.extend(meter.came(at(now), BLOCK, loaded));
        }
        assert!(!told.is_empty(), "{told:?}");
        assert!(told.iter().all(|t| *t < 5 << 20), "{told:?}");
    }
    #[test]
    fn a_fast_line_is_known_before_everything_is_loaded() {
        let start = Instant::now();
        let mut meter = LineMeter::new();
        // 100 MiB a second, 48 MiB of them.
        let told: Vec<u64> = (1..=192u32)
            .filter_map(|i| {
                let now = start + Duration::from_micros(2500) * i;
                meter.came(now, BLOCK, u64::from(i) * BLOCK)
            })
            .collect();
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].abs_diff(100 << 20) < 100_000, "{told:?}");
    }
}
