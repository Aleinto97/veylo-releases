//! The segments of a stream (HLS, DASH), had as a film from a file is: loaded
//! ahead of the reader on a thread of their own, as far as there is room for
//! them, and kept for a while behind it, for a step back.
//!
//! The reader says what comes next ([`Loader::want`]) and takes one after the
//! other ([`Loader::take`]). What it asks for is what is loaded: a jump ends
//! the download of what nobody will see, and leaves that which it will.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use veylo_base::log;

use crate::io::net::{self, Download};
use crate::io::CancelToken;
use crate::Result;

/// Which segment: its number in the list of one quality.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct Id {
    pub variant: u32,
    pub number: u64,
}

impl Id {
    /// The "quality" of what is no segment but a list to be loaded: that of
    /// a live stream again, or another quality's.
    pub const LIST: u32 = u32::MAX;
    pub const CHANGE: u32 = u32::MAX - 1;

    fn is_list(self) -> bool {
        self.variant >= Self::CHANGE
    }
}

/// A loaded segment, as its demuxer reads it.
#[derive(Debug, Clone, Default)]
pub(super) struct Loaded {
    pub bytes: Arc<Vec<u8>>,
    /// The init section it refers to.
    pub init: Option<Arc<Vec<u8>>>,
}

/// One download, as the choice of quality sees it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Sample {
    pub id: Id,
    /// Bytes on the line, and how long they took.
    pub bytes: usize,
    pub secs: f64,
    pub retries: u32,
    /// How long it plays.
    pub plays: f64,
}

/// Something to load.
#[derive(Debug, Clone)]
pub(super) struct Wanted<J> {
    pub id: Id,
    /// Where it ends in the film, and how long it plays (a list: nothing).
    pub ends: f64,
    pub plays: f64,
    pub job: J,
}

/// What came of a job.
pub(super) enum Came<J> {
    Segment(Loaded, Sample),
    /// A list, handed to whom it is for. What follows from it is loaded
    /// next, until the reader says otherwise.
    List(Vec<Wanted<J>>),
}

/// Who does the loading, on the loader's thread.
pub(super) trait Loads: Send + 'static {
    type Job: Send + 'static;
    /// Gives up once `download` is stopped.
    fn load(
        &mut self,
        wanted: &Wanted<Self::Job>,
        download: &Arc<Download>,
    ) -> Result<Came<Self::Job>>;
}

/// How much is held ahead of the reader, and behind it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Room {
    pub ahead_bytes: usize,
    pub ahead_secs: f64,
    pub behind_bytes: usize,
}

/// How far a stream is loaded, for whoever waits for enough of it.
#[derive(Debug)]
pub struct Reserve {
    /// Seconds of the film up to which all is here (their bits); NaN while
    /// nobody reads it.
    loaded_to: AtomicU64,
    loading: AtomicBool,
}

impl Default for Reserve {
    fn default() -> Self {
        Self {
            loaded_to: AtomicU64::new(f64::NAN.to_bits()),
            loading: AtomicBool::new(false),
        }
    }
}

impl Reserve {
    /// Up to where all of the film is here, from where it is read on.
    /// `None`: nobody reads this one.
    pub fn loaded_to(&self) -> Option<f64> {
        let to = f64::from_bits(self.loaded_to.load(Ordering::Acquire));
        (!to.is_nan()).then_some(to)
    }

    pub(crate) fn set(&self, loaded_to: f64, loading: bool) {
        self.loaded_to.store(loaded_to.to_bits(), Ordering::Release);
        self.loading.store(loading, Ordering::Release);
    }

    /// More of it is on its way.
    pub fn is_loading(&self) -> bool {
        self.loading.load(Ordering::Acquire)
    }
}

/// What [`Loader::take`] got.
pub(super) enum Taken {
    Segment(Loaded),
    List,
    /// Nobody loads it.
    Unknown,
    /// The reader had enough of waiting (see `take`).
    Enough,
}

