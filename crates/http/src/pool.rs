//! Connections that wait for the next request to the same place: a new one costs three ways to the server and back.

use crate::connect::Place;
use crate::connection::Connection;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::{Duration, Instant};
use veylo_base::task;

pub(crate) struct Pool {
    idle: Mutex<HashMap<Place, Vec<Idle>>>,
    /// How long one is kept, and how many to the same place.
    keep: Duration,
    most: usize,
}
struct Idle {
    connection: Connection,
    since: Instant,
}
impl Pool {
    pub fn new(keep: Duration, most: usize) -> Self {
        let idle = Mutex::default();
        Self { idle, keep, most }
    }
    fn lock(&self) -> MutexGuard<'_, HashMap<Place, Vec<Idle>>> {
        self.idle.lock().unwrap_or_else(PoisonError::into_inner)
    }
    /// The one that everybody has in common who reads films ([`crate::ClientBuilder::in_common`]).
    pub fn in_common() -> Arc<Self> {
        static COMMON: OnceLock<Arc<Pool>> = OnceLock::new();
        // (Servers of films let one go after a minute or so: ours goes before.)
        let new = || Arc::new(Self::new(Duration::from_secs(45), 8));
        COMMON.get_or_init(new).clone()
    }
    /// How many wait for a request to this place.
    pub fn waiting(&self, place: &Place) -> usize {
        self.lock().get(place).map_or(0, Vec::len)
    }
    /// Closes all that wait.
    pub fn clear(&self) {
        let all = std::mem::take(&mut *self.lock());
        drop(all);
    }
    /// One that can have another request, the last one that was used first.
    pub fn take(&self, place: &Place) -> Option<Connection> {
        loop {
            let mut idle = self.lock().get_mut(place)?.pop()?;
            if idle.since.elapsed() < self.keep && idle.connection.is_quiet() {
                return Some(idle.connection);
            }
        }
    }
    pub fn put(self: &Arc<Self>, place: Place, mut connection: Connection) {
        if self.most == 0 || self.keep.is_zero() {
            return;
        }
        connection.rest();
        let mut all = self.lock();
        let is_first = all.is_empty();
        let there = all.entry(place).or_default();
        if there.len() < self.most {
            let since = Instant::now();
            there.push(Idle { connection, since });
        }
        drop(all);
        if is_first {
            see_to(self);
        }
    }
    /// Closes those that waited long enough. Whether any are left.
    fn sweep(&self) -> bool {
        let mut old = Vec::new();
        let mut all = self.lock();
        all.retain(|_, there| {
            let is_old = |idle: &mut Idle| idle.since.elapsed() >= self.keep;
            old.extend(there.extract_if(.., is_old));
            !there.is_empty()
        });
        let is_any_left = !all.is_empty();
        drop(all);
        drop(old);
        is_any_left
    }
}

/// How often one looks whether some waited long enough.
const EVERY: Duration = Duration::from_secs(15);
/// The pools with anything in them. One thread looks after all, as long as there are any.
static SEEN_TO: Mutex<Vec<Weak<Pool>>> = Mutex::new(Vec::new());
fn see_to(pool: &Arc<Pool>) {
    let mut all = SEEN_TO.lock().unwrap_or_else(PoisonError::into_inner);
    let is_seen_to = !all.is_empty();
    if !all.iter().any(|known| known.as_ptr() == Arc::as_ptr(pool)) {
        all.push(Arc::downgrade(pool));
    }
    drop(all);
    if is_seen_to {
        return;
    }
    task::on_a_thread(|| loop {
        std::thread::sleep(EVERY);
        let pools: Vec<_> = {
            let all = SEEN_TO.lock().unwrap_or_else(PoisonError::into_inner);
            all.iter().filter_map(Weak::upgrade).collect()
        };
        for pool in &pools {
            pool.sweep();
        }
        drop(pools);
        let mut all = SEEN_TO.lock().unwrap_or_else(PoisonError::into_inner);
        // (Whoever puts one into an empty pool from now on finds it gone from the list, or this thread at work.)
        all.retain(|pool| pool.upgrade().is_some_and(|pool| !pool.lock().is_empty()));
        if all.is_empty() {
            return;
        }
    });
}
