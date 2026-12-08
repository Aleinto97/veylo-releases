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
    use super::host_clock_ns;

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