/// The download under way.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Progress {
    pub id: Id,
    pub got: u64,
    pub total: Option<u64>,
    pub secs: f64,
}

struct Running {
    id: Id,
    download: Arc<Download>,
    began: Instant,
}

impl Running {
    fn progress(&self) -> Progress {
        let (got, total) = self.download.progress();
        Progress {
            id: self.id,
            got,
            total,
            secs: self.began.elapsed().as_secs_f64(),
        }
    }
}

struct Held {
    id: Id,
    plays: f64,
    /// Not read yet.
    ahead: bool,
    /// When it was read last.
    read: u64,
    /// `None`: a list, handed over.
    what: Result<Option<Loaded>>,
}

/// Where a segment lies in the film.
#[derive(Clone, Copy)]
struct Place {
    id: Id,
    begins: f64,
    ends: f64,
}

impl Place {
    fn of<J>(wanted: &Wanted<J>) -> Self {
        Self {
            id: wanted.id,
            begins: wanted.ends - wanted.plays,
            ends: wanted.ends,
        }
    }
}

struct State<J> {
    /// What is still to be loaded, in order.
    queue: VecDeque<Wanted<J>>,
    running: Option<Running>,
    held: Vec<Held>,
    /// The segments the reader reads, from the one it is at on.
    order: Vec<Place>,
    samples: Vec<Sample>,
    /// The reader stands still for this one.
    waited_for: Option<Id>,
    /// Size of the last segment: the next one is about as large.
    last_bytes: usize,
    /// Failures in a row: after some it waits until it is asked again.
    failures: u32,
    reads: u64,
    shutdown: bool,
    /// The thread left its loop.
    gone: bool,
}

/// Failures in a row until nothing more is loaded unasked.
const FAILURES: u32 = 2;
/// Longest a dropped loader waits for its thread. One stuck in a stalled
/// read is left to finish alone (it only holds its own state).
const LEAVE_WAIT: Duration = Duration::from_millis(500);

impl<J> State<J> {
    fn here(&self, id: Id) -> bool {
        self.held.iter().any(|h| h.id == id && h.what.is_ok())
    }

    fn is_running(&self, id: Id) -> bool {
        self.running.as_ref().is_some_and(|r| r.id == id)
    }

    /// Whether the first of the queue is loaded now.
    fn goes_on(&self, room: &Room) -> bool {
        let Some(next) = self.queue.front() else {
            return false;
        };
        // (Until it is here, or has failed.)
        if self
            .waited_for
            .is_some_and(|id| !self.held.iter().any(|h| h.id == id))
        {
            return true;
        }
        let ahead = self.held.iter().filter(|h| h.ahead);
        let (mut secs, mut bytes, mut any) = (0.0, 0, false);
        for h in ahead {
            secs += h.plays;
            if let Ok(Some(l)) = &h.what {
                bytes += l.bytes.len();
            }
            any = true;
        }
        let fits = next.id.is_list() || bytes + self.last_bytes <= room.ahead_bytes;
        self.failures < FAILURES && (!any || secs < room.ahead_secs && fits)
    }

    /// Forgets what was read longest ago.
    fn make_room(&mut self, room: &Room) {
        let size = |h: &Held| match &h.what {
            Ok(Some(l)) => l.bytes.len(),
            _ => 0,
        };
        loop {
            let behind = self.held.iter().enumerate().filter(|(_, h)| !h.ahead);
            let bytes: usize = behind.clone().map(|(_, h)| size(h)).sum();
            let oldest = behind.min_by_key(|(_, h)| h.read).map(|(i, h)| (i, h.read));
            match oldest {
                // (The last one read is in the reader's hand.)
                Some((i, read)) if bytes > room.behind_bytes && read < self.reads => {
                    self.held.remove(i);
                }
                _ => break,
            }
        }
    }

