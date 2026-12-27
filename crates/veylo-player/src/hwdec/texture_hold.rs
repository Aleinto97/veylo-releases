//! How many of a hardware decoder's own pictures the display side may keep.
//!
//! A Direct3D 11 decoder (`mf.rs`) decodes into a pool of textures it
//! allocates itself: the reference pictures it needs plus a few spare
//! ones asked for at start ([`HOLD_BUDGET`]). A picture shown without a
//! copy keeps its texture out of that pool until the display lets go of
//! it, so the number held at once has to stay within what was asked for,
//! or the decoder runs out of textures to decode into.
//!
//! [`HoldBook`] counts the pictures out (through the same
//! [`SurfaceLease`] the VA-API pool uses) and answers, for each new
//! picture, whether it may go out as the decoder's own texture
//! ([`Hold::Direct`]) or has to be moved to a texture of ours first
//! ([`Hold::Detach`], a copy on the GPU: the decoder's texture goes back
//! at once). The logic has no OS types, so it is tested on every host.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use crate::{LeaseNotify, SurfaceLease, SurfaceLeaseInner};

/// Decoder textures the display side may hold at once: the engine's
/// zero-copy queue (up to 4), the frame channel, and the presenter's
/// pending and on-screen pictures. Asked from the decoder as extra output
/// samples, so holding this many never starves it.
pub const HOLD_BUDGET: usize = 6;

/// How long a new picture waits for the display to give a texture back
/// (it drops the previous picture as soon as the next one is drawn) before
/// it is detached instead.
pub const DISPLAY_WAIT: Duration = Duration::from_millis(50);

/// How a new picture leaves the decoder.
#[derive(Debug)]
pub enum Hold {
    /// As the decoder's own texture; the lease lives as long as the frame.
    Direct(SurfaceLease),
    /// Copied to a texture of ours: the budget is used up.
    Detach,
}

/// The pictures of one decoder that are out as its own textures.
#[derive(Debug)]
pub struct HoldBook {
    budget: usize,
    notify: LeaseNotify,
    /// Each with its turn at the display side (0: not delivered yet).
    leases: Vec<(Weak<SurfaceLeaseInner>, Arc<AtomicU64>)>,
    /// Pictures handed out as the decoder's texture / detached / handed
    /// out after waiting for the display.
    pub direct: u64,
    pub detached: u64,
    pub waited: u64,
}

impl HoldBook {
    pub fn new(budget: usize) -> Self {
        Self {
            budget,
            notify: LeaseNotify::default(),
            leases: Vec::new(),
            direct: 0,
            detached: 0,
            waited: 0,
        }
    }

    /// Decoder textures out right now.
    pub fn outstanding(&mut self) -> usize {
        self.leases.retain(|(lease, _)| lease.strong_count() > 0);
        self.leases.len()
    }

    /// A new picture is ready. Within the budget it goes out directly.
    /// With the budget used up, and one of the pictures out already behind
    /// the display (which lets go of it within a frame or two), waits up to
    /// `wait` for one to come back. The one on screen is not waited for: it
    /// stays until the next is delivered, by the thread that would wait
    /// here. Nor are pictures still on the decode side (they leave in
    /// order, after this call returns). Otherwise the picture is detached.
    pub fn take(&mut self, wait: Duration) -> Hold {
        if self.outstanding() < self.budget {
            return self.lease();
        }
        let delivered = self
            .leases
            .iter()
            .filter(|(_, turn)| turn.load(Ordering::Acquire) > 0)
            .count();
        let behind_the_screen = delivered > 1;
        if behind_the_screen && self.wait_for_return(wait) && self.outstanding() < self.budget {
            self.waited += 1;
            return self.lease();
        }
        self.detached += 1;
        Hold::Detach
    }

    fn lease(&mut self) -> Hold {
        let lease = SurfaceLease::new(self.notify.clone());
        self.leases.push((lease.watch().0, lease.watch_turn()));
        self.direct += 1;
        Hold::Direct(lease)
    }

