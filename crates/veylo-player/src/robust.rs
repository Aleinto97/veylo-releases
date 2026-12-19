//! Test-only robustness harness shared by the demuxer, subtitle and
//! bitstream tests.
//!
//! Every parser that reads untrusted bytes gets the same treatment: take a
//! small valid sample, cut it at many points, flip bits, and overwrite
//! length-like fields with huge values, then require that the parser
//! neither panics, nor stalls, nor asks the allocator for an absurd block.
//! `cargo-fuzz` targets in `fuzz/` cover the same entry points open-ended;
//! this runs in CI.
//!
//! The allocation bound comes from a counting global allocator that is
//! compiled into the test binary only. It records the largest single
//! allocation made by the current thread, so a header that claims 50
//! million samples shows up as a failure of the case that carried it.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::time::{Duration, Instant};

/// Largest single allocation one mutated case may make. The samples are a
/// few kilobytes; legitimate buffers (read windows, frames of a tiny
/// picture) stay far below this.
pub(crate) const MAX_ALLOCATION: usize = 48 << 20;
/// Longest one mutated case may run (unoptimised test build, shared host).
const MAX_CASE_TIME: Duration = Duration::from_secs(10);

thread_local! {
    static LARGEST: Cell<usize> = const { Cell::new(0) };
}

struct Counting;

fn note(size: usize) {
    // `try_with`: the allocator also runs while a thread is being torn down.
    let _ = LARGEST.try_with(|c| {
        if size > c.get() {
            c.set(size);
        }
    });
}

// SAFETY: forwards every call to the system allocator unchanged; the only
// extra work is updating a thread-local counter, which never allocates.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        note(layout.size());
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        note(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Deterministic xorshift64*, so a failing case reproduces by its label.
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
    /// A small number most of the time, a boundary value now and then.
    pub(crate) fn edge(&mut self) -> u32 {
        const EDGES: [u32; 12] = [
            0,
            1,
            15,
            16,
            63,
            64,
            255,
            65_535,
            0x7FFF_FFFF,
            0x8000_0000,
            0xFFFF_FFFE,
            u32::MAX,
        ];
        if self.below(4) == 0 {
            EDGES[self.below(EDGES.len())]
        } else {
            self.below(40) as u32
        }
    }
}