    /// Where the unbroken part that is here ends (NaN: nothing is read).
    fn loaded_to(&self) -> f64 {
        let here = self.order.iter().take_while(|p| self.here(p.id));
        let to = here.last().map(|p| p.ends);
        to.or(self.order.first().map(|p| p.begins))
            .unwrap_or(f64::NAN)
    }
}

struct Shared<J> {
    state: Mutex<State<J>>,
    changed: Condvar,
    room: Room,
    /// Changes when a download ends.
    news: AtomicU64,
    reserve: Arc<Reserve>,
}

impl<J> Shared<J> {
    fn lock(&self) -> MutexGuard<'_, State<J>> {
        // A panic while holding the lock cannot leave it half-written.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, st: MutexGuard<'a, State<J>>) -> MutexGuard<'a, State<J>> {
        self.changed.wait(st).unwrap_or_else(|e| e.into_inner())
    }

    /// Tells the others of a change to `st`.
    fn tell(&self, st: MutexGuard<'_, State<J>>) {
        // (Whoever waits for a live list to grow waits for nothing yet.)
        let segment = |id: Id| !id.is_list();
        let next = st.queue.front().is_some_and(|w| segment(w.id));
        let running = st.running.as_ref().is_some_and(|r| segment(r.id));
        let loading = running || next && st.goes_on(&self.room);
        self.reserve.set(st.loaded_to(), loading);
        drop(st);
        self.changed.notify_all();
    }
}

/// Marks the thread as gone, however it leaves.
struct Gone<'a, J>(&'a Shared<J>);

impl<J> Drop for Gone<'_, J> {
    fn drop(&mut self) {
        self.0.lock().gone = true;
        self.0.changed.notify_all();
    }
}

fn run<L: Loads>(shared: &Shared<L::Job>, mut loads: L, label: &str) {
    let _gone = Gone(shared);
    loop {
        let (wanted, download) = {
            let mut st = shared.lock();
            loop {
                if st.shutdown {
                    return;
                }
                if st.goes_on(&shared.room) {
                    if let Some(wanted) = st.queue.pop_front() {
                        let download = Arc::<Download>::default();
                        st.running = Some(Running {
                            id: wanted.id,
                            download: Arc::clone(&download),
                            began: Instant::now(),
                        });
                        shared.tell(st);
                        break (wanted, download);
                    }
                }
                st = shared.wait(st);
            }
        };
        let came = loads.load(&wanted, &download);
        let mut st = shared.lock();
        let ours = |r: &Running| Arc::ptr_eq(&r.download, &download);
        if !st.running.as_ref().is_some_and(ours) {
            // Nobody wants it any more.
            continue;
        }
        st.running = None;
        let what = match came {
            Ok(Came::Segment(loaded, sample)) => {
                st.failures = 0;
                st.last_bytes = loaded.bytes.len();
                st.samples.push(sample);
                Ok(Some(loaded))
            }
            Ok(Came::List(more)) => {
                st.failures = 0;
                for w in more {
                    let known = st.here(w.id) || st.queue.iter().any(|q| q.id == w.id);
                    if !known {
                        if !w.id.is_list() {
                            st.order.push(Place::of(&w));
                        }
                        st.queue.push_back(w);
                    }
                }
                Ok(None)
            }
            Err(e) => {
                // (Errors name the host only, never the URL.)
                log::debug!("loading from {label} failed: {e}");
                st.failures += 1;
                Err(e)
            }
        };
        let ahead = matches!(what, Ok(Some(_)));
        st.held.retain(|h| h.id != wanted.id);
        st.held.push(Held {
            id: wanted.id,
            plays: wanted.plays,
            ahead,
            read: 0,
            what,
        });
        shared.news.fetch_add(1, Ordering::Release);
        shared.tell(st);
    }
}

