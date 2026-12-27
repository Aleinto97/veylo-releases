//! Host monotonic clock shared with the platform presenters (Wayland
//! `presentation-time`, `CVDisplayLink`, DXGI frame statistics,
//! `Choreographer`), so presentation timestamps and the player's own
//! timing compare directly.

/// Nanoseconds on the host's monotonic clock: `CLOCK_MONOTONIC` on Linux,
/// Android and macOS, `QueryPerformanceCounter` on Windows. Never goes
/// backwards; its zero point is unspecified (boot, typically).
pub fn host_clock_ns() -> i64 {
    imp::now_ns()
}

/// Now, on a clock that stands still while the computer sleeps, as [`std::time::Instant`] does on
/// Linux, Android and macOS. On Windows that counts the sleep: a film left playing when the lid was
/// closed would leap on by an hour.
pub fn awake_now() -> std::time::Instant {
    #[cfg(windows)]
    {
        imp::awake_now()
    }
    #[cfg(not(windows))]
    {
        std::time::Instant::now()
    }
}

/// A clock without the sleep, from one with it (`now`) and one that ticks only while awake
/// (`ticks`, 100 ns each, coarsely).
#[cfg(any(windows, test))]
#[derive(Clone, Copy)]
struct Awake {
    then: std::time::Instant,
    ticks: u64,
    slept: std::time::Duration,
}
#[cfg(any(windows, test))]
impl Awake {
    fn at(&mut self, now: std::time::Instant, ticks: u64) -> std::time::Instant {
        use std::time::Duration;
        let all = now.saturating_duration_since(self.then);
        let awake = Duration::from_nanos(ticks.saturating_sub(self.ticks).saturating_mul(100));
        // Between two looks they differ by a tick of 16 ms at most, unless there was a sleep.
        if all > awake + Duration::from_secs(1) {
            self.slept += all - awake;
        }
        (self.then, self.ticks) = (now, ticks);
        now.checked_sub(self.slept).unwrap_or(now)
    }
}

#[cfg(unix)]
mod imp {
    pub(super) fn now_ns() -> i64 {
        let mut ts = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: `ts` is a valid, writable timespec; CLOCK_MONOTONIC is
        // always available on the supported unix targets.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        // `tv_sec` / `tv_nsec` are 32-bit on 32-bit Android (armv7).
        #[allow(clippy::unnecessary_cast, clippy::useless_conversion)]
        let (sec, nsec) = (i64::from(ts.tv_sec), i64::from(ts.tv_nsec));
        sec * 1_000_000_000 + nsec
    }
}

#[cfg(windows)]
mod imp {
    use std::sync::OnceLock;
    use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};

    fn frequency() -> i64 {
        static FREQ: OnceLock<i64> = OnceLock::new();
        *FREQ.get_or_init(|| {
            let mut freq = 0i64;
            // SAFETY: `freq` is a valid out pointer. Never fails on XP+.
            let _ = unsafe { QueryPerformanceFrequency(&mut freq) };
            freq.max(1)
        })
    }

    pub(super) fn now_ns() -> i64 {
        let mut ticks = 0i64;
        // SAFETY: `ticks` is a valid out pointer. Never fails on XP+.
        let _ = unsafe { QueryPerformanceCounter(&mut ticks) };
        // i128: ticks * 1e9 overflows i64 after ~15 minutes at 10 MHz.
        (i128::from(ticks) * 1_000_000_000 / i128::from(frequency())) as i64
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn QueryUnbiasedInterruptTime(ticks: *mut u64) -> i32;
    }

    pub(super) fn awake_now() -> std::time::Instant {
        static LAST: std::sync::Mutex<Option<super::Awake>> = std::sync::Mutex::new(None);
        let mut ticks = 0u64;
        // SAFETY: `ticks` is a valid out pointer.
        let known = unsafe { QueryUnbiasedInterruptTime(&mut ticks) } != 0;
        let now = std::time::Instant::now();
        if !known {
            return now;
        }
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        last.get_or_insert(super::Awake {
            then: now,
            ticks,
            slept: std::time::Duration::ZERO,
        })
        .at(now, ticks)
    }
}

#[cfg(not(any(unix, windows)))]
mod imp {
    pub(super) fn now_ns() -> i64 {
        use std::sync::OnceLock;
        use std::time::Instant;
        static START: OnceLock<Instant> = OnceLock::new();
        let start = *START.get_or_init(Instant::now);
        i64::try_from(start.elapsed().as_nanos()).unwrap_or(i64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::{host_clock_ns, Awake};
    use std::time::{Duration, Instant};

    /// Regression: on Windows a film left playing leapt on by as long as the computer slept.
    #[test]
    fn a_sleep_is_no_time_for_the_film() {
        const TICKS: u64 = 10_000_000;
        let start = Instant::now();
        let secs = Duration::from_secs_f64;
        let mut awake = Awake {
            then: start,
            ticks: 0,
            slept: Duration::ZERO,
        };
        let mut look = |now: f64, awake_for: f64| {
            let at = awake.at(start + secs(now), (awake_for * TICKS as f64) as u64);
            at.duration_since(start).as_secs_f64()
        };
        // The second clock is coarse.
        for (now, awake_for) in [(0.01, 0.0), (0.02, 0.016), (10.0, 9.99)] {
            assert_eq!(look(now, awake_for), now);
        }
        // An hour with the lid closed, and on.
        assert!((look(3610.5, 10.5) - 10.5).abs() < 0.02);
        assert!((look(3611.5, 11.5) - 11.5).abs() < 0.02);
        // And once more.
        assert!((look(7300.0, 12.0) - 12.0).abs() < 0.02);
    }

    #[test]
    fn host_clock_is_positive_and_monotonic() {
        let first = host_clock_ns();
        assert!(first > 0, "host clock {first} ns");
        let mut last = first;
        for _ in 0..1000 {
            let now = host_clock_ns();
            assert!(now >= last, "clock went back: {now} < {last}");
            last = now;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
        let later = host_clock_ns();
        assert!(
            later - first >= 4_000_000,
            "5 ms sleep advanced the clock by only {} ns",
            later - first
        );
    }
}