/// Damaged copies of `sample`, each with a label that says how.
pub(crate) fn mutants(sample: &[u8]) -> Vec<(String, Vec<u8>)> {
    let len = sample.len();
    let mut out: Vec<(String, Vec<u8>)> = Vec::new();

    // Truncations: every length near the start (headers), then spread out.
    let mut cuts: Vec<usize> = (0..=len.min(160)).collect();
    cuts.extend((1..=96).map(|k| len * k / 97));
    cuts.extend(len.saturating_sub(16)..len);
    cuts.sort_unstable();
    cuts.dedup();
    for cut in cuts.into_iter().filter(|&c| c < len) {
        out.push((format!("cut at {cut}"), sample[..cut].to_vec()));
    }

    // Every byte of the head forced to a boundary value: sizes, counts and
    // flags live there.
    for at in 0..len.min(192) {
        for value in [0x00u8, 0x7F, 0x80, 0xFF] {
            if sample[at] != value {
                let mut m = sample.to_vec();
                m[at] = value;
                out.push((format!("byte {at} = {value:#04x}"), m));
            }
        }
    }

    // Random bit flips anywhere.
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ len as u64);
    for i in 0..240 {
        let mut m = sample.to_vec();
        let flips = 1 + rng.below(4);
        for _ in 0..flips {
            if m.is_empty() {
                break;
            }
            let at = rng.below(m.len());
            m[at] ^= 1 << rng.below(8);
        }
        out.push((format!("bit flips #{i}"), m));
    }

    // A random aligned 16/32-bit field replaced by a huge value.
    for i in 0..160 {
        let mut m = sample.to_vec();
        if m.len() >= 4 {
            let at = rng.below(m.len() - 3);
            let value: u32 = [
                0xFFFF_FFFF,
                0x7FFF_FFFF,
                0x8000_0000,
                0x00FF_FFFF,
                0x0100_0000,
            ][rng.below(5)];
            if i % 2 == 0 {
                m[at..at + 4].copy_from_slice(&value.to_be_bytes());
            } else {
                m[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
        }
        out.push((format!("huge field #{i}"), m));
    }

    // A sweep of 32-bit windows across the whole sample: the size and
    // count fields beyond the head live somewhere in here.
    if len >= 4 {
        let stride = (len / 300).max(1);
        for at in (0..len - 3).step_by(stride) {
            for value in [[0xFF; 4], [0x7F, 0xFF, 0xFF, 0xFF], [0, 0, 0xFF, 0xFF]] {
                let mut m = sample.to_vec();
                m[at..at + 4].copy_from_slice(&value);
                out.push((format!("window {at} = {value:02x?}"), m));
            }
        }
    }

    // Garbage tail and duplicated middle: framing that restarts.
    let mut grown = sample.to_vec();
    grown.extend(std::iter::repeat_n(0xFF, 300));
    out.push(("0xFF tail".into(), grown));
    if len > 8 {
        let mut doubled = sample[..len / 2].to_vec();
        doubled.extend_from_slice(&sample[len / 4..]);
        out.push(("repeated middle".into(), doubled));
    }
    out
}

/// Runs `run` over `sample` itself and every [`mutants`] of it.
///
/// Fails, naming the case, if one panics, takes too long, or makes a
/// single allocation above [`MAX_ALLOCATION`]. The unmodified sample runs
/// first and must be accepted (`run` returns whether the parser took its
/// input), so a broken sample cannot make a test pass by failing early.
pub(crate) fn hammer(what: &str, sample: &[u8], mut run: impl FnMut(Vec<u8>) -> bool) {
    let mut cases = vec![("unmodified".to_string(), sample.to_vec())];
    cases.extend(mutants(sample));
    for (label, bytes) in cases {
        LARGEST.with(|c| c.set(0));
        let started = Instant::now();
        let outcome = catch_unwind(AssertUnwindSafe(|| run(bytes)));
        let accepted = outcome.as_ref().is_ok_and(|ok| *ok);
        let took = started.elapsed();
        let largest = LARGEST.with(Cell::get);
        if let Err(payload) = outcome {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| (*s).to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            panic!("{what}: panicked on `{label}`: {msg}");
        }
        assert!(
            accepted || label != "unmodified",
            "{what}: the unmodified sample was refused"
        );
        assert!(
            largest <= MAX_ALLOCATION,
            "{what}: `{label}` made a {largest} byte allocation"
        );
        assert!(took <= MAX_CASE_TIME, "{what}: `{label}` ran for {took:?}");
    }
}

/// Opens each damaged copy of `sample` with `open` and, when it opens,
/// drains it, seeks to a spread of times (including nonsense ones) and
/// drains again.
///
/// A container this small cannot honestly hold many packets, so an
/// endless stream of them is a loop that does not advance.
pub(crate) fn hammer_demuxer(
    what: &str,
    sample: &[u8],
    open: impl Fn(Vec<u8>) -> crate::Result<Box<dyn crate::Demuxer>>,
) {
    const MAX_PACKETS: usize = 50_000;
    fn drain(what: &str, d: &mut dyn crate::Demuxer) {
        for n in 0.. {
            assert!(n < MAX_PACKETS, "{what}: endless packets");
            match d.next_packet() {
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
    }
    hammer(what, sample, |bytes| {
        let Ok(mut d) = open(bytes) else { return false };
        let duration = d.info().duration_secs;
        drain(what, &mut *d);
        let spread = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            4.0
        };
        for t in [
            0.0,
            spread * 0.4,
            spread,
            spread * 3.0,
            -5.0,
            1e12,
            f64::NAN,
            f64::INFINITY,
        ] {
            let _ = d.seek(t);
            drain(what, &mut *d);
        }
        let _ = d.select_audio_track(u32::MAX);
        let _ = d.select_subtitle_track(Some(u32::MAX));
        drain(what, &mut *d);
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mutants_cover_cuts_flips_and_huge_fields() {
        let sample: Vec<u8> = (0..=255u8).cycle().take(600).collect();
        let m = mutants(&sample);
        assert!(m.len() > 600, "{}", m.len());
        assert!(m.iter().any(|(l, b)| l.starts_with("cut") && b.is_empty()));
        assert!(m.iter().any(|(l, _)| l.starts_with("huge")));
        assert_eq!(m, mutants(&sample), "deterministic");
    }

    #[test]
    fn the_harness_names_panics_and_big_allocations() {
        let panic = catch_unwind(|| {
            hammer("probe", &[1, 2, 3, 4, 5, 6, 7, 8], |b| {
                assert!(b.len() != 3, "boom");
                true
            });
        })
        .expect_err("a panic must fail the run");
        let text = panic.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(
            text.contains("probe") && text.contains("cut at 3"),
            "{text}"
        );

        let big = catch_unwind(|| {
            hammer("probe", &[1, 2, 3, 4], |b| {
                if b.len() == 2 {
                    let v = vec![0u8; MAX_ALLOCATION + 1];
                    std::hint::black_box(&v);
                }
                true
            });
        })
        .expect_err("a huge allocation must fail the run");
        let refused = catch_unwind(|| hammer("probe", &[1, 2], |_| false))
            .expect_err("a refused sample must fail the run");
        let text = refused
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default();
        assert!(text.contains("refused"), "{text}");
        let text = big.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(text.contains("allocation"), "{text}");
    }
}