/// See the module.
pub(super) struct Loader<J> {
    shared: Arc<Shared<J>>,
    thread: Option<JoinHandle<()>>,
    /// The playback's token: waits for the thread give up on it.
    cancel: Option<CancelToken>,
}

impl<J: Send + 'static> Loader<J> {
    /// `label` names the host in logs.
    pub fn spawn(
        loads: impl Loads<Job = J>,
        room: Room,
        cancel: Option<CancelToken>,
        reserve: Arc<Reserve>,
        label: String,
    ) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                queue: VecDeque::new(),
                running: None,
                held: Vec::new(),
                order: Vec::new(),
                samples: Vec::new(),
                waited_for: None,
                last_bytes: 0,
                failures: 0,
                reads: 0,
                shutdown: false,
                gone: false,
            }),
            changed: Condvar::new(),
            room,
            news: AtomicU64::new(0),
            reserve,
        });
        let worker = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("veylo-segments".into())
            .spawn(move || run(&worker, loads, &label))?;
        Ok(Self {
            shared,
            thread: Some(thread),
            cancel,
        })
    }

    /// What the reader reads from now on, in order. Of what is held all is
    /// kept, ahead of it or behind; what failed is tried again. The download
    /// under way goes on if it is among them, unless the first of them is
    /// still to come and this one far from done.
    pub fn want(&self, list: Vec<Wanted<J>>) {
        let mut st = self.shared.lock();
        st.failures = 0;
        let listed = |id: Id| list.iter().any(|w| w.id == id);
        st.held
            .retain(|h| h.what.is_ok() && (!h.id.is_list() || listed(h.id)));
        // A list that came just now led on already: that goes on.
        let led_on = list.last().is_some_and(|w| w.id.is_list() && st.here(w.id));
        for h in &mut st.held {
            let follows = led_on && h.ahead;
            h.ahead = matches!(h.what, Ok(Some(_))) && (listed(h.id) || follows);
        }
        let first = list.iter().map(|w| w.id).find(|id| !st.here(*id));
        let keeps = st.running.as_ref().is_some_and(|r| {
            let p = r.progress();
            let nearly = p.total.is_some_and(|t| p.got > t / 4 * 3);
            let next = first.is_none_or(|id| id == r.id);
            (listed(r.id) || led_on) && (next || nearly)
        });
        if !keeps {
            if let Some(r) = st.running.take() {
                r.download.stop();
            }
        }
        let segments = list.iter().filter(|w| !w.id.is_list());
        let mut order: Vec<Place> = segments.map(Place::of).collect();
        let (was, before) = (std::mem::take(&mut st.order), std::mem::take(&mut st.queue));
        let mut queue: VecDeque<Wanted<J>> = VecDeque::new();
        for w in list {
            if !st.is_running(w.id) && !st.here(w.id) {
                queue.push_back(w);
            }
        }
        if led_on {
            let known = was.iter().rposition(|w| order.iter().any(|o| o.id == w.id));
            order.extend(was.into_iter().skip(known.map_or(0, |i| i + 1)));
            for w in before {
                if !queue.iter().any(|q| q.id == w.id) {
                    queue.push_back(w);
                }
            }
        }
        (st.order, st.queue) = (order, queue);
        self.shared.tell(st);
    }

    /// Whether `id` is loaded.
    pub fn is_here(&self, id: Id) -> bool {
        self.shared.lock().here(id)
    }

    /// The download under way.
    pub fn progress(&self) -> Option<Progress> {
        self.shared.lock().running.as_ref().map(Running::progress)
    }

    /// Changes whenever a download has ended.
    pub fn news(&self) -> u64 {
        self.shared.news.load(Ordering::Acquire)
    }

    /// The downloads that ended since this was asked last.
    pub fn samples(&self) -> Vec<Sample> {
        std::mem::take(&mut self.shared.lock().samples)
    }

    /// The segment `id`, waited for while it is on its way. `enough` is asked
    /// meanwhile how much longer, once it is that one's turn. An error is
    /// told once: whoever wants it again says so.
    pub fn take(&self, id: Id, mut enough: impl FnMut(&Progress) -> bool) -> Result<Taken> {
        let began = Instant::now();
        let mut st = self.shared.lock();
        let taken = loop {
            if let Some(i) = st.held.iter().position(|h| h.id == id) {
                if st.held[i].what.is_err() || id.is_list() {
                    break st.held.remove(i).what.map(|_| Taken::List);
                }
                st.reads += 1;
                let read = st.reads;
                let held = &mut st.held[i];
                (held.ahead, held.read) = (false, read);
                let what = held.what.as_ref().ok().cloned().flatten();
                st.make_room(&self.shared.room);
                break Ok(Taken::Segment(what.unwrap_or_default()));
            }
            let coming = st.is_running(id) || st.queue.iter().any(|w| w.id == id);
            if !coming || st.gone || st.shutdown {
                break Ok(Taken::Unknown);
            }
            // (The download goes on: it may be wanted after whatever the
            // engine has to do first.)
            let over = |c: &CancelToken| c.is_cancelled() || c.gives_way(began);
            if self.cancel.as_ref().is_some_and(over) {
                break Err(net::cancelled("segment"));
            }
            let running = st.running.as_ref().filter(|r| r.id == id);
            if running.is_some_and(|r| enough(&r.progress())) {
                break Ok(Taken::Enough);
            }
            if st.waited_for != Some(id) {
                st.waited_for = Some(id);
                self.shared.changed.notify_all();
            }
            let waited = self.shared.changed.wait_timeout(st, net::POLL);
            st = waited.unwrap_or_else(|e| e.into_inner()).0;
        };
        st.waited_for = None;
        self.shared.tell(st);
        taken
    }

    /// The segment `id`, when it is loaded or has failed: nobody waits.
    pub fn take_if_here(&self, id: Id) -> Option<Result<Loaded>> {
        let here = self.shared.lock().held.iter().any(|h| h.id == id);
        here.then(|| match self.take(id, |_| true) {
            Ok(Taken::Segment(loaded)) => Ok(loaded),
            Ok(_) => Ok(Loaded::default()),
            Err(e) => Err(e),
        })
    }

    /// The thread is gone: nothing comes any more.
    pub fn has_ended(&self) -> bool {
        self.shared.lock().gone
    }

    /// Drops everything: the numbers mean other segments from now on.
    pub fn clear(&self) {
        let mut st = self.shared.lock();
        if let Some(r) = st.running.take() {
            r.download.stop();
        }
        st.queue.clear();
        st.held.clear();
        st.order.clear();
        st.samples.clear();
        self.shared.tell(st);
    }

    /// Blocks until there is nothing more to load, or no room for it.
    #[cfg(test)]
    pub fn wait_settled(&self) {
        let mut st = self.shared.lock();
        while st.running.is_some() || st.goes_on(&self.shared.room) {
            st = self.shared.wait(st);
        }
    }
}

