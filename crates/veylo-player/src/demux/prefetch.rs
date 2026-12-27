//! One segment ahead: a background thread that downloads the next segment of
//! an HLS or DASH stream while the current one plays, so segment boundaries
//! do not wait on the network.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::io::CancelToken;
use crate::Result;

/// A downloaded segment and how long the download took.
pub(super) struct Fetched {
    /// The segment (already decrypted when `decrypted`).
    pub(super) bytes: Vec<u8>,
    /// Bytes on the wire (what ABR measures).
    pub(super) wire_bytes: usize,
    /// The prefetch thread already applied the segment's AES-128 key.
    pub(super) decrypted: bool,
    pub(super) secs: f64,
    pub(super) retries: u32,
}

/// One segment download for the prefetch thread.
struct PrefetchJob<J> {
    index: usize,
    sequence: u64,
    /// What to download.
    job: J,
    /// Set when the job is discarded, so its download stops early.
    cancel: Arc<AtomicBool>,
}

/// The single prefetch slot.
enum Slot<J> {
    Idle,
    /// Waiting for the thread to pick it up.
    Queued(PrefetchJob<J>),
    /// Being downloaded.
    Fetching {
        index: usize,
        sequence: u64,
        cancel: Arc<AtomicBool>,
    },
    /// Downloaded (or failed), waiting for `load_segment`.
    Ready {
        index: usize,
        sequence: u64,
        result: Result<Fetched>,
    },
}

impl<J> Slot<J> {
    /// Drops the slot's job, stopping its download if one is running.
    fn discard(&mut self) {
        match std::mem::replace(self, Slot::Idle) {
            Slot::Queued(job) => job.cancel.store(true, Ordering::Release),
            Slot::Fetching { cancel, .. } => cancel.store(true, Ordering::Release),
            Slot::Idle | Slot::Ready { .. } => {}
        }
    }
}

struct PrefetchState<J> {
    slot: Slot<J>,
    shutdown: bool,
    /// The thread left its loop.
    exited: bool,
}

/// Longest a dropped prefetcher waits for its thread; one stuck in a
/// stalled read is left to finish alone (it only holds its own state).
const PREFETCH_JOIN_WAIT: Duration = Duration::from_millis(500);

/// Marks the prefetch thread as gone, however it leaves.
struct PrefetchExit<'a, J>(&'a PrefetchShared<J>);

impl<J> Drop for PrefetchExit<'_, J> {
    fn drop(&mut self) {
        self.0.lock().exited = true;
        self.0.cond.notify_all();
    }
}

struct PrefetchShared<J> {
    state: Mutex<PrefetchState<J>>,
    cond: Condvar,
}

impl<J> PrefetchShared<J> {
    fn lock(&self) -> MutexGuard<'_, PrefetchState<J>> {
        // A panic while holding the lock cannot leave the slot half-written.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A reusable background thread that downloads one segment ahead, each
/// described by a `J`.
pub(super) struct Prefetcher<J> {
    shared: Arc<PrefetchShared<J>>,
    thread: Option<JoinHandle<()>>,
    /// The presentation's cancel token: waits for the thread give up on it.
    cancel: Option<CancelToken>,
}

impl<J: Send + 'static> Prefetcher<J> {
    /// `download` runs on the thread; it gives up once its flag is set (the
    /// job was discarded). `label` names the host in logs.
    pub(super) fn spawn(
        download: impl FnMut(J, &AtomicBool) -> Result<Fetched> + Send + 'static,
        cancel: Option<CancelToken>,
        label: String,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(PrefetchShared {
            state: Mutex::new(PrefetchState {
                slot: Slot::Idle,
                shutdown: false,
                exited: false,
            }),
            cond: Condvar::new(),
        });
        let worker = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("veylo-prefetch".into())
            .spawn(move || Self::run(&worker, download, &label))?;
        Ok(Self {
            shared,
            thread: Some(thread),
            cancel,
        })
    }

