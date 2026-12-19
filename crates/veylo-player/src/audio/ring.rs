//! A fixed-capacity single-producer single-consumer ring of `f32` samples:
//! how decoded audio reaches the real-time device callback without a lock
//! the producer could hold (and grow, or free memory under) while the
//! callback waits.
//!
//! Every slot is an `AtomicU32` holding the sample's bits, written and read
//! with relaxed ordering (plain moves on x86 and ARM); the producer
//! publishes with a release store of the write index, the consumer frees
//! slots with a release store of the read index. The indices are absolute
//! sample counts that never wrap in practice (`u64`). Exactly one thread may
//! push and one may pop at a time: the audio output keeps the push side
//! behind its push mutex and the pop side in the callback's state. Any
//! thread may read the fill level.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

#[derive(Debug)]
pub(crate) struct SampleRing {
    slots: Box<[AtomicU32]>,
    mask: u64,
    write: AtomicU64,
    read: AtomicU64,
}

impl SampleRing {
    /// A ring of at least `min_capacity` samples (rounded up to a power of
    /// two, at least 1024).
    pub(crate) fn new(min_capacity: usize) -> Self {
        let cap = min_capacity.max(1024).next_power_of_two();
        Self {
            slots: (0..cap).map(|_| AtomicU32::new(0)).collect(),
            mask: cap as u64 - 1,
            write: AtomicU64::new(0),
            read: AtomicU64::new(0),
        }
    }

    pub(crate) fn capacity(&self) -> usize {
        self.slots.len()
    }

    /// Absolute index of the next sample to be written. Acquire: samples
    /// before it are visible to the caller.
    pub(crate) fn write_pos(&self) -> u64 {
        self.write.load(Ordering::Acquire)
    }

    /// Absolute index of the next sample to be read.
    pub(crate) fn read_pos(&self) -> u64 {
        self.read.load(Ordering::Acquire)
    }

    /// Samples queued after absolute index `from` (or after the read
    /// position when that is later).
    pub(crate) fn len_after(&self, from: u64) -> usize {
        let r = self.read_pos().max(from);
        self.write_pos().saturating_sub(r) as usize
    }

    /// Room for this many more samples (producer side).
    pub(crate) fn free(&self) -> usize {
        let w = self.write.load(Ordering::Relaxed);
        let used = w.saturating_sub(self.read.load(Ordering::Acquire));
        self.capacity().saturating_sub(used as usize)
    }

    /// Producer: append as much of `data` as fits; returns how much did.
    pub(crate) fn push_slice(&self, data: &[f32]) -> usize {
        let n = data.len().min(self.free());
        let w = self.write.load(Ordering::Relaxed);
        for (i, &s) in data[..n].iter().enumerate() {
            self.slots[((w + i as u64) & self.mask) as usize].store(s.to_bits(), Ordering::Relaxed);
        }
        self.write.store(w + n as u64, Ordering::Release);
        n
    }

    /// Producer: append up to `count` zero samples; returns how many fit.
    pub(crate) fn push_silence(&self, count: usize) -> usize {
        let n = count.min(self.free());
        let w = self.write.load(Ordering::Relaxed);
        for i in 0..n as u64 {
            self.slots[((w + i) & self.mask) as usize].store(0, Ordering::Relaxed);
        }
        self.write.store(w + n as u64, Ordering::Release);
        n
    }

    /// Consumer: drop everything before absolute index `pos` (a seek's
    /// cut). Never moves past what was written.
    pub(crate) fn skip_to(&self, pos: u64) {
        let r = self.read.load(Ordering::Relaxed);
        let to = pos.min(self.write_pos());
        if to > r {
            self.read.store(to, Ordering::Release);
        }
    }

    /// Consumer: move up to `max` samples written before absolute index
    /// `until` into `dst`, in whole multiples of `unit` samples. `dst` must
    /// have the room (the caller sizes `max` from its spare capacity), so
    /// this never allocates. Returns the samples moved.
    pub(crate) fn pop_into(
        &self,
        dst: &mut VecDeque<f32>,
        max: usize,
        until: u64,
        unit: usize,
    ) -> usize {
        let r = self.read.load(Ordering::Relaxed);
        let avail = until.min(self.write_pos()).saturating_sub(r) as usize;
        let unit = unit.max(1);
        let n = avail.min(max) / unit * unit;
        dst.extend((0..n as u64).map(|i| {
            f32::from_bits(self.slots[((r + i) & self.mask) as usize].load(Ordering::Relaxed))
        }));
        self.read.store(r + n as u64, Ordering::Release);
        n
    }

    /// Copy (without consuming) everything queued after `from` (tests).
    #[cfg(test)]
    pub(crate) fn peek_after(&self, from: u64) -> Vec<f32> {
        let r = self.read_pos().max(from);
        (r..self.write_pos())
            .map(|i| f32::from_bits(self.slots[(i & self.mask) as usize].load(Ordering::Relaxed)))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_and_keeps_order() {
        let ring = SampleRing::new(1000);
        assert_eq!(ring.capacity(), 1024);
        let mut dst = VecDeque::with_capacity(4096);
        let mut next = 0.0f32;
        let mut want = 0.0f32;
        for round in 0..20 {
            let chunk: Vec<f32> = (0..700)
                .map(|_| {
                    next += 1.0;
                    next
                })
                .collect();
            let n = ring.push_slice(&chunk);
            assert_eq!(n, 700, "round {round}");
            let got = ring.pop_into(&mut dst, 4096, u64::MAX, 2);
            assert_eq!(got, 700);
            for s in dst.drain(..) {
                want += 1.0;
                assert_eq!(s, want);
            }
        }
    }

    #[test]
    fn full_ring_refuses_and_partial_frames_wait() {
        let ring = SampleRing::new(1024);
        assert_eq!(ring.push_slice(&[1.0; 2000]), 1024);
        assert_eq!(ring.free(), 0);
        assert_eq!(ring.push_silence(10), 0);
        let mut dst = VecDeque::with_capacity(2048);
        // Whole 6-sample frames only, and never past `until`.
        assert_eq!(ring.pop_into(&mut dst, 100, u64::MAX, 6), 96);
        assert_eq!(ring.pop_into(&mut dst, 2048, 200, 6), 102);
        assert_eq!(ring.read_pos(), 198);
        assert_eq!(ring.len_after(0), 1024 - 198);
        assert_eq!(ring.len_after(500), 524);
        ring.skip_to(5000);
        assert_eq!(ring.read_pos(), 1024);
        assert_eq!(ring.len_after(0), 0);
        assert_eq!(ring.push_silence(3), 3);
        assert_eq!(ring.peek_after(0), vec![0.0; 3]);
    }

    #[test]
    fn producer_and_consumer_threads() {
        use std::sync::Arc;
        let ring = Arc::new(SampleRing::new(256));
        let prod = Arc::clone(&ring);
        let total = 100_000u32;
        let t = std::thread::spawn(move || {
            let mut i = 0u32;
            while i < total {
                let chunk: Vec<f32> = (i..(i + 37).min(total)).map(|v| v as f32).collect();
                let n = prod.push_slice(&chunk);
                i += n as u32;
                if n == 0 {
                    std::thread::yield_now();
                }
            }
        });
        let mut dst = VecDeque::with_capacity(512);
        let mut want = 0u32;
        while want < total {
            ring.pop_into(&mut dst, 512, u64::MAX, 1);
            for s in dst.drain(..) {
                assert_eq!(s, want as f32);
                want += 1;
            }
            std::thread::yield_now();
        }
        t.join().unwrap();
    }
}
