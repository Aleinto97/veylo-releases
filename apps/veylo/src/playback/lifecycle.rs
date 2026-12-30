//! Session lifecycle helpers ported from the Flutter bridge's `rust_player.rs`:
//!
//! - [`OpenTicket`]: ends an open that was cancelled or superseded while it was starting.
//! - [`DeferredTrim`]: hands pooled plane buffers and free allocator arenas back to the OS shortly
//!   after a session ends, unless a new session opens first and can reuse them.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use veylo_player::io::CancelToken;

// ------------------------------------------------------------------ OpenTicket

/// One open in progress, shared by the interface (which cancels it) and the thread that opens.
/// Aborting the task that waits for the open does not stop the thread: the ticket does. It ends
/// the network wait of the source being opened, and whatever still opened is dropped.
#[derive(Clone, Debug, Default)]
pub struct OpenTicket(Arc<Mutex<Ticket>>);

#[derive(Debug, Default)]
struct Ticket {
    cancelled: bool,
    /// The source being opened right now.
    opening: Option<CancelToken>,
}

impl OpenTicket {
    /// Back, or a newer open. A source this ticket already opened is not touched.
    pub fn cancel(&self) {
        let mut t = self.lock();
        t.cancelled = true;
        if let Some(token) = t.opening.take() {
            token.cancel();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.lock().cancelled
    }

    /// Runs `open` with a token that [`OpenTicket::cancel`] cancels. An error once cancelled, also
    /// when the source opened all the same.
    pub fn open<T>(
        &self,
        open: impl FnOnce(CancelToken) -> veylo_base::error::Result<T>,
    ) -> veylo_base::error::Result<T> {
        let token = CancelToken::new();
        {
            let mut t = self.lock();
            veylo_base::ensure!(!t.cancelled, "open cancelled");
            t.opening = Some(token.clone());
        }
        let opened = open(token);
        let cancelled = {
            let mut t = self.lock();
            t.opening = None;
            t.cancelled
        };
        veylo_base::ensure!(!cancelled, "open cancelled");
        opened
    }

    fn lock(&self) -> MutexGuard<'_, Ticket> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

// ------------------------------------------------------------------ DeferredTrim

/// Delay before the plane pool and the allocator are trimmed after a session ends. An open
/// within it (switching titles) cancels the trim: the new session reuses the warm buffers and
/// its start never waits on `munmap` / `malloc_trim`.
pub const TEARDOWN_TRIM_DELAY: Duration = Duration::from_millis(250);

type TrimAction = dyn Fn() + Send + Sync;

/// Schedules [`veylo_player::pool::clear`] + [`veylo_player::pool::trim_process_memory`] a short
/// while after a session closes, on a background thread; [`DeferredTrim::cancel`] (called by
/// every open) or a newer schedule supersedes it.
#[derive(Clone)]
pub struct DeferredTrim {
    generation: Arc<AtomicU64>,
    delay: Duration,
    action: Arc<TrimAction>,
}

impl std::fmt::Debug for DeferredTrim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeferredTrim")
            .field("generation", &self.generation.load(Ordering::Relaxed))
            .field("delay", &self.delay)
            .finish()
    }
}

impl Default for DeferredTrim {
    fn default() -> Self {
        Self::new()
    }
}

impl DeferredTrim {
    /// Trims the player's pool and the process allocator [`TEARDOWN_TRIM_DELAY`] after a close.
    pub fn new() -> Self {
        Self::with_action(TEARDOWN_TRIM_DELAY, || {
            veylo_player::pool::clear();
            veylo_player::pool::trim_process_memory();
        })
    }

    /// Runs `action` instead of the pool trim, `delay` after a schedule (tests, other hosts).
    pub fn with_action(delay: Duration, action: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            generation: Arc::new(AtomicU64::new(0)),
            delay,
            action: Arc::new(action),
        }
    }

    /// The process-wide trimmer every session shares.
    pub fn shared() -> &'static DeferredTrim {
        static SHARED: OnceLock<DeferredTrim> = OnceLock::new();
        SHARED.get_or_init(DeferredTrim::new)
    }

    /// Cancels a pending trim (a session is opening and will reuse the buffers).
    pub fn cancel(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
    }

    /// Schedules a trim after the delay on a background thread and returns its generation. No
    /// thread to spare: the (bounded) pool stays as it is.
    pub fn schedule(&self) -> u64 {
        let generation = self.generation.fetch_add(1, Ordering::AcqRel) + 1;
        let this = self.clone();
        let spawned = std::thread::Builder::new()
            .name("veylo-trim".into())
            .spawn(move || {
                std::thread::sleep(this.delay);
                this.run_if_current(generation);
            });
        drop(spawned);
        generation
    }

    /// The deferred trim itself: runs it unless a newer cancel or schedule superseded
    /// `generation`. `true` when it ran.
    pub fn run_if_current(&self, generation: u64) -> bool {
        if self.generation.load(Ordering::Acquire) != generation {
            return false;
        }
        (self.action)();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn a_cancelled_open_ends_its_network_wait_and_drops_what_opened() {
        let ticket = OpenTicket::default();
        let other = ticket.clone();
        let opened = ticket.open(|token| {
            other.cancel();
            assert!(token.is_cancelled(), "the wait under way ends");
            Ok("opened anyway")
        });
        assert!(opened.is_err());
        assert!(ticket.is_cancelled());
        // No other source is opened after it.
        assert!(ticket.open(|_| Ok(())).is_err());
    }

    #[test]
    fn cancelling_leaves_what_already_opened_alone() {
        let ticket = OpenTicket::default();
        let token = ticket.open(Ok).unwrap();
        ticket.cancel();
        assert!(!token.is_cancelled(), "that is the film on screen");
    }

    fn counting(delay: Duration) -> (DeferredTrim, Arc<AtomicUsize>) {
        let runs = Arc::new(AtomicUsize::new(0));
        let r = Arc::clone(&runs);
        (
            DeferredTrim::with_action(delay, move || {
                r.fetch_add(1, Ordering::SeqCst);
            }),
            runs,
        )
    }

    #[test]
    fn trim_runs_only_for_the_newest_generation() {
        let (trim, runs) = counting(Duration::from_secs(3600));
        let g1 = trim.schedule();
        let g2 = trim.schedule();
        assert!(!trim.run_if_current(g1));
        assert!(trim.run_if_current(g2));
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn open_cancels_the_pending_trim() {
        let (trim, runs) = counting(Duration::from_secs(3600));
        let g = trim.schedule();
        trim.cancel();
        assert!(!trim.run_if_current(g));
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn scheduled_trim_fires_after_the_delay() {
        let (trim, runs) = counting(Duration::from_millis(10));
        trim.schedule();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while runs.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancelled_timer_never_fires() {
        let (trim, runs) = counting(Duration::from_millis(20));
        trim.schedule();
        trim.cancel();
        std::thread::sleep(Duration::from_millis(120));
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn default_delay_is_250_ms() {
        assert_eq!(TEARDOWN_TRIM_DELAY, Duration::from_millis(250));
        assert_eq!(DeferredTrim::new().delay, TEARDOWN_TRIM_DELAY);
    }
}
