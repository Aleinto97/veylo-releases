//! When the next frame is due.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

/// Told from any thread. The window's own is woken if it has to be sooner than it knew.
pub struct Due {
    at: Mutex<Option<Instant>>,
    /// The window's thread, which looks here before it sleeps.
    thread: ThreadId,
    wake: Box<dyn Fn() + Send + Sync>,
}
impl Due {
    /// For a window of this thread.
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            at: Mutex::new(None),
            thread: std::thread::current().id(),
            wake: Box::new(wake),
        }
    }
    fn lock(&self) -> MutexGuard<'_, Option<Instant>> {
        self.at.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn after(&self, delay: Duration) {
        // (So far away that there is no such time is never.)
        let Some(at) = Instant::now().checked_add(delay) else {
            return;
        };
        let mut due = self.lock();
        if due.is_none_or(|due| at < due) {
            *due = Some(at);
            drop(due);
            if std::thread::current().id() != self.thread {
                (self.wake)();
            }
        }
    }
    pub fn now(&self) {
        self.after(Duration::ZERO);
    }
    /// Whether one is due. It is taken then: whoever asks from now on asks for the next one.
    pub fn take(&self) -> bool {
        let mut due = self.lock();
        let is_due = due.is_some_and(|due| due <= Instant::now());
        if is_due {
            *due = None;
        }
        is_due
    }
    /// How long it is until the next one. None: nobody asked for one.
    pub fn left(&self) -> Option<Duration> {
        self.lock()
            .map(|due| due.saturating_duration_since(Instant::now()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::Arc;

    #[test]
    fn the_soonest_one_counts_and_another_thread_wakes_the_window() {
        let woken = Arc::new(AtomicU32::new(0));
        let count = woken.clone();
        let due = Arc::new(Due::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
        }));
        assert!(due.left().is_none() && !due.take());
        due.after(Duration::MAX);
        assert!(due.left().is_none());
        due.after(Duration::from_secs(60));
        due.after(Duration::from_secs(90));
        assert!(due.left().unwrap() <= Duration::from_secs(60) && !due.take());
        assert_eq!(woken.load(Ordering::Relaxed), 0);
        let there = due.clone();
        let other = move || {
            there.after(Duration::from_secs(70));
            there.now();
        };
        std::thread::spawn(other).join().unwrap();
        assert_eq!(woken.load(Ordering::Relaxed), 1);
        assert!(due.take() && !due.take());
    }
}
