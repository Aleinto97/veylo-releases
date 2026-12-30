//! Threads for what holds one: as many as there are such things at a time, and each stays a while for the next.

use super::lock;
use std::collections::VecDeque;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

type Work = Box<dyn FnOnce() + Send>;
struct Pool {
    waiting: VecDeque<Work>,
    /// Threads with nothing to do.
    idle: usize,
    threads: usize,
}
static POOL: Mutex<Pool> = Mutex::new(Pool {
    waiting: VecDeque::new(),
    idle: 0,
    threads: 0,
});
static NEWS: Condvar = Condvar::new();
/// What comes when there are so many waits for one of them.
const MOST: usize = 256;
/// One that finds nothing to do for so long ends.
const PATIENCE: Duration = Duration::from_secs(10);

/// Does it on another thread, soon. (Whoever wants to hear of a panic has to see to that.)
pub fn run(work: impl FnOnce() + Send + 'static) {
    let mut pool = lock(&POOL);
    pool.waiting.push_back(Box::new(work));
    if pool.idle >= pool.waiting.len() {
        drop(pool);
        return NEWS.notify_one();
    }
    if pool.threads >= MOST {
        return;
    }
    pool.threads += 1;
    drop(pool);
    let thread = std::thread::Builder::new().name("veylo-aside".into());
    if thread.spawn(stay).is_ok() {
        return;
    }
    // (The system gives no more. One of those that are there does it, or this one.)
    let mut pool = lock(&POOL);
    pool.threads -= 1;
    let work = match pool.threads {
        0 => pool.waiting.pop_front(),
        _ => None,
    };
    drop(pool);
    work.into_iter().for_each(|work| work());
}
fn stay() {
    let mut pool = lock(&POOL);
    loop {
        while let Some(work) = pool.waiting.pop_front() {
            drop(pool);
            let _ = catch_unwind(AssertUnwindSafe(work));
            pool = lock(&POOL);
        }
        pool.idle += 1;
        let waited = NEWS.wait_timeout_while(pool, PATIENCE, |pool| pool.waiting.is_empty());
        pool = waited.unwrap_or_else(PoisonError::into_inner).0;
        pool.idle -= 1;
        if pool.waiting.is_empty() {
            pool.threads -= 1;
            return;
        }
    }
}