    /// Blocks until one of the pictures out is dropped (`true`) or `wait`
    /// passes.
    fn wait_for_return(&self, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let (lock, returned) = &*self.notify;
        let mut drops = lock.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            // Checked under the lock a dropping lease takes before it
            // signals: a return between the check and the wait is seen.
            if self
                .leases
                .iter()
                .any(|(lease, _)| lease.strong_count() == 0)
            {
                return true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            drops = returned
                .wait_timeout(drops, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The decoder made a new pool (a format change, a rebuilt decoder):
    /// pictures still out belong to the old one and no longer count.
    pub fn new_pool(&mut self) {
        self.leases.clear();
    }

    /// No more than `budget` at once: the pool turned out to have fewer to
    /// spare than were asked for. A decoder without a free one waits for
    /// it, on the very thread that would let one go.
    pub fn allow(&mut self, budget: usize) {
        self.budget = budget;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn direct(book: &mut HoldBook, wait: Duration) -> SurfaceLease {
        match book.take(wait) {
            Hold::Direct(lease) => lease,
            Hold::Detach => panic!("expected the decoder's own texture"),
        }
    }

    #[test]
    fn pictures_within_the_budget_keep_the_decoder_texture() {
        let mut book = HoldBook::new(HOLD_BUDGET);
        let held: Vec<_> = (0..HOLD_BUDGET)
            .map(|_| direct(&mut book, Duration::ZERO))
            .collect();
        assert_eq!(book.outstanding(), HOLD_BUDGET);
        assert_eq!((book.direct, book.detached), (HOLD_BUDGET as u64, 0));
        drop(held);
        assert_eq!(book.outstanding(), 0);
    }

    #[test]
    fn steady_playback_never_detaches() {
        // The display keeps two pictures (on screen and pending) and drops
        // the older one for each new one: the count out stays at three.
        let mut book = HoldBook::new(HOLD_BUDGET);
        let mut shown = std::collections::VecDeque::new();
        for _ in 0..500 {
            let lease = direct(&mut book, Duration::ZERO);
            lease.mark_delivered();
            shown.push_back(lease);
            if shown.len() > 2 {
                shown.pop_front();
            }
            assert!(book.outstanding() <= 3);
        }
        assert_eq!((book.direct, book.detached, book.waited), (500, 0, 0));
    }

    #[test]
    fn past_the_budget_a_picture_is_detached_not_held() {
        let mut book = HoldBook::new(2);
        let _a = direct(&mut book, Duration::ZERO);
        let _b = direct(&mut book, Duration::ZERO);
        // Both still on the decode side: nobody is about to give one back,
        // so there is no wait at all.
        let started = Instant::now();
        assert!(matches!(book.take(Duration::from_secs(5)), Hold::Detach));
        assert!(started.elapsed() < Duration::from_secs(1));
        // Never more than the budget out, however many are asked for.
        for _ in 0..10 {
            assert!(matches!(book.take(Duration::ZERO), Hold::Detach));
            assert_eq!(book.outstanding(), 2);
        }
        assert_eq!((book.direct, book.detached), (2, 11));
    }

    #[test]
    fn waits_for_the_display_to_give_a_texture_back() {
        let mut book = HoldBook::new(3);
        let shown_before = direct(&mut book, Duration::ZERO);
        let on_screen = direct(&mut book, Duration::ZERO);
        let _queued = direct(&mut book, Duration::ZERO);
        shown_before.mark_delivered();
        on_screen.mark_delivered();
        let display = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(20));
            drop(shown_before);
        });
        let _next = direct(&mut book, Duration::from_secs(10));
        display.join().unwrap();
        assert_eq!((book.waited, book.detached), (1, 0));
        assert_eq!(book.outstanding(), 3);
    }

    #[test]
    fn the_picture_on_screen_is_not_waited_for() {
        let mut book = HoldBook::new(1);
        let paused = direct(&mut book, Duration::ZERO);
        paused.mark_delivered();
        let started = Instant::now();
        assert!(matches!(book.take(Duration::from_secs(5)), Hold::Detach));
        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!((book.waited, book.detached), (0, 1));
        // The paused picture is still the decoder's texture, untouched.
        assert_eq!(book.outstanding(), 1);
        drop(paused);
    }

    #[test]
    fn every_clone_of_a_frame_keeps_the_texture() {
        let mut book = HoldBook::new(1);
        let lease = direct(&mut book, Duration::ZERO);
        let clone = lease.clone();
        drop(lease);
        assert_eq!(book.outstanding(), 1);
        assert!(matches!(book.take(Duration::ZERO), Hold::Detach));
        drop(clone);
        assert_eq!(book.outstanding(), 0);
        let _again = direct(&mut book, Duration::ZERO);
    }

    #[test]
    fn a_smaller_pool_lends_fewer() {
        let mut book = HoldBook::new(HOLD_BUDGET);
        let _first = direct(&mut book, Duration::ZERO);
        book.allow(1);
        assert!(matches!(book.take(Duration::ZERO), Hold::Detach));
        // Not one to spare: every picture is copied.
        book.new_pool();
        book.allow(0);
        assert!(matches!(book.take(Duration::ZERO), Hold::Detach));
        assert_eq!((book.direct, book.detached), (1, 2));
    }

    #[test]
    fn a_new_pool_starts_from_nothing_out() {
        let mut book = HoldBook::new(1);
        let old = direct(&mut book, Duration::ZERO);
        book.new_pool();
        assert_eq!(book.outstanding(), 0);
        // The old picture is still alive (its own pool keeps it); the new
        // pool has its whole budget.
        let _new = direct(&mut book, Duration::ZERO);
        drop(old);
        assert_eq!(book.outstanding(), 1);
    }
}