    fn run(
        shared: &PrefetchShared<J>,
        mut download: impl FnMut(J, &AtomicBool) -> Result<Fetched>,
        label: &str,
    ) {
        let _exit = PrefetchExit(shared);
        loop {
            let job = {
                let mut st = shared.lock();
                loop {
                    if st.shutdown {
                        return;
                    }
                    if matches!(st.slot, Slot::Queued(_)) {
                        let Slot::Queued(job) = std::mem::replace(&mut st.slot, Slot::Idle) else {
                            unreachable!()
                        };
                        st.slot = Slot::Fetching {
                            index: job.index,
                            sequence: job.sequence,
                            cancel: Arc::clone(&job.cancel),
                        };
                        break job;
                    }
                    st = shared.cond.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            };
            let result = download(job.job, &job.cancel);
            let mut st = shared.lock();
            let current = matches!(
                &st.slot,
                Slot::Fetching { cancel, .. } if Arc::ptr_eq(cancel, &job.cancel)
            );
            if current && !job.cancel.load(Ordering::Acquire) {
                if let Err(e) = &result {
                    // Errors name the host only, never the URL.
                    log::debug!("prefetch from {label} failed: {e}");
                }
                st.slot = Slot::Ready {
                    index: job.index,
                    sequence: job.sequence,
                    result,
                };
            } else if current {
                st.slot = Slot::Idle;
            }
            drop(st);
            shared.cond.notify_all();
        }
    }

    /// Replaces whatever is in the slot with a download of segment `index`,
    /// described by `job`.
    pub(super) fn request(&self, index: usize, sequence: u64, job: J) {
        let mut st = self.shared.lock();
        if st.shutdown {
            return;
        }
        let already = match &st.slot {
            Slot::Queued(j) => j.index == index && j.sequence == sequence,
            Slot::Fetching {
                index: i,
                sequence: q,
                ..
            }
            | Slot::Ready {
                index: i,
                sequence: q,
                ..
            } => *i == index && *q == sequence,
            Slot::Idle => false,
        };
        if already {
            return;
        }
        st.slot.discard();
        st.slot = Slot::Queued(PrefetchJob {
            index,
            sequence,
            job,
            cancel: Arc::new(AtomicBool::new(false)),
        });
        drop(st);
        self.shared.cond.notify_all();
    }

    /// Whether segment `index` is downloaded.
    pub(super) fn is_ready(&self, index: usize, sequence: u64) -> bool {
        matches!(
            &self.shared.lock().slot,
            Slot::Ready { index: i, sequence: q, result: Ok(_) } if *i == index && *q == sequence
        )
    }

    /// The prefetched bytes of segment `index`, waiting for a download of it
    /// that is under way. `None` (and the slot cleared) when the slot holds
    /// another segment or nothing.
    pub(super) fn take(&self, index: usize, sequence: u64) -> Option<Result<Fetched>> {
        let began = Instant::now();
        let mut st = self.shared.lock();
        loop {
            if st.shutdown {
                return None;
            }
            let wait = match &st.slot {
                Slot::Ready {
                    index: i,
                    sequence: q,
                    ..
                } if *i == index && *q == sequence => {
                    let Slot::Ready { result, .. } = std::mem::replace(&mut st.slot, Slot::Idle)
                    else {
                        unreachable!()
                    };
                    return Some(result);
                }
                Slot::Queued(j) => j.index == index && j.sequence == sequence,
                Slot::Fetching {
                    index: i,
                    sequence: q,
                    ..
                } => *i == index && *q == sequence,
                Slot::Idle | Slot::Ready { .. } => false,
            };
            if !wait || crate::io::net::is_cancelled(self.cancel.as_ref()) {
                st.slot.discard();
                return None;
            }
            if self.cancel.as_ref().is_some_and(|c| c.gives_way(began)) {
                // The engine has something else to do: the download goes on, it may be wanted
                // after that.
                return Some(Err(crate::io::net::cancelled("segment")));
            }
            st = self
                .shared
                .cond
                .wait_timeout(st, crate::io::net::POLL)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// The playlist dropped its first `k` segments: renumber the slot.
    pub(super) fn shift(&self, k: usize) {
        let mut st = self.shared.lock();
        let gone = match &mut st.slot {
            Slot::Queued(PrefetchJob { index, .. })
            | Slot::Fetching { index, .. }
            | Slot::Ready { index, .. } => match index.checked_sub(k) {
                Some(i) => {
                    *index = i;
                    false
                }
                None => true,
            },
            Slot::Idle => false,
        };
        if gone {
            st.slot.discard();
        }
    }

    /// Drops the queued, running or finished download (the playlist it
    /// indexes was replaced).
    pub(super) fn discard(&self) {
        let mut st = self.shared.lock();
        st.slot.discard();
        drop(st);
        self.shared.cond.notify_all();
    }

    /// Blocks until no download is queued or running.
    #[cfg(test)]
    pub(super) fn wait_settled(&self) {
        let mut st = self.shared.lock();
        while matches!(st.slot, Slot::Queued(_) | Slot::Fetching { .. }) {
            st = self.shared.cond.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }
}

impl<J> Drop for Prefetcher<J> {
    fn drop(&mut self) {
        let deadline = Instant::now() + PREFETCH_JOIN_WAIT;
        let mut st = self.shared.lock();
        st.shutdown = true;
        st.slot.discard();
        self.shared.cond.notify_all();
        // The discarded job's cancel flag stops its download between body
        // chunks; a read stalled on the socket is not waited out.
        while !st.exited {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            st = self
                .shared
                .cond
                .wait_timeout(st, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        let exited = st.exited;
        drop(st);
        if let Some(t) = self.thread.take() {
            if exited {
                let _ = t.join();
            } else {
                log::debug!("prefetch thread still in a read; detached");
            }
        }
    }
}