impl<J> Drop for Loader<J> {
    fn drop(&mut self) {
        let deadline = Instant::now() + LEAVE_WAIT;
        let mut st = self.shared.lock();
        st.shutdown = true;
        if let Some(r) = st.running.take() {
            r.download.stop();
        }
        self.shared.changed.notify_all();
        while !st.gone {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            let waited = self.shared.changed.wait_timeout(st, deadline - now);
            st = waited.unwrap_or_else(|e| e.into_inner()).0;
        }
        let gone = st.gone;
        drop(st);
        if let Some(t) = self.thread.take() {
            if gone {
                let _ = t.join();
            } else {
                log::debug!("a segment is still being read; its thread ends alone");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlayerError;

    /// Loads `number` bytes for each segment, slowly where told, and notes
    /// what it was asked for.
    #[derive(Clone, Default)]
    struct Fake {
        asked: Arc<Mutex<Vec<u64>>>,
        /// Held back until this is higher than its number.
        until: Arc<AtomicU64>,
        fails: Arc<Mutex<Vec<u64>>>,
    }

    impl Fake {
        fn open() -> Self {
            let fake = Self::default();
            fake.until.store(u64::MAX, Ordering::SeqCst);
            fake
        }
        fn asked(&self) -> Vec<u64> {
            self.asked.lock().unwrap().clone()
        }
    }

    impl Loads for Fake {
        type Job = usize;
        fn load(
            &mut self,
            wanted: &Wanted<usize>,
            download: &Arc<Download>,
        ) -> Result<Came<usize>> {
            self.asked.lock().unwrap().push(wanted.id.number);
            while self.until.load(Ordering::SeqCst) <= wanted.id.number {
                if download.is_stopped() {
                    return Err(net::cancelled("test"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            if self.fails.lock().unwrap().contains(&wanted.id.number) {
                return Err(PlayerError::Network("no".into()));
            }
            if wanted.id.is_list() {
                return Ok(Came::List(vec![segment(7, 10)]));
            }
            let bytes = Arc::new(vec![wanted.id.number as u8; wanted.job]);
            let sample = Sample {
                id: wanted.id,
                bytes: wanted.job,
                secs: 0.1,
                retries: 0,
                plays: wanted.plays,
            };
            Ok(Came::Segment(Loaded { bytes, init: None }, sample))
        }
    }

    fn id(number: u64) -> Id {
        Id { variant: 0, number }
    }

    fn segment(number: u64, bytes: usize) -> Wanted<usize> {
        Wanted {
            id: id(number),
            ends: (number + 1) as f64 * 2.0,
            plays: 2.0,
            job: bytes,
        }
    }

    fn some(from: u64, to: u64) -> Vec<Wanted<usize>> {
        (from..to).map(|n| segment(n, 10)).collect()
    }

    fn loader(fake: &Fake, room: Room) -> (Loader<usize>, Arc<Reserve>) {
        let reserve = Arc::<Reserve>::default();
        let loader = Loader::spawn(fake.clone(), room, None, reserve.clone(), "test".into());
        (loader.unwrap(), reserve)
    }

    const ROOM: Room = Room {
        ahead_bytes: 1000,
        ahead_secs: 10.0,
        behind_bytes: 20,
    };

    fn first_byte(taken: Result<Taken>) -> u8 {
        match taken {
            Ok(Taken::Segment(l)) => l.bytes[0],
            _ => panic!("no segment"),
        }
    }

    #[test]
    fn as_much_is_loaded_ahead_as_there_is_room_for() {
        let fake = Fake::open();
        let (l, reserve) = loader(&fake, ROOM);
        l.want(some(0, 100));
        l.wait_settled();
        assert_eq!(fake.asked(), [0, 1, 2, 3, 4], "ten seconds");
        assert_eq!(
            (reserve.loaded_to(), reserve.is_loading()),
            (Some(10.0), false)
        );
        assert_eq!(l.samples().len(), 5);
        assert!(l.samples().is_empty());
        // One read makes room for one more.
        assert_eq!(first_byte(l.take(id(0), |_| false)), 0);
        l.wait_settled();
        assert_eq!(fake.asked().len(), 6);
        // By their bytes too; one always.
        for (size, count) in [(400, 2), (5000, 1)] {
            let fake = Fake::open();
            let (l, _) = loader(&fake, ROOM);
            l.want((0..9).map(|n| segment(n, size)).collect());
            l.wait_settled();
            assert_eq!(fake.asked().len(), count, "{size}");
        }
    }

    #[test]
    fn a_step_back_finds_what_was_read() {
        let fake = Fake::open();
        let (l, _) = loader(&fake, ROOM);
        l.want(some(0, 100));
        for n in 0..4 {
            assert_eq!(first_byte(l.take(id(n), |_| false)), n as u8);
        }
        l.wait_settled();
        let asked = fake.asked().len();
        // Back by one: it is still there, and what was ahead stays.
        l.want(some(2, 100));
        for n in 2..6 {
            assert_eq!(first_byte(l.take(id(n), |_| false)), n as u8);
        }
        l.wait_settled();
        let mut all = fake.asked();
        assert!(all.len() > asked, "{asked} then {all:?}");
        all.dedup();
        assert_eq!(all, (0..all.len() as u64).collect::<Vec<_>>(), "each once");
        // Only so much is kept behind.
        assert!(!l.is_here(id(0)) && l.is_here(id(5)));
    }

    #[test]
    fn a_jump_ends_what_nobody_wants() {
        let fake = Fake::default();
        fake.until.store(1, Ordering::SeqCst);
        let (l, _) = loader(&fake, ROOM);
        l.want(some(0, 5));
        assert_eq!(first_byte(l.take(id(0), |_| false)), 0);
        while l.progress().is_none_or(|p| p.id != id(1)) {
            std::thread::sleep(Duration::from_millis(1));
        }
        // The one under way is not among what follows the jump.
        l.want(some(40, 50));
        fake.until.store(u64::MAX, Ordering::SeqCst);
        assert_eq!(first_byte(l.take(id(40), |_| false)), 40);
        assert!(!l.is_here(id(1)));
        assert!(matches!(l.take(id(1), |_| false), Ok(Taken::Unknown)));
    }

    #[test]
    fn failures_are_told_once_and_tried_again_when_asked() {
        let fake = Fake::open();
        fake.fails.lock().unwrap().extend([0, 1, 2, 3]);
        let (l, reserve) = loader(&fake, ROOM);
        l.want(some(0, 100));
        l.wait_settled();
        assert_eq!(fake.asked(), [0, 1], "then it waits to be asked");
        assert_eq!(reserve.loaded_to(), Some(0.0));
        assert!(l.take(id(0), |_| false).is_err());
        assert!(matches!(l.take(id(0), |_| false), Ok(Taken::Unknown)));
        fake.fails.lock().unwrap().clear();
        l.want(some(0, 100));
        assert_eq!(first_byte(l.take(id(0), |_| false)), 0);
    }

    #[test]
    fn a_list_brings_what_follows_from_it() {
        let fake = Fake::open();
        let (l, reserve) = loader(&fake, ROOM);
        let list = Wanted {
            id: Id {
                variant: Id::LIST,
                number: 6,
            },
            ends: 0.0,
            plays: 0.0,
            job: 0,
        };
        assert_eq!(reserve.loaded_to(), None, "nobody reads it");
        l.want([some(6, 7), vec![list.clone()]].concat());
        l.wait_settled();
        assert!(
            l.is_here(id(7)),
            "loaded before the reader has seen the list"
        );
        assert_eq!(reserve.loaded_to(), Some(16.0));
        // The reader, who has not seen the list yet, asks for it once more.
        l.want([some(6, 7), vec![list.clone()]].concat());
        l.wait_settled();
        assert_eq!(fake.asked(), [6, 6, 7], "nothing is loaded twice");
        assert_eq!(reserve.loaded_to(), Some(16.0));
        assert!(matches!(l.take(list.id, |_| false), Ok(Taken::List)));
    }

    #[test]
    fn a_wait_ends_when_the_reader_has_enough_of_it() {
        let fake = Fake::default();
        let (l, _) = loader(&fake, ROOM);
        l.want(some(0, 5));
        let mut asked = 0;
        let taken = l.take(id(0), |p| {
            assert_eq!(p.id, id(0));
            asked += 1;
            asked == 3
        });
        assert!(matches!(taken, Ok(Taken::Enough)));
        // Dropping it does not wait for the download.
        let began = Instant::now();
        drop(l);
        assert!(began.elapsed() < Duration::from_secs(5));
    }
}
